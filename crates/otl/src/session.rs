//! One authenticated session, shared by every curated command.
//!
//! The curated commands name a compiled operation and hand over
//! `key=value` arguments, like `otl api`; everything funnels into
//! [`engine::Client`]. List operations use the engine's auto-pagination with
//! the descriptor from [`crate::paging`], and report truncation and
//! unconfirmed page boundaries with [`warn_truncated`] and
//! [`UNCONFIRMED_OFFSET_NOTICE`], the same wording `otl api` uses. The
//! list commands under the one-page rule go through [`Session::call_page`]
//! instead, whose notice speaks in their `--offset`/`--all` flags.

use anyhow::anyhow;
use engine::{Client, ErrorDetail, Fetched, Truncation, TruncationCause, ValidationMode};
use serde_json::Value;

use crate::config::Overrides;
use crate::errors::map_engine_error;
use crate::exit::CliError;
use crate::ops;
use crate::paging::{self, PageArgs};
use crate::stdio;

/// Notice for a list response that carried no pagination echo, so page
/// boundaries rest on the CLI's own offset counter.
pub const UNCONFIRMED_OFFSET_NOTICE: &str =
    "notice: the server did not echo the pagination offset, so page \
     boundaries could not be confirmed; results were paged by offset and \
     may repeat or omit rows if the server ignored it";

/// The response envelope field holding an operation's payload.
const DATA_FIELD: &str = "data";

/// An authenticated connection to one Outline instance.
pub struct Session {
    client: Client,
    /// `scheme://host[:port]` of the configured instance.
    ///
    /// The origin, not the full base URL: a base URL path may embed
    /// credentials, and this string ends up in user-visible links. Outline's
    /// `url` fields are root-relative.
    origin: String,
}

impl Session {
    /// Resolve configuration and build the request channel.
    ///
    /// `overrides` is the command-line layer. Goes through
    /// [`crate::auth::open_client`], the one place a client is built.
    /// Configuration problems are reported here, before any network I/O.
    pub fn open(overrides: &Overrides) -> Result<Self, CliError> {
        let (client, origin) = crate::auth::open_client(overrides)?;
        Ok(Self { client, origin })
    }

    /// The instance origin (`scheme://host[:port]`).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Call one operation once and return its response envelope.
    pub fn call(&self, operation: &str, args: &[(String, String)]) -> Result<Value, CliError> {
        let op = self.operation(operation)?;
        self.client
            .execute(op, args, ValidationMode::Strict)
            .map_err(map_engine_error)
    }

    /// Call one operation and return its `data` payload.
    pub fn call_data(&self, operation: &str, args: &[(String, String)]) -> Result<Value, CliError> {
        let mut envelope = self.call(operation, args)?;
        Ok(take_data(&mut envelope))
    }

    /// Call an operation with a complete JSON body and return its `data`
    /// payload. This is for curated commands whose stable flags construct a
    /// complex request that the scalar `key=value` path cannot represent.
    ///
    /// Server error messages are withheld (`ErrorDetail::CodeOnly`) unless
    /// `show_server_message` is set, as with `otl api --body`: a message may
    /// quote the request body. The error code and exit code are unaffected.
    pub fn call_raw_data(
        &self,
        operation: &str,
        body: &Value,
        show_server_message: bool,
    ) -> Result<Value, CliError> {
        let op = self.operation(operation)?;
        let encoded = serde_json::to_string(body).map_err(|error| {
            CliError::failure(anyhow!("failed to encode request body: {error}"))
        })?;
        let detail = if show_server_message {
            ErrorDetail::Full
        } else {
            ErrorDetail::CodeOnly
        };
        let mut envelope = self
            .client
            .execute_raw(op, &encoded, detail)
            .map_err(map_engine_error)?;
        Ok(take_data(&mut envelope))
    }

