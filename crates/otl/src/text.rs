//! One classification of characters that are unsafe to print, shared by
//! every surface that renders foreign text for a human: config diagnostics,
//! table cells, completion descriptions and the diagnostic stream.
//!
//! [`hazard`] returns an exhaustive enum, so each surface chooses how to
//! render a category but cannot ignore one. The table itself is
//! [`engine::text`], so the engine's scrub of server text uses the same one.
//!
//! A server response in `--json` is exempt: it is emitted exactly as it
//! arrived so it round-trips (`json_mode_is_exempt_from_hazard_scrubbing`).
//! JSON that `otl` authors, such as `doctor`, `api describe` and `auth`
//! results, is not exempt and goes through
//! [`crate::render::render_json_scrubbed`]. `otl docs export --json` is a
//! known exception: it carries a document id verbatim so a script can retry.

/// Maximum length, in characters, of a piece of foreign text quoted into a
/// diagnostic line.
const MAX_QUOTED_CHARS: usize = 80;

/// Marker appended when quoted text was cut short.
const ELLIPSIS: char = '\u{2026}';

/// The hazard classification, and the classifier itself, from the engine.
pub use engine::text::{has_hazard, hazard, Hazard};

/// Make foreign text, such as a title, id or file name, safe to embed in one
/// line of a diagnostic.
///
/// Every hazard is removed rather than marked, newlines included, unlike the
/// scrub in [`crate::stdio`]: a quoted value must not add a line and pose
/// as another entry. The result is length-bounded.
pub fn quote(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| match hazard(c) {
            None => Some(c),
            // A space, so the words around it do not fuse.
            Some(Hazard::Control) => Some(' '),
            Some(Hazard::BidiFormat | Hazard::Invisible | Hazard::Joiner) => None,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_QUOTED_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(MAX_QUOTED_CHARS).collect();
    out.push(ELLIPSIS);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{quote, ELLIPSIS, MAX_QUOTED_CHARS};

    #[test]
    fn quoting_neutralizes_terminal_control_sequences() {
        // OSC 52 sets the system clipboard from a document title.
        let quoted = quote("before\u{1b}]52;c;cGF5bG9hZA==\u{7}after");
        assert!(!quoted.contains('\u{1b}'), "{quoted:?}");
        assert!(!quoted.contains('\u{7}'), "{quoted:?}");
    }

    #[test]
    fn quoting_keeps_a_value_on_one_line() {
        let quoted = quote("real title\n  fake-id: forged failure");
        assert!(!quoted.contains('\n'), "{quoted:?}");
        assert!(quoted.starts_with("real title"), "{quoted:?}");
    }

    #[test]
    fn quoting_drops_every_invisible_category() {
        assert_eq!(quote("report-\u{202e}fdp"), "report-fdp");
        assert_eq!(quote("a\u{200b}b"), "ab");
        assert_eq!(quote("a\u{200d}b"), "ab");
        assert_eq!(quote("a\u{e0067}b"), "ab");
        assert_eq!(quote("a\u{070f}b"), "ab");
    }

    #[test]
    fn quoting_bounds_the_length() {
        let quoted = quote(&"a".repeat(500));
        assert_eq!(quoted.chars().count(), MAX_QUOTED_CHARS + 1);
        assert!(quoted.ends_with(ELLIPSIS));
    }

    #[test]
    fn quoting_leaves_ordinary_titles_alone() {
        assert_eq!(quote("Deploy runbook"), "Deploy runbook");
        assert_eq!(quote("  padded  "), "padded");
        assert_eq!(quote(""), "");
        assert_eq!(
            quote("\u{4e2d}\u{6587}\u{6807}\u{9898}"),
            "\u{4e2d}\u{6587}\u{6807}\u{9898}"
        );
    }
}
