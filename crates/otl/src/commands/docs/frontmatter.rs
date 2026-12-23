//! YAML frontmatter: written by `otl docs export`, removed by `otl docs
//! create` and `otl docs update`.
//!
//! A file name cannot be turned back into a document id, so each exported
//! file carries a block naming its document:
//!
//! ```text
//! ---
//! outline_id: "55baa74a-bad1-4b16-a0d0-ec103c656b8e"
//! outline_url_id: "engKBTOaWe"
//! title: "Billing dunning - design"
//! revision: 15
//! updated_at: "2026-08-27T16:17:58.967Z"
//! ---
//! ```
//!
//! [`split`] removes it from every body read back in, so round trips do not
//! pile blocks into the document. Every string is double-quoted, since a
//! title can change what a plain YAML scalar means.
//!
//! A markdown document may open with `---` as a horizontal rule, and
//! stripping that would silently delete text. So [`split`] removes a block
//! only when it is fenced on both sides, every line is `key: value`, and it
//! declares `outline_id` or `outline_url_id`. Other tools' frontmatter is
//! sent as body.

use serde_json::Value;

use crate::fields;

/// Fence line that opens and closes the block.
const FENCE: &str = "---";

/// The alternative closing fence YAML allows (end of document).
const END_FENCE: &str = "...";

/// Key holding the document's UUID.
const ID_KEY: &str = "outline_id";

/// Key holding the document's short url id.
const URL_ID_KEY: &str = "outline_url_id";

/// Key holding the revision the local copy was taken from.
const REVISION_KEY: &str = "revision";

/// Longest frontmatter block [`split`] will consider, in lines.
///
/// Keeps an unclosed leading `---` from being scanned to the end of the
/// document.
const MAX_BLOCK_LINES: usize = 64;

/// What a leading frontmatter block told us about the document.
///
/// Only the fields a write acts on are parsed; the rest of the block is
/// removed and ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontMatter {
    /// `outline_id` - the document's UUID.
    pub id: Option<String>,
    /// `outline_url_id` - the short id from the document's URL, which a
    /// caller may use instead of the UUID.
    pub url_id: Option<String>,
    /// `revision` - which version of the document this copy was taken from.
    pub revision: Option<u64>,
}

impl FrontMatter {
    /// Whether `candidate` names the document this block describes.
    ///
    /// Accepts every spelling the rest of the CLI accepts: the UUID, the
    /// bare `urlId` (`engKBTOaWe`), and the URL slug
    /// (`billing-dunning-engKBTOaWe`). A block that names no id matches
    /// anything.
    pub fn names(&self, candidate: &str) -> bool {
        if self.id.is_none() && self.url_id.is_none() {
            return true;
        }
        let candidate = tail(candidate);
        if self.id.as_deref() == Some(candidate) {
            return true;
        }
        let Some(url_id) = self.url_id.as_deref() else {
            return false;
        };
        // A slug ends in the url id after a hyphen; requiring the hyphen
        // rejects ids that merely end in the same characters.
        candidate == url_id
            || candidate
                .strip_suffix(url_id)
                .is_some_and(|slug| slug.ends_with('-'))
    }

    /// The id to write to, preferring the UUID.
    pub fn document_id(&self) -> Option<&str> {
        self.id.as_deref().or(self.url_id.as_deref())
    }
}

/// The frontmatter block for one `documents.info` response.
///
/// `None` when the response carried none of the fields. Absent fields are
/// omitted rather than written as `null`.
pub fn block(document: &Value) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for (key, pointer) in [(ID_KEY, "/id"), (URL_ID_KEY, "/urlId"), ("title", "/title")] {
        if let Some(text) = fields::string_at(document, pointer) {
            lines.push(format!("{key}: {}", quote(text)));
        }
    }
    // Written unquoted; a non-numeric revision is left out.
    if let Some(revision) = document.pointer("/revision").and_then(Value::as_u64) {
        lines.push(format!("{REVISION_KEY}: {revision}"));
    }
    if let Some(text) = fields::string_at(document, "/updatedAt") {
        lines.push(format!("updated_at: {}", quote(text)));
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("{FENCE}\n{}\n{FENCE}\n", lines.join("\n")))
}

