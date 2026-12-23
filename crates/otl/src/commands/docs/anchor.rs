//! Anchoring a partial write, and pinning it to the revision it was
//! computed from.
//!
//! `--section`, `--delete-section` and `--mode patch` all become
//! `documents.update` with `editMode=patch` and a `findText`. The anchor must
//! be unique: a section address lets [`super::section`] widen it until it
//! is, while `--find-text` has no position to widen from, so [`verify`]
//! refuses and lists where the matches are. The body must also still be the
//! one the anchor was computed from, so every write sends `lastRevision`,
//! and a caller's `--if-revision` is checked locally before anything is
//! sent.

use anyhow::anyhow;
use serde_json::Value;

use crate::exit::{CliError, ExitCode};
use crate::fields;
use crate::session::Session;
use crate::stdio;
use crate::text;

use super::section::{self, Edit};

/// The operation that supplies the current body when an anchor is needed.
const READ_OPERATION: &str = "documents.info";

/// How many anchor positions a refusal lists before it summarizes.
const MAX_REPORTED: usize = 20;

/// The `editMode` value every path here sends.
const PATCH_MODE: &str = "patch";

/// The body half of the request, and the revision the write is pinned to.
#[derive(Debug)]
pub(super) struct Plan {
    /// `text`, and `editMode`/`findText` when there is an anchor.
    pub args: Vec<(String, String)>,
    /// Sent as `lastRevision`. Not every instance honours it (see
    /// [`require_revision`]), so it complements the local check.
    pub pinned: Option<u64>,
}

/// A revision the caller asserted, and where they asserted it. The origin
/// picks the wording and remedy of a mismatch refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pin {
    /// The revision the caller's copy was taken from.
    pub revision: u64,
    /// How that number arrived.
    pub origin: PinSource,
}

/// Where a pinned revision came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PinSource {
    /// `--if-revision N`, typed by the caller.
    Flag,
    /// The `revision` recorded in an exported file's frontmatter.
    File,
}

impl PinSource {
    /// How the refusal names this number.
    fn describes(self) -> &'static str {
        match self {
            Self::Flag => "given to --if-revision",
            Self::File => "recorded in the file's `revision`",
        }
    }

    /// What to do about a mismatch.
    fn remedy(self, id: &str) -> String {
        match self {
            Self::Flag => format!(
                "Read it again with `otl docs view {} --outline --json` and \
                 redo the edit.",
                text::quote(id)
            ),
            Self::File => "Export it again, reapply your edits to the fresh \
                           copy, and write that back - or pass --force to \
                           overwrite the newer version with this one."
                .to_string(),
        }
    }
}

/// Read the document's current markdown body and revision.
///
/// Also enforces a [`Pin`] locally (see [`require_revision`] for why).
pub(super) fn current_body(
    session: &Session,
    id: &str,
    pin: Option<Pin>,
) -> Result<(String, Option<u64>), CliError> {
    let document = session.call_data(READ_OPERATION, &[("id".to_string(), id.to_string())])?;
    let current = document.pointer("/revision").and_then(Value::as_u64);
    if let Some(pin) = pin {
        check_revision(id, pin, current)?;
    }
    let text = fields::string_at(&document, "/text").ok_or_else(|| {
        CliError::failure(anyhow!(
            "the server returned no markdown body for this document, so there \
             is nothing to locate this edit in. Replace the whole body \
             instead, by piping it without --section or --mode patch."
        ))
    })?;
    Ok((text.to_string(), current))
}

/// Enforce `--if-revision` for a write that does not otherwise read the
/// document. Costs one `documents.info`, only when a revision was asserted.
///
/// The spec says a stale `lastRevision` is rejected with HTTP 409, but some
/// instances ignore the field and write anyway, so the check is made
/// locally. `lastRevision` is still sent to close the window between this
/// read and the write.
pub(super) fn require_revision(
    session: &Session,
    id: &str,
    pin: Option<Pin>,
) -> Result<(), CliError> {
    let Some(pin) = pin else {
        return Ok(());
    };
    let document = session.call_data(READ_OPERATION, &[("id".to_string(), id.to_string())])?;
    check_revision(
        id,
        pin,
        document.pointer("/revision").and_then(Value::as_u64),
    )
}

