//! `otl skill install` and `otl skill show` - the agent skill that ships
//! with this binary.
//!
//! `build.rs` compiles the document in, so the skill an agent reads always
//! matches the CLI it drives, and both commands work offline.
//!
//! Install overwrites only its own document (recognized by the frontmatter
//! `name`); another skill's `SKILL.md` needs `--force`. Refused whatever the
//! flags say: a document path that is not a regular file, and a
//! `<skills dir>/<skill>` directory that is a symlink. The skills directory
//! itself may be a symlink, since the user or an agent chose it.

mod targets;

use std::io::Write as _;
use std::path::PathBuf;

use anyhow::anyhow;
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::config::sanitize_path;
use crate::exit::CliError;
use crate::render::{self, OutputMode};
use crate::stdio;

// Defines `SKILL_MARKDOWN`, `SKILL_NAME` and `SKILL_VERSION` from
// `skill/SKILL.md`, which is where the version is authored.
include!(concat!(env!("OUT_DIR"), "/skill_asset.rs"));

pub use targets::{frontmatter_value, inspect, resolve, Installed, Source, Target, ENV_SKILL_DIR};

/// Arguments for `otl skill`.
#[derive(Debug, Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    command: SkillCommand,
}

#[derive(Debug, Subcommand)]
enum SkillCommand {
    /// Install (or upgrade) the agent skill for the agents on this machine.
    Install(InstallArgs),
    /// Print the skill document this binary carries.
    Show,
}

/// Arguments for `otl skill install`.
#[derive(Debug, Args)]
#[command(
    after_long_help = "Without --dir, every agent skills directory that already exists
under your home directory is a target (Claude Code, Codex, and the
agent-agnostic ~/.agents), so one install covers the agents you actually
run. OUTLINE_SKILL_DIR names one directory instead.

`otl doctor` reports the installed version and says when to run this
again."
)]
pub struct InstallArgs {
    /// Skills directory to install into, instead of the detected ones.
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,

    /// Replace a `SKILL.md` belonging to a different skill.
    #[arg(long)]
    force: bool,
}

/// Run the `skill` subcommand.
pub fn run(args: &SkillArgs, mode: OutputMode) -> Result<(), CliError> {
    match &args.command {
        SkillCommand::Install(install) => run_install(install, mode),
        // The document is the payload in every mode, so
        // `otl skill show > SKILL.md` works.
        SkillCommand::Show => stdio::write_data(SKILL_MARKDOWN),
    }
}

/// What happened at one target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Written where nothing was installed.
    Installed,
    /// Replaced an older copy of this skill.
    Upgraded,
    /// Replaced another skill's document, which needed `--force`.
    Replaced,
    /// Already byte-for-byte the current document.
    Unchanged,
    /// Deliberately not written, with the reason.
    Refused,
    /// The write itself failed.
    Failed,
}

impl Action {
    /// Stable machine key, and the label human output uses.
    fn key(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Upgraded => "upgraded",
            Self::Replaced => "replaced",
            Self::Unchanged => "unchanged",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }

    /// Whether the document is now installed at that target.
    fn succeeded(self) -> bool {
        matches!(
            self,
            Self::Installed | Self::Upgraded | Self::Replaced | Self::Unchanged
        )
    }
}

/// One target's outcome.
#[derive(Debug, Clone)]
struct Outcome {
    path: String,
    source: &'static str,
    action: Action,
    /// The version that was there before, when there was one.
    previous: Option<String>,
    /// Why it was refused, or why the write failed.
    reason: Option<String>,
}

/// Install into every resolved target, then report all of them.
///
/// Every target is attempted before anything is reported.
fn run_install(args: &InstallArgs, mode: OutputMode) -> Result<(), CliError> {
    let targets = resolve(args.dir.as_deref());
    if targets.is_empty() {
        return Err(CliError::usage(anyhow!(
            "no agent skills directory was found under your home directory.\n\
             Name one with `otl skill install --dir <DIR>`, or set {ENV_SKILL_DIR}."
        )));
    }
    let outcomes: Vec<Outcome> = targets
        .iter()
        .map(|target| install_one(target, args.force))
        .collect();
    emit(&outcomes, mode)?;
    verdict(&outcomes)
}

/// What installing into one target should do, decided before anything is
/// written so that the refusals are all in one place.
enum Plan {
    /// Write the document; the action is what that write will have been.
    Write {
        action: Action,
        previous: Option<String>,
    },
    /// It is already the current document.
    Unchanged { previous: Option<String> },
    /// Leave it alone, for this reason.
    Refuse { reason: String },
}