/// Split a leading frontmatter block off a document body.
///
/// Returns the block's parsed fields (when there was one) and the body
/// without it. The blank line the writer puts after the closing fence is
/// consumed too, so an exported body round-trips byte-identical. Every
/// rejection returns the input unchanged.
pub fn split(text: &str) -> (Option<FrontMatter>, &str) {
    let Some(rest) = strip_line(text, FENCE) else {
        return (None, text);
    };
    let mut body = rest;
    let mut front = FrontMatter::default();
    // Whether the block declared an id key, even an empty one.
    let mut identified = false;
    for _ in 0..MAX_BLOCK_LINES {
        let (line, after) = next_line(body);
        if line.trim_end() == FENCE || line.trim_end() == END_FENCE {
            if !identified {
                return (None, text);
            }
            let after = strip_line(after, "").unwrap_or(after);
            return (Some(front), after);
        }
        let Some((key, value)) = entry(line) else {
            // Not frontmatter, most likely a horizontal rule.
            return (None, text);
        };
        identified |= absorb(&mut front, key, value);
        if after.is_empty() {
            return (None, text);
        }
        body = after;
    }
    (None, text)
}

/// Record one recognized key, reporting whether it was an id key.
fn absorb(front: &mut FrontMatter, key: &str, value: &str) -> bool {
    match key {
        ID_KEY => front.id = non_empty(unquote(value)),
        URL_ID_KEY => front.url_id = non_empty(unquote(value)),
        REVISION_KEY => front.revision = unquote(value).parse().ok(),
        _ => return false,
    }
    matches!(key, ID_KEY | URL_ID_KEY)
}

/// `text` unless it is empty.
fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// The last path segment of `candidate`, or `candidate` itself.
///
/// Reduces a pasted URL to the slug at its end; a no-op for a bare id.
fn tail(candidate: &str) -> &str {
    let trimmed = candidate.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, last)) if !last.is_empty() => last,
        _ => trimmed,
    }
}

/// `text` with a leading line equal to `expected` (ignoring a trailing
/// carriage return) removed, or `None` when the first line is something
/// else. An `expected` of `""` consumes one blank line.
fn strip_line<'a>(text: &'a str, expected: &str) -> Option<&'a str> {
    let (line, rest) = next_line(text);
    (line.trim_end_matches('\r') == expected).then_some(rest)
}

/// The first line of `text` (without its newline) and everything after it.
fn next_line(text: &str) -> (&str, &str) {
    match text.split_once('\n') {
        Some((line, rest)) => (line, rest),
        None => (text, ""),
    }
}

/// The key and value of one `key: value` line, or `None` when the line is
/// not one.
///
/// A blank line comes back as a key that matches nothing.
fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches('\r');
    if line.trim().is_empty() {
        return Some(("", ""));
    }
    // Indentation would mean a nested value, which is never written.
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let (key, value) = line.split_once(':')?;
    let usable = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    usable.then(|| (key, value.trim()))
}