    /// Call an operation whose successful response is an HTTP redirect and
    /// return its validated absolute `Location` URL without following it.
    pub fn call_redirect_location(
        &self,
        operation: &str,
        args: &[(String, String)],
    ) -> Result<String, CliError> {
        let op = self.operation(operation)?;
        self.client
            .execute_redirect_location(op, args, ValidationMode::Strict)
            .map_err(map_engine_error)
    }

    /// Call one list operation, auto-paginating to the end (or to `limit`
    /// rows), and return the merged rows together with WHY the fetch
    /// stopped.
    ///
    /// Truncation and unconfirmed page boundaries are reported on stderr
    /// here, and the truncation is also returned (see [`Rows::incomplete`]).
    pub fn call_rows(
        &self,
        operation: &str,
        args: &[(String, String)],
        limit: Option<u64>,
    ) -> Result<Rows, CliError> {
        let fetched = self.fetch_paged(operation, args, limit)?;
        Ok(report(fetched, warn_truncated))
    }

    /// Call one list operation under the one-page rule of `page`: from its
    /// `--offset`, up to its cap, and report a stop in terms of those flags
    /// (see [`page_notice`]).
    pub fn call_page(
        &self,
        operation: &str,
        args: &[(String, String)],
        page: &PageArgs,
    ) -> Result<Rows, CliError> {
        let mut args = args.to_vec();
        if page.offset > 0 {
            args.push((paging::OFFSET_PARAM.to_string(), page.offset.to_string()));
        }
        let fetched = self.fetch_paged(operation, &args, page.cap())?;
        Ok(report(fetched, |truncation| {
            stdio::write_diagnostic_line(&page_notice(truncation, page.offset));
        }))
    }

    /// Auto-paginate one list operation, up to `limit` rows.
    fn fetch_paged(
        &self,
        operation: &str,
        args: &[(String, String)],
        limit: Option<u64>,
    ) -> Result<Fetched, CliError> {
        let op = self.operation(operation)?;
        let spec = paging::spec_for(op).ok_or_else(|| {
            CliError::failure(anyhow!(
                "internal error: operation {operation:?} does not paginate, \
                 so it cannot be fetched as a list"
            ))
        })?;
        self.client
            .execute_paged(op, args, ValidationMode::Strict, &spec, limit)
            .map_err(map_engine_error)
    }

    /// Look up a compiled operation by name.
    fn operation(&self, operation: &str) -> Result<&'static engine::OpSpec, CliError> {
        ops::find_curated(operation).ok_or_else(|| {
            CliError::failure(anyhow!(
                "internal error: operation {operation:?} is missing from the \
                 compiled API spec"
            ))
        })
    }

    /// Absolute link to a server-provided root-relative path.
    ///
    /// The path is server-controlled, so anything but a plain root-relative
    /// path is rejected.
    pub fn absolute_url(&self, path: &str) -> Result<String, CliError> {
        if !is_safe_relative_path(path) {
            return Err(CliError::failure(anyhow!(
                "the server returned a document path that is not a plain \
                 root-relative path; refusing to build a link from it"
            )));
        }
        Ok(format!("{}{path}", self.origin))
    }
}

/// Percent-encodings that a URL parser turns back into a path separator or
/// a dot segment. Compared case-insensitively.
const ENCODED_SEPARATORS: &[&str] = &["%2e", "%2f", "%5c"];

/// Whether a server-provided path is a plain root-relative URL path.
///
/// Rejects protocol-relative and scheme-bearing values, whitespace,
/// backslashes, `..` segments, and every [`crate::text`] hazard. Also
/// rejects percent-encoded separators and dots, which a browser decodes and
/// normalizes: the printed link and the opened one must agree.
fn is_safe_relative_path(path: &str) -> bool {
    let lowered = path.to_ascii_lowercase();
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.contains(':')
        && !path.split('/').any(|segment| segment == "..")
        && !ENCODED_SEPARATORS
            .iter()
            .any(|encoded| lowered.contains(encoded))
        && !path
            .chars()
            .any(|c| c.is_whitespace() || crate::text::hazard(c).is_some())
}