/// Install into one target.
fn install_one(target: &Target, force: bool) -> Outcome {
    let outcome = |action: Action, previous: Option<String>, reason: Option<String>| Outcome {
        path: sanitize_path(&target.file()),
        source: target.source.label(),
        action,
        previous,
        reason,
    };
    match plan(target, force) {
        Plan::Unchanged { previous } => outcome(Action::Unchanged, previous, None),
        Plan::Refuse { reason } => outcome(Action::Refused, None, Some(reason)),
        Plan::Write { action, previous } => match write_document(target) {
            Ok(()) => outcome(action, previous, None),
            Err(error) => outcome(Action::Failed, previous, Some(error.to_string())),
        },
    }
}

/// Decide what to do about whatever is installed at one target.
fn plan(target: &Target, force: bool) -> Plan {
    match inspect(target) {
        Installed::Absent => Plan::Write {
            action: Action::Installed,
            previous: None,
        },
        Installed::Ours {
            version,
            current: true,
        } => Plan::Unchanged { previous: version },
        Installed::Ours { version, .. } => Plan::Write {
            action: Action::Upgraded,
            previous: version,
        },
        Installed::Foreign { .. } if force => Plan::Write {
            action: Action::Replaced,
            previous: None,
        },
        Installed::Foreign { name } => Plan::Refuse {
            reason: format!(
                "a different skill ({}) is installed there; --force replaces it",
                name.as_deref().unwrap_or("unnamed")
            ),
        },
        // Not overridable by `--force`; the reason carries its own remedy.
        Installed::Unusable { reason } => Plan::Refuse { reason },
    }
}

/// Write the document, replacing whatever is there in one step.
///
/// A temporary file plus `persist`, so a reader never sees half a document;
/// `persist` also replaces the destination on Windows, unlike
/// `std::fs::rename`.
fn write_document(target: &Target) -> std::io::Result<()> {
    let dir = target.dir();
    // Re-checked here because `create_dir_all` succeeds on a link to a
    // directory. The race window is left open: the document is public, and
    // whoever can plant a link here can already plant a malicious skill.
    if std::fs::symlink_metadata(&dir).is_ok_and(|meta| targets::is_redirect(&meta)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the skill directory is a link to somewhere else",
        ));
    }
    std::fs::create_dir_all(&dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".skill-")
        .suffix(".tmp")
        .tempfile_in(&dir)?;
    file.write_all(SKILL_MARKDOWN.as_bytes())?;
    file.flush()?;
    // Ordinary document permissions, not the temporary file's 0600: the
    // document is public and an agent may run as another user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644))?;
    }
    file.persist(target.file()).map_err(|error| error.error)?;
    Ok(())
}

/// The exit code the run as a whole earns.
///
/// A partial install is code 9. When nothing was installed, a refusal is 2
/// and a failed write is 1.
fn verdict(outcomes: &[Outcome]) -> Result<(), CliError> {
    let failed: Vec<&Outcome> = outcomes
        .iter()
        .filter(|outcome| !outcome.action.succeeded())
        .collect();
    let Some(first) = failed.first() else {
        return Ok(());
    };
    let message = anyhow!(
        "{}: {}",
        first.path,
        first
            .reason
            .as_deref()
            .unwrap_or("the skill was not installed")
    );
    if outcomes.iter().any(|outcome| outcome.action.succeeded()) {
        return Err(CliError::partial(message));
    }
    match first.action {
        Action::Failed => Err(CliError::failure(message)),
        _ => Err(CliError::usage(message)),
    }
}

/// Print what happened, in the resolved output mode.
fn emit(outcomes: &[Outcome], mode: OutputMode) -> Result<(), CliError> {
    match mode {
        // Scrubbed: authored, with paths and a skill name from outside.
        OutputMode::Json => {
            let text = render::render_json_scrubbed(&json(outcomes))
                .map_err(|error| CliError::failure(anyhow!("failed to render: {error}")))?;
            stdio::write_data_line(&text)
        }
        OutputMode::Table => stdio::write_data_line(&lines(outcomes).join("\n")),
    }
}

/// The machine-readable report.
fn json(outcomes: &[Outcome]) -> Value {
    json!({
        "skill": SKILL_NAME,
        "version": SKILL_VERSION,
        "complete": outcomes.iter().all(|outcome| outcome.action.succeeded()),
        "targets": Value::Array(outcomes.iter().map(target_json).collect()),
    })
}

fn target_json(outcome: &Outcome) -> Value {
    json!({
        "path": outcome.path,
        "source": outcome.source,
        "action": outcome.action.key(),
        "previous_version": outcome.previous.clone().map_or(Value::Null, Value::from),
        "reason": outcome.reason.clone().map_or(Value::Null, Value::from),
    })
}