/// One YAML scalar as its string value.
///
/// Handles single and double quotes and passes a plain scalar through
/// trimmed. An unterminated quote is treated as plain text.
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        return value[1..value.len() - 1].replace("''", "'");
    }
    if !(bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"') {
        return value.trim().to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value[1..value.len() - 1].chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => out.extend(escape_code(&mut chars, 4)),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The character named by a `\u`/`\U` escape's next `width` hex digits.
fn escape_code(chars: &mut std::str::Chars<'_>, width: usize) -> Option<char> {
    let digits: String = chars.by_ref().take(width).collect();
    u32::from_str_radix(&digits, 16)
        .ok()
        .and_then(char::from_u32)
}

/// One string as a double-quoted YAML scalar.
///
/// Control characters become `\u` escapes, so a title holding a newline
/// cannot write a key of its own.
fn quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;

    fn document() -> Value {
        json!({
            "id": "55baa74a-bad1-4b16-a0d0-ec103c656b8e",
            "urlId": "engKBTOaWe",
            "title": "Billing dunning",
            "revision": 15,
            "updatedAt": "2026-08-27T16:17:58.967Z",
            "text": "body",
        })
    }

    #[test]
    fn writes_the_documented_block() {
        assert_eq!(
            block(&document()).unwrap(),
            "---\n\
             outline_id: \"55baa74a-bad1-4b16-a0d0-ec103c656b8e\"\n\
             outline_url_id: \"engKBTOaWe\"\n\
             title: \"Billing dunning\"\n\
             revision: 15\n\
             updated_at: \"2026-08-27T16:17:58.967Z\"\n\
             ---\n"
        );
    }

    #[test]
    fn fields_the_server_did_not_send_are_omitted_not_nulled() {
        let block = block(&json!({ "id": "doc-1" })).unwrap();
        assert_eq!(block, "---\noutline_id: \"doc-1\"\n---\n");
        assert!(!block.contains("null"), "{block:?}");
    }

    #[test]
    fn a_response_with_none_of_the_fields_gets_no_block() {
        assert_eq!(block(&json!({ "text": "body" })), None);
        assert_eq!(block(&json!("not an object")), None);
    }

    #[test]
    fn a_revision_that_is_not_a_number_is_left_out() {
        let block = block(&json!({ "id": "doc-1", "revision": "15" })).unwrap();
        assert!(!block.contains("revision"), "{block:?}");
    }

    #[test]
    fn a_title_cannot_break_out_of_the_block() {
        let block = block(&json!({
            "id": "doc-1",
            "title": "evil\noutline_id: \"other\"",
        }))
        .unwrap();
        let file = format!("{block}\nbody\n");
        let (front, body) = split(&file);
        let front = front.unwrap();
        assert_eq!(front.id.as_deref(), Some("doc-1"));
        assert_eq!(body, "body\n");
    }

    #[test]
    fn a_title_holding_quotes_backslashes_and_controls_round_trips() {
        for title in [
            "a \"quoted\" title",
            "back\\slash",
            "tab\there",
            "bell\u{7}",
            "- leading dash",
            "null",
            "12345",
            "colon: inside",
        ] {
            let block = block(&json!({ "id": "doc-1", "title": title })).unwrap();
            let value = block
                .lines()
                .find_map(|line| line.strip_prefix("title: "))
                .unwrap();
            assert_eq!(unquote(value), title, "{title:?} became {value:?}");
        }
    }

    #[test]
    fn what_export_writes_is_what_a_write_strips() {
        let block = block(&document()).unwrap();
        let body = "# Billing dunning\n\nbody\n";
        let file = format!("{block}\n{body}");
        let (front, stripped) = split(&file);
        let front = front.unwrap();
        assert_eq!(
            front.id.as_deref(),
            Some("55baa74a-bad1-4b16-a0d0-ec103c656b8e")
        );
        assert_eq!(front.url_id.as_deref(), Some("engKBTOaWe"));
        assert_eq!(front.revision, Some(15));
        // Byte-identical to the body the block was written in front of.
        assert_eq!(stripped, body);
    }

    #[test]
    fn a_document_opening_with_a_horizontal_rule_is_left_alone() {
        for text in [
            // A rule, then prose - no closing fence at all.
            "---\n\nSome prose about the thing.\n",
            // Two rules with prose between them: fenced on both sides, but
            // the inside is not `key: value`.
            "---\nSome prose.\n---\n\nMore.\n",
            // A list, which a sloppier check would read as keys.
            "---\n- one\n- two\n---\n",
            // Indented, so a nested value this module never writes.
            "---\n  key: value\n---\n",
            // Prose with a colon, fenced on both sides: only the missing
            // outline id keeps it.
            "---\nNote: this is a rule, not metadata\n---\n\nMore.\n",
            // Another tool's frontmatter. Not ours to remove.
            "---\ntitle: Notes\ntags: a, b\n---\n\nbody\n",
        ] {
            let (front, body) = split(text);
            assert_eq!(front, None, "{text:?} was taken as frontmatter");
            assert_eq!(body, text);
        }
    }

    #[test]
    fn an_id_key_is_what_identifies_the_block_even_when_it_is_empty() {
        // The marker is the key, not a usable value.
        let (front, body) = split("---\noutline_id: \"\"\ntitle: Notes\n---\n\nbody\n");
        assert_eq!(front.unwrap().id, None);
        assert_eq!(body, "body\n");
    }

    #[test]
    fn the_short_id_alone_also_identifies_the_block() {
        let (front, body) = split("---\noutline_url_id: engKBTOaWe\n---\n\nbody\n");
        assert_eq!(front.unwrap().url_id.as_deref(), Some("engKBTOaWe"));
        assert_eq!(body, "body\n");
    }

    #[test]
    fn an_unclosed_block_is_left_alone_rather_than_swallowing_the_document() {
        let text = format!("---\nkey: value\n{}", "prose\n".repeat(200));
        let (front, body) = split(&text);
        assert_eq!(front, None);
        assert_eq!(body, text);
    }

    #[test]
    fn a_block_longer_than_the_cap_is_left_alone() {
        let keys = (0..MAX_BLOCK_LINES + 2)
            .map(|n| format!("k{n}: v"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = format!("---\n{keys}\n---\n\nbody\n");
        assert_eq!(split(&text), (None, text.as_str()));
    }

    #[test]
    fn unknown_keys_are_removed_from_the_body_and_otherwise_ignored() {
        let (front, body) = split("---\nauthor: someone\noutline_id: doc-1\n---\n\nbody\n");
        assert_eq!(front.unwrap().id.as_deref(), Some("doc-1"));
        assert_eq!(body, "body\n");
    }

    #[test]
    fn blank_lines_inside_a_block_are_allowed() {
        let (front, body) = split("---\noutline_id: doc-1\n\nrevision: 3\n---\nbody\n");
        let front = front.unwrap();
        assert_eq!(front.id.as_deref(), Some("doc-1"));
        assert_eq!(front.revision, Some(3));
        assert_eq!(body, "body\n");
    }

    #[test]
    fn crlf_files_are_handled() {
        let (front, body) = split("---\r\noutline_id: doc-1\r\n---\r\n\r\nbody\r\n");
        assert_eq!(front.unwrap().id.as_deref(), Some("doc-1"));
        assert_eq!(body, "body\r\n");
    }

    #[test]
    fn either_spelling_of_the_id_names_the_document() {
        let front = FrontMatter {
            id: Some("55baa74a".to_string()),
            url_id: Some("engKBTOaWe".to_string()),
            revision: None,
        };
        assert!(front.names("55baa74a"));
        // A caller who copied the short id out of the URL is not in
        // conflict with the UUID in the file.
        assert!(front.names("engKBTOaWe"));
        assert!(!front.names("something-else"));
        assert_eq!(front.document_id(), Some("55baa74a"));
    }

    #[test]
    fn the_slug_form_out_of_a_url_names_the_document_too() {
        // `otl-e2e-2peEK9IF9n` is the slug every other otl command accepts.
        let front = FrontMatter {
            id: Some("3b9070da-cb1a-4c8f-83ab-2c6bb168ea93".to_string()),
            url_id: Some("2peEK9IF9n".to_string()),
            revision: None,
        };
        for spelling in [
            "3b9070da-cb1a-4c8f-83ab-2c6bb168ea93",
            "2peEK9IF9n",
            "otl-e2e-2peEK9IF9n",
            "billing-dunning-2peEK9IF9n",
            "https://docs.example.com/doc/otl-e2e-2peEK9IF9n",
            "https://docs.example.com/doc/otl-e2e-2peEK9IF9n/",
        ] {
            assert!(front.names(spelling), "{spelling} was called a conflict");
        }
    }

    #[test]
    fn a_different_document_is_still_a_conflict() {
        let front = FrontMatter {
            id: Some("3b9070da-cb1a-4c8f-83ab-2c6bb168ea93".to_string()),
            url_id: Some("2peEK9IF9n".to_string()),
            revision: None,
        };
        for spelling in [
            "other-doc",
            // Ends in the same characters, but is not the slug of this
            // document: the hyphen is what separates a slug from its id.
            "X2peEK9IF9n",
            // A prefix of the url id, not the url id.
            "2peEK9IF",
            "https://docs.example.com/doc/other-doc-abcdefghij",
        ] {
            assert!(!front.names(spelling), "{spelling} was accepted");
        }
    }

    #[test]
    fn a_slug_still_matches_when_the_block_has_only_the_short_id() {
        let front = FrontMatter {
            id: None,
            url_id: Some("2peEK9IF9n".to_string()),
            revision: None,
        };
        assert!(front.names("otl-e2e-2peEK9IF9n"));
        assert!(!front.names("otl-e2e-somethingelse"));
    }

    #[test]
    fn a_block_naming_no_id_contradicts_nothing() {
        assert!(FrontMatter::default().names("anything"));
        assert_eq!(FrontMatter::default().document_id(), None);
    }

    #[test]
    fn a_url_id_alone_is_usable_as_the_document_id() {
        let front = FrontMatter {
            id: None,
            url_id: Some("engKBTOaWe".to_string()),
            revision: None,
        };
        assert_eq!(front.document_id(), Some("engKBTOaWe"));
    }

    #[test]
    fn an_unquoted_value_is_read_too() {
        // Written by hand, or by a tool that does not quote.
        let (front, _) = split("---\noutline_id: doc-1\nrevision: 7\n---\n");
        let front = front.unwrap();
        assert_eq!(front.id.as_deref(), Some("doc-1"));
        assert_eq!(front.revision, Some(7));
    }

    #[test]
    fn an_empty_id_reads_as_absent_rather_than_as_an_empty_document_id() {
        let (front, _) = split("---\noutline_id: \"\"\n---\n");
        assert_eq!(front.unwrap().id, None);
    }

    #[test]
    fn a_body_that_is_only_a_block_leaves_nothing_behind() {
        let (front, body) = split("---\noutline_id: doc-1\n---\n");
        assert_eq!(front.unwrap().id.as_deref(), Some("doc-1"));
        assert_eq!(body, "");
    }
}