/// Take the `data` payload out of a response envelope.
///
/// A response without `data` is returned whole, as `otl api` does.
pub fn take_data(envelope: &mut Value) -> Value {
    match envelope.get_mut(DATA_FIELD) {
        Some(data) => data.take(),
        None => envelope.take(),
    }
}

/// The result of an auto-paginated fetch: the rows, plus why it stopped.
#[derive(Debug, Clone, PartialEq)]
pub struct Rows {
    /// The merged rows.
    pub items: Vec<Value>,
    /// Present exactly when the row set may be short of the full result.
    pub truncation: Option<Truncation>,
}

impl Rows {
    /// Whether the row set is short of what the caller ASKED for.
    ///
    /// [`TruncationCause::MaxItems`] is excluded: it only follows `--limit`.
    /// Every other cause means the CLI gave up before the data ran out.
    pub fn incomplete(&self) -> Option<&Truncation> {
        self.truncation
            .as_ref()
            .filter(|truncation| truncation.cause != TruncationCause::MaxItems)
    }

    /// How many rows came back.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no rows came back.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Surface everything a paged fetch has to say, then hand back its rows.
///
/// `warn` reports a truncation, in the vocabulary of the caller's flags.
fn report(fetched: Fetched, warn: impl FnOnce(&Truncation)) -> Rows {
    let Fetched {
        mut value,
        truncation,
        offset_unconfirmed,
    } = fetched;
    if offset_unconfirmed {
        stdio::write_diagnostic_line(UNCONFIRMED_OFFSET_NOTICE);
    }
    if let Some(truncation) = &truncation {
        warn(truncation);
    }
    let items = match take_data(&mut value) {
        Value::Array(rows) => rows,
        // Unreachable: the engine only accepts a page whose items are an
        // array.
        _ => Vec::new(),
    };
    Rows { items, truncation }
}

/// The stderr-and-exit-code message for an incomplete result set.
///
/// Shared by every curated list command.
pub fn incomplete_error(what: &str, truncation: &Truncation) -> CliError {
    CliError::partial(anyhow!(
        "{what} is incomplete: only {} item(s) could be fetched before the \
         CLI's own pagination limit stopped the fetch. The rows that were \
         fetched are valid; narrow the query (for example by collection) and \
         run again to cover the rest.",
        truncation.fetched
    ))
}

/// Stderr warning whenever results may be incomplete, including how to get
/// more.
///
/// Only [`TruncationCause::is_definite`] causes are stated as fact; the
/// others say results *may* be truncated, because the data could have
/// ended exactly at the boundary.
pub fn warn_truncated(truncation: &Truncation) {
    stdio::write_diagnostic_line(&truncation_line(truncation));
}

/// The line [`warn_truncated`] prints.
fn truncation_line(truncation: &Truncation) -> String {
    let remedy = match truncation.cause {
        TruncationCause::MaxItems => "raise or drop --limit to fetch more",
        TruncationCause::PageLimit => {
            "narrow the query, or continue from this point with an \
             `offset=` argument"
        }
        TruncationCause::ManualPage => {
            "a `limit=` argument fetches one page only; drop it to fetch \
             every page, or page manually with `offset=`"
        }
        TruncationCause::OffsetSpaceExhausted => {
            "the pagination offset space is exhausted; narrow the query"
        }
    };
    let certainty = if truncation.cause.is_definite() {
        "results truncated"
    } else {
        "results may be truncated"
    };
    format!(
        "warning: {certainty} after {} items; {remedy}",
        truncation.fetched
    )
}

/// The stderr line for a list command that stopped early, started at
/// `offset`.
///
/// Names the `--offset` that continues: `offset` plus the rows the server
/// returned, counted before any local filter. When that sum does not fit,
/// the offset-space wording of [`warn_truncated`] is used instead.
fn page_notice(truncation: &Truncation, offset: u64) -> String {
    let fetched = truncation.fetched;
    let Some(next) = offset.checked_add(fetched) else {
        return truncation_line(&Truncation {
            fetched,
            cause: TruncationCause::OffsetSpaceExhausted,
        });
    };
    match truncation.cause {
        TruncationCause::MaxItems => format!(
            "notice: stopped after {fetched} rows and more exist; pass \
             --offset {next} for the next page, or --all for every row"
        ),
        TruncationCause::PageLimit => format!(
            "warning: results may be truncated after {fetched} items; \
             continue with --offset {next}, or narrow the query"
        ),
        TruncationCause::ManualPage | TruncationCause::OffsetSpaceExhausted => {
            truncation_line(truncation)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_root_relative_paths() {
        assert!(is_safe_relative_path("/doc/welcome-abc123"));
        assert!(is_safe_relative_path("/collection/eng-9f2"));
    }

    #[test]
    fn rejects_absolute_and_protocol_relative_paths() {
        assert!(!is_safe_relative_path("https://evil.example/doc/x"));
        assert!(!is_safe_relative_path("//evil.example/doc/x"));
        assert!(!is_safe_relative_path("javascript:alert(1)"));
        assert!(!is_safe_relative_path("/doc/x?next=http://evil:1"));
    }

    #[test]
    fn rejects_percent_encoded_separators_and_dot_segments() {
        for path in [
            "/%2e%2e/admin",
            "/%2E%2E/admin",
            "/doc/..%2fadmin",
            "/doc/%5cadmin",
            "/doc/a%2Fb",
        ] {
            assert!(!is_safe_relative_path(path), "accepted {path:?}");
        }
    }

    #[test]
    fn rejects_invisible_and_bidirectional_formatting_characters() {
        // `report-<RLO>fdp` prints as `report-pdf`.
        for path in [
            "/doc/report-\u{202e}fdp",
            "/doc/a\u{200b}b",
            "/doc/\u{feff}x",
            "/doc/\u{2066}x\u{2069}",
            // Neither control characters nor whitespace.
            "/doc/a\u{061c}b",  // ARABIC LETTER MARK
            "/doc/a\u{206a}b",  // INHIBIT SYMMETRIC SWAPPING (deprecated)
            "/doc/a\u{206e}b",  // NATIONAL DIGIT SHAPES (deprecated)
            "/doc/a\u{00ad}b",  // SOFT HYPHEN
            "/doc/a\u{2060}b",  // WORD JOINER
            "/doc/a\u{fff9}b",  // INTERLINEAR ANNOTATION ANCHOR
            "/doc/a\u{e0041}b", // TAG LATIN CAPITAL LETTER A
        ] {
            assert!(!is_safe_relative_path(path), "accepted {path:?}");
        }
    }

    #[test]
    fn the_rejection_set_is_the_whole_format_category() {
        for path in [
            "/doc/a\u{0600}b",  // ARABIC NUMBER SIGN
            "/doc/a\u{06dd}b",  // ARABIC END OF AYAH
            "/doc/a\u{070f}b",  // SYRIAC ABBREVIATION MARK
            "/doc/a\u{0890}b",  // ARABIC POUND MARK ABOVE
            "/doc/a\u{110bd}b", // KAITHI NUMBER SIGN
            "/doc/a\u{13430}b", // Egyptian hieroglyph format control
            "/doc/a\u{1bca0}b", // SHORTHAND FORMAT LETTER OVERLAP
        ] {
            assert!(!is_safe_relative_path(path), "accepted {path:?}");
        }
    }

    #[test]
    fn still_accepts_ordinary_percent_free_unicode_slugs() {
        assert!(is_safe_relative_path("/doc/\u{4e2d}\u{6587}-abc123"));
        assert!(is_safe_relative_path("/doc/caf\u{e9}-9f2"));
    }

    #[test]
    fn rejects_paths_with_control_characters_or_spaces() {
        assert!(!is_safe_relative_path("/doc/a b"));
        assert!(!is_safe_relative_path("/doc/a\nb"));
        assert!(!is_safe_relative_path("/doc/\u{1b}[31m"));
        assert!(!is_safe_relative_path("/doc/a\\b"));
        assert!(!is_safe_relative_path("/doc/../../etc/passwd"));
        assert!(!is_safe_relative_path("doc/relative"));
        assert!(!is_safe_relative_path(""));
    }

    fn rows_with(cause: Option<TruncationCause>) -> Rows {
        Rows {
            items: Vec::new(),
            truncation: cause.map(|cause| Truncation { fetched: 10, cause }),
        }
    }

    #[test]
    fn a_complete_fetch_is_not_incomplete() {
        assert!(rows_with(None).incomplete().is_none());
    }

    #[test]
    fn a_user_requested_limit_is_not_an_incomplete_result() {
        assert!(rows_with(Some(TruncationCause::MaxItems))
            .incomplete()
            .is_none());
    }

    #[test]
    fn every_other_truncation_cause_is_an_incomplete_result() {
        for cause in [
            TruncationCause::PageLimit,
            TruncationCause::ManualPage,
            TruncationCause::OffsetSpaceExhausted,
        ] {
            assert!(
                rows_with(Some(cause)).incomplete().is_some(),
                "{cause:?} was treated as complete"
            );
        }
    }

    #[test]
    fn the_incomplete_error_carries_exit_code_9() {
        let truncation = Truncation {
            fetched: 10_000,
            cause: TruncationCause::PageLimit,
        };
        let error = incomplete_error("the collection listing", &truncation);
        assert_eq!(error.code, crate::exit::ExitCode::Partial);
        assert!(error.to_string().contains("10000"), "{error}");
        assert!(error.to_string().contains("incomplete"), "{error}");
    }

    fn truncated(fetched: u64, cause: TruncationCause) -> Truncation {
        Truncation { fetched, cause }
    }

    #[test]
    fn a_reached_page_names_the_next_offset() {
        assert_eq!(
            page_notice(&truncated(25, TruncationCause::MaxItems), 0),
            "notice: stopped after 25 rows and more exist; pass --offset 25 \
             for the next page, or --all for every row"
        );
    }

    #[test]
    fn the_next_offset_continues_from_the_requested_one() {
        let notice = page_notice(&truncated(25, TruncationCause::MaxItems), 50);
        assert!(notice.contains("pass --offset 75 for"), "{notice}");
    }

    #[test]
    fn the_page_cap_names_the_next_offset() {
        assert_eq!(
            page_notice(&truncated(10_000, TruncationCause::PageLimit), 0),
            "warning: results may be truncated after 10000 items; continue \
             with --offset 10000, or narrow the query"
        );
    }

    #[test]
    fn a_next_offset_past_the_offset_space_is_not_wrapped() {
        let notice = page_notice(&truncated(25, TruncationCause::MaxItems), u64::MAX - 10);
        assert_eq!(
            notice,
            "warning: results may be truncated after 25 items; the pagination \
             offset space is exhausted; narrow the query"
        );
    }

    #[test]
    fn other_causes_keep_the_shared_wording() {
        assert_eq!(
            page_notice(&truncated(10, TruncationCause::OffsetSpaceExhausted), 0),
            "warning: results may be truncated after 10 items; the pagination \
             offset space is exhausted; narrow the query"
        );
    }

    #[test]
    fn take_data_returns_whole_envelope_when_data_is_absent() {
        let mut envelope = serde_json::json!({ "ok": true });
        assert_eq!(take_data(&mut envelope), serde_json::json!({ "ok": true }));
    }

    #[test]
    fn take_data_extracts_the_data_field() {
        let mut envelope = serde_json::json!({ "data": { "id": "d1" }, "ok": true });
        assert_eq!(take_data(&mut envelope), serde_json::json!({ "id": "d1" }));
    }
}