/// Refuse the write when the caller's revision is not the current one.
///
/// A server that reports no revision is also a refusal: the check the
/// caller asked for could not be made.
fn check_revision(id: &str, pin: Pin, current: Option<u64>) -> Result<(), CliError> {
    let Pin { revision, origin } = pin;
    match current {
        Some(found) if found == revision => Ok(()),
        Some(found) => Err(CliError::usage(anyhow!(
            "this document is at revision {found}, not the {revision} {}: it \
             changed since your copy was read, so the edit was written \
             against an older version and nothing was sent. {}",
            origin.describes(),
            origin.remedy(id)
        ))),
        None => Err(CliError::usage(anyhow!(
            "the revision {revision} {} cannot be checked: the server did not \
             report a revision for this document, so nothing was sent.",
            origin.describes()
        ))),
    }
}

/// Turn a section edit into the smallest write that expresses it.
///
/// `replacement` is `None` for a deletion.
pub(super) fn section_plan(
    text: &str,
    pinned: Option<u64>,
    flag: &str,
    address: &str,
    replacement: Option<&str>,
) -> Result<Plan, CliError> {
    let found = section::headings(text);
    let heading = section::resolve(&found, address).map_err(|error| {
        CliError::usage(anyhow!(section::unresolved_message(
            flag, address, &found, &error
        )))
    })?;
    let args = match replacement {
        Some(body) => section::replace(text, heading, body),
        None => section::delete(text, heading),
    };
    Ok(Plan {
        args: edit_args(args, flag, address)?,
        pinned,
    })
}

/// The `key=value` pairs one [`Edit`] becomes.
fn edit_args(edit: Edit, flag: &str, address: &str) -> Result<Vec<(String, String)>, CliError> {
    match edit {
        Edit::Patch {
            find_text,
            replacement,
        } => Ok(vec![
            ("text".to_string(), replacement),
            ("editMode".to_string(), PATCH_MODE.to_string()),
            ("findText".to_string(), find_text),
        ]),
        Edit::Replace { text: whole } => {
            // Removing the only section empties the page; a section address
            // is not an explicit enough way to ask for that.
            if whole.trim().is_empty() {
                return Err(CliError::usage(anyhow!(
                    "{flag} {address:?} covers the whole document, so this \
                     would leave it empty; refusing to erase its contents \
                     (use `otl api documents.update id=<id> text=` if that is \
                     really the intent)"
                )));
            }
            stdio::write_diagnostic_line(&format!(
                "warning: no anchor shorter than the whole document was unique, \
                 so the full body ({} bytes) was sent instead of a patch",
                whole.len()
            ));
            Ok(vec![("text".to_string(), whole)])
        }
    }
}

/// The arguments for a verified `--mode patch`.
pub(super) fn patch_plan(body: String, anchor: String, pinned: Option<u64>) -> Plan {
    Plan {
        args: vec![
            ("text".to_string(), body),
            ("editMode".to_string(), PATCH_MODE.to_string()),
            ("findText".to_string(), anchor),
        ],
        pinned,
    }
}

/// Refuse a `--find-text` anchor that does not occur exactly once.
pub(super) fn verify(text: &str, anchor: &str) -> Result<(), CliError> {
    let found = section::headings(text);
    let located = section::locate(text, anchor, &found, MAX_REPORTED + 1);
    match located.len() {
        1 => Ok(()),
        0 => Err(CliError::usage(anyhow!(
            "--find-text does not occur in this document, so the patch would \
             change nothing and nothing was sent. Copy the anchor from the \
             current text (`otl docs view <id> --raw`, or one section with \
             `--section <HEADING>`)."
        ))),
        _ => {
            let count = if located.len() > MAX_REPORTED {
                format!("more than {MAX_REPORTED}")
            } else {
                located.len().to_string()
            };
            Err(CliError::usage(anyhow!(
                "--find-text occurs in {count} places in this document, and the \
                 server would replace one of them without saying which, so \
                 nothing was sent:\n{}\n\
                 Extend the anchor until it is unique, or name the section \
                 instead - `otl docs update <id> --section '<heading>'` derives \
                 a unique anchor for you.",
                positions(&located)
            )))
        }
    }
}