/// The human report: one line per target, plus the closing summary.
fn lines(outcomes: &[Outcome]) -> Vec<String> {
    let mut lines = vec![format!("skill {SKILL_NAME} {SKILL_VERSION}")];
    for outcome in outcomes {
        let mut line = format!(
            "  {:10} {} ({})",
            outcome.action.key(),
            outcome.path,
            outcome.source
        );
        if let Some(previous) = &outcome.previous {
            line.push_str(&format!(", was {previous}"));
        }
        if let Some(reason) = &outcome.reason {
            line.push_str(&format!(": {reason}"));
        }
        lines.push(stdio::scrub_to_one_line(&line));
    }
    lines
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::exit::ExitCode;

    fn target(root: &std::path::Path) -> Target {
        Target {
            root: root.to_path_buf(),
            source: Source::Flag,
        }
    }

    #[test]
    fn a_fresh_directory_gets_the_document_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let target = target(dir.path());
        let outcome = install_one(&target, false);
        assert_eq!(outcome.action, Action::Installed);
        assert_eq!(outcome.previous, None);
        assert_eq!(
            std::fs::read_to_string(target.file()).unwrap(),
            SKILL_MARKDOWN
        );
        // And installing again changes nothing, so a doctor run stays quiet.
        assert_eq!(install_one(&target, false).action, Action::Unchanged);
    }

    #[test]
    fn an_older_copy_is_upgraded_and_the_old_version_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let target = target(dir.path());
        std::fs::create_dir_all(target.dir()).unwrap();
        let older = SKILL_MARKDOWN.replace(&format!("version: {SKILL_VERSION}"), "version: 0.0.1");
        std::fs::write(target.file(), older).unwrap();

        let outcome = install_one(&target, false);
        assert_eq!(outcome.action, Action::Upgraded);
        assert_eq!(outcome.previous.as_deref(), Some("0.0.1"));
        assert_eq!(
            std::fs::read_to_string(target.file()).unwrap(),
            SKILL_MARKDOWN
        );
    }

    #[test]
    fn another_skill_is_refused_until_force_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let target = target(dir.path());
        std::fs::create_dir_all(target.dir()).unwrap();
        let foreign = "---\nname: someone-elses\nversion: 2.0.0\n---\n\n# Theirs\n";
        std::fs::write(target.file(), foreign).unwrap();

        let refused = install_one(&target, false);
        assert_eq!(refused.action, Action::Refused);
        assert!(
            refused.reason.as_deref().unwrap().contains("someone-elses"),
            "{refused:?}"
        );
        // Nothing was touched.
        assert_eq!(std::fs::read_to_string(target.file()).unwrap(), foreign);
        assert_eq!(
            verdict(&[refused]).unwrap_err().code,
            ExitCode::Usage,
            "a refusal with nothing installed is a local problem"
        );

        assert_eq!(install_one(&target, true).action, Action::Replaced);
        assert_eq!(
            std::fs::read_to_string(target.file()).unwrap(),
            SKILL_MARKDOWN
        );
    }

    /// `--force` does not extend to a path that is not a regular file:
    /// writing through a symlink is a write to wherever it points.
    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_even_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let target = target(dir.path());
        std::fs::create_dir_all(target.dir()).unwrap();
        let elsewhere = dir.path().join("elsewhere.md");
        std::fs::write(&elsewhere, "untouched").unwrap();
        std::os::unix::fs::symlink(&elsewhere, target.file()).unwrap();

        let outcome = install_one(&target, true);
        assert_eq!(outcome.action, Action::Refused);
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
    }

    /// One target written and one refused is a partial result (code 9), not
    /// a success and not a plain failure.
    #[test]
    fn a_mixed_run_is_partial() {
        let installed = Outcome {
            path: "/a/SKILL.md".to_string(),
            source: "--dir",
            action: Action::Installed,
            previous: None,
            reason: None,
        };
        let refused = Outcome {
            path: "/b/SKILL.md".to_string(),
            source: "Codex",
            action: Action::Refused,
            previous: None,
            reason: Some("a different skill is installed there".to_string()),
        };
        let error = verdict(&[installed.clone(), refused.clone()]).unwrap_err();
        assert_eq!(error.code, ExitCode::Partial);
        assert!(error.to_string().contains("/b/SKILL.md"), "{error}");
        assert_eq!(json(&[installed.clone(), refused])["complete"], false);
        assert_eq!(json(&[installed])["complete"], true);
    }

    /// The report names every target and stays on one line each, so a
    /// hostile value in a path or a foreign skill name cannot forge a line.
    #[test]
    fn the_human_report_is_one_inert_line_per_target() {
        let outcome = Outcome {
            path: "/a/SKILL.md".to_string(),
            source: "Claude Code",
            action: Action::Refused,
            previous: None,
            reason: Some("a different skill (\u{1b}]52;c;x\u{7}evil\nsecond) is there".to_string()),
        };
        let rendered = lines(&[outcome]);
        assert_eq!(rendered.len(), 2, "{rendered:?}");
        assert!(rendered.iter().all(|line| !line.contains('\u{1b}')));
        assert!(rendered.iter().all(|line| !line.contains('\n')));
        assert!(rendered[0].contains(SKILL_VERSION), "{rendered:?}");
    }
}