/// One line per anchor position: where it is, and the section it is in.
fn positions(located: &[section::Location]) -> String {
    located
        .iter()
        .take(MAX_REPORTED)
        .map(|at| {
            stdio::scrub_to_one_line(&format!(
                "  L{:<5} {}",
                at.line,
                at.section
                    .as_deref()
                    .unwrap_or("(before the first heading)")
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Explain a rejection that the revision pin is the likely cause of.
///
/// Outline answers a `lastRevision` mismatch with HTTP 409. The generic
/// mapping stays as is, since 409 means other things elsewhere and only
/// this call site knows it pinned a revision.
pub(super) fn explain_conflict(id: &str, pinned: Option<u64>, error: CliError) -> CliError {
    let Some(revision) = pinned else {
        return error;
    };
    if error.code != ExitCode::ApiRequest || !error.to_string().contains("409") {
        return error;
    }
    CliError::new(
        error.code,
        anyhow!(
            "{error}\nThis write was pinned to revision {revision} and the \
             document has moved past it, so nothing was changed. Read it again \
             with `otl docs view {} --outline --json` and redo the edit against \
             the new revision.",
            text::quote(id)
        ),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const BODY: &str = "intro\n\n## Deploy\n\nsteps\n\n### Rollback\n\nundo\n\n## FAQ\n\nanswers\n";

    fn value<'a>(args: &'a [(String, String)], key: &str) -> Option<&'a str> {
        args.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn plan(address: &str, replacement: Option<&str>) -> Result<Plan, CliError> {
        section_plan(BODY, Some(12), "--section", address, replacement)
    }

    #[test]
    fn a_section_replacement_becomes_a_pinned_patch() {
        let planned = plan("FAQ", Some("## FAQ\n\nnew answers")).unwrap();
        assert_eq!(value(&planned.args, "editMode"), Some("patch"));
        assert_eq!(
            value(&planned.args, "findText"),
            Some("## FAQ\n\nanswers\n")
        );
        assert_eq!(
            value(&planned.args, "text"),
            Some("## FAQ\n\nnew answers\n")
        );
        assert_eq!(planned.pinned, Some(12));
    }

    /// What goes on the wire is the section, not the page. The bulk sits in
    /// a section other than the edited one.
    #[test]
    fn a_section_patch_does_not_carry_the_rest_of_the_page() {
        let big = format!(
            "## Bulk\n\n{}\n## FAQ\n\nanswers\n",
            "filler line\n".repeat(4000)
        );
        let planned =
            section_plan(&big, Some(1), "--section", "FAQ", Some("## FAQ\n\nnew")).unwrap();
        let sent: usize = planned.args.iter().map(|(_, value)| value.len()).sum();
        assert!(
            sent * 20 < big.len(),
            "sent {sent} bytes for a {} byte document",
            big.len()
        );
    }

    #[test]
    fn a_section_deletion_sends_an_empty_replacement() {
        let planned = plan("Deploy > Rollback", None).unwrap();
        assert_eq!(value(&planned.args, "editMode"), Some("patch"));
        assert_eq!(value(&planned.args, "text"), Some(""));
        assert_eq!(
            value(&planned.args, "findText"),
            Some("### Rollback\n\nundo\n\n")
        );
    }

    /// A section spanning the whole page cannot be anchored inside it, so it
    /// is sent as a plain body - one `text`, no `editMode`, still pinned.
    #[test]
    fn a_section_that_is_the_whole_page_is_sent_whole_rather_than_doubled() {
        let planned = section_plan(
            "## Only\n\nbody\n",
            Some(3),
            "--section",
            "Only",
            Some("## Only\n\nnew"),
        )
        .unwrap();
        assert_eq!(value(&planned.args, "text"), Some("## Only\n\nnew\n"));
        assert_eq!(value(&planned.args, "editMode"), None);
        assert_eq!(value(&planned.args, "findText"), None);
        assert_eq!(planned.pinned, Some(3));
    }

    #[test]
    fn an_address_that_names_no_section_lists_the_ones_that_exist() {
        let error = plan("Nonexistent", Some("x")).unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        let message = error.to_string();
        for address in ["Deploy", "Deploy > Rollback", "FAQ"] {
            assert!(
                message.contains(address),
                "{address} missing from:\n{message}"
            );
        }
    }

    #[test]
    fn an_ambiguous_address_is_refused_with_every_match() {
        let text = "## Notes\n\nfirst\n\n## Other\n\nx\n\n## Notes\n\nsecond\n";
        let error = section_plan(text, None, "--section", "Notes", Some("x")).unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        let message = error.to_string();
        assert!(message.contains("matches 2 headings"), "{message}");
        assert!(
            message.contains("L1") && message.contains("L9"),
            "{message}"
        );
    }

    /// Deleting the only section empties the page, which is what the
    /// blank-body guard is for.
    #[test]
    fn deleting_the_whole_document_is_refused() {
        let error =
            section_plan("## Only\n\nbody\n", None, "--delete-section", "Only", None).unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        assert!(error.to_string().contains("erase"), "{error}");
    }

    #[test]
    fn a_unique_anchor_passes_verification_and_a_missing_one_does_not() {
        assert!(verify(BODY, "## FAQ").is_ok());
        assert!(verify(BODY, "steps").is_ok());

        let error = verify(BODY, "not in here").unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        assert!(error.to_string().contains("does not occur"), "{error}");
    }

    /// The refusal says where each hit is, and which section it is in.
    #[test]
    fn a_repeated_anchor_is_reported_with_its_enclosing_sections() {
        let text = "## Deploy\n\nrestart it\n\n## Rollback\n\nrestart it\n";
        let error = verify(text, "restart it").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("occurs in 2 places"), "{message}");
        assert!(message.contains("Deploy"), "{message}");
        assert!(message.contains("Rollback"), "{message}");
        assert!(message.contains("--section"), "{message}");
    }

    #[test]
    fn a_match_outside_any_section_is_still_located() {
        let error = verify("intro\n\nintro\n\n## A\n\nb\n", "intro").unwrap_err();
        assert!(
            error.to_string().contains("before the first heading"),
            "{error}"
        );
    }

    #[test]
    fn a_hostile_heading_cannot_forge_a_line_in_an_anchor_refusal() {
        let text = "## evil\u{1b}[31m\n\nsame\n\n## other\n\nsame\n";
        let error = verify(text, "same").unwrap_err();
        assert!(!error.to_string().contains('\u{1b}'), "{error}");
    }

    fn pin(revision: u64, origin: PinSource) -> Pin {
        Pin { revision, origin }
    }

    #[test]
    fn a_stale_caller_revision_is_refused_before_anything_is_sent() {
        let error = check_revision("doc-1", pin(11, PinSource::Flag), Some(12)).unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        let message = error.to_string();
        assert!(message.contains("revision 12, not the 11"), "{message}");
        assert!(message.contains("--outline"), "{message}");

        assert!(check_revision("doc-1", pin(12, PinSource::Flag), Some(12)).is_ok());

        // A server that reports no revision cannot answer the question.
        let error = check_revision("doc-1", pin(12, PinSource::Flag), None).unwrap_err();
        assert_eq!(error.code, ExitCode::Usage);
        assert!(error.to_string().contains("cannot be checked"), "{error}");
    }

    #[test]
    fn the_refusal_names_where_the_revision_came_from() {
        // A caller writing back an exported file never typed --if-revision.
        let flag = check_revision("doc-1", pin(11, PinSource::Flag), Some(12))
            .unwrap_err()
            .to_string();
        assert!(flag.contains("--if-revision"), "{flag}");
        assert!(flag.contains("Read it again"), "{flag}");
        assert!(!flag.contains("--force"), "{flag}");

        let file = check_revision("doc-1", pin(11, PinSource::File), Some(12))
            .unwrap_err()
            .to_string();
        assert!(file.contains("recorded in the file"), "{file}");
        assert!(file.contains("Export it again"), "{file}");
        assert!(file.contains("--force"), "{file}");
        assert!(!file.contains("--if-revision"), "{file}");
    }

    #[test]
    fn a_conflict_is_explained_only_when_a_revision_was_pinned() {
        let rejected = || {
            CliError::new(
                ExitCode::ApiRequest,
                anyhow!("request rejected (HTTP 409): revision mismatch"),
            )
        };
        let explained = explain_conflict("doc-1", Some(12), rejected());
        assert!(explained.to_string().contains("revision 12"), "{explained}");
        assert_eq!(explained.code, ExitCode::ApiRequest);

        // Unpinned, so the 409 was about something else and is left alone.
        let untouched = explain_conflict("doc-1", None, rejected());
        assert!(!untouched.to_string().contains("pinned"), "{untouched}");

        // A different rejection is not reinterpreted as a conflict.
        let other = CliError::new(
            ExitCode::ApiRequest,
            anyhow!("request rejected (HTTP 400): bad input"),
        );
        let untouched = explain_conflict("doc-1", Some(12), other);
        assert!(!untouched.to_string().contains("pinned"), "{untouched}");
    }

    #[test]
    fn a_verified_patch_carries_the_anchor_and_the_pin() {
        let planned = patch_plan("new".to_string(), "old".to_string(), Some(4));
        assert_eq!(value(&planned.args, "text"), Some("new"));
        assert_eq!(value(&planned.args, "editMode"), Some("patch"));
        assert_eq!(value(&planned.args, "findText"), Some("old"));
        assert_eq!(planned.pinned, Some(4));
    }
}
