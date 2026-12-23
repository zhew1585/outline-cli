//! Reporting one document after `otl docs create` or `otl docs update`
//! wrote it.
//!
//! The receipt keeps only [`RECEIPT_FIELDS`]: Outline answers a write with
//! the whole stored document, body included, and echoing that back costs as
//! much as the page. The full response stays available from `otl docs view
//! <id> --json` and `otl api documents.update`.

use anyhow::anyhow;
use serde_json::{Map, Value};

use crate::exit::CliError;
use crate::fields::{self, Column};
use crate::render::{self, OutputMode};
use crate::session::Session;
use crate::stdio;

/// Labelled fields shown in human-readable mode, in order.
const FIELDS: &[Column] = &[
    Column::plain("id", "/id"),
    Column::plain("title", "/title"),
    Column::timestamp("updated", "/updatedAt"),
    Column::plain("revision", "/revision"),
];

/// The fields a write receipt keeps, in the response schema's own order:
/// where the write landed and which version it is now. `publishedAt` tells
/// a draft from a published document (table mode shows it as [`status`]).
const RECEIPT_FIELDS: &[&str] = &[
    "id",
    "collectionId",
    "parentDocumentId",
    "title",
    "url",
    "urlId",
    "revision",
    "createdAt",
    "updatedAt",
    "publishedAt",
];

/// Print one document's metadata.
///
/// `Json` mode prints the receipt; `Table` mode prints the labelled
/// essentials, including the absolute URL and whether it is a draft.
pub fn report(session: &Session, document: &Value, mode: OutputMode) -> Result<(), CliError> {
    if mode == OutputMode::Json {
        let rendered = render::render_json_scrubbed(&receipt(document))
            .map_err(|error| CliError::failure(anyhow!("failed to render response: {error}")))?;
        return stdio::write_data_line(&rendered);
    }
    let url = link(session, document);
    stdio::write_data_line(&render::render_pairs(&pairs(document, url)))
}

/// The write receipt: [`RECEIPT_FIELDS`] of the stored document.
///
/// A non-object response is forwarded whole. An object holding none of the
/// receipt fields is forwarded with a diagnostic rather than projected to
/// `{}`, and never turned into a failure, since the write already happened.
/// Fields the server did not send stay absent, not null.
fn receipt(document: &Value) -> Value {
    let Some(fields) = document.as_object() else {
        return document.clone();
    };
    let kept: Map<String, Value> = RECEIPT_FIELDS
        .iter()
        .filter_map(|name| fields.get_key_value(*name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    if kept.is_empty() {
        stdio::write_diagnostic_line(
            "warning: the response holds none of the expected document \
             fields; reporting it unfiltered",
        );
        return document.clone();
    }
    Value::Object(kept)
}

/// The labelled essentials of one document, in display order.
///
/// Fields the server did not send are dropped rather than shown blank;
/// `status` is always present.
fn pairs(document: &Value, url: Option<String>) -> Vec<(&'static str, String)> {
    let mut pairs: Vec<(&'static str, String)> = FIELDS
        .iter()
        .map(|column| (column.header, fields::cell(document, column)))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    if let Some(url) = url {
        pairs.push(("url", url));
    }
    pairs.push(("status", status(document).to_string()));
    pairs
}

/// The document's absolute URL, or `None` with a diagnostic.
///
/// A link that cannot be built must not fail the command: the write already
/// happened, and a failure would invite a duplicate retry.
fn link(session: &Session, document: &Value) -> Option<String> {
    let path = fields::string_at(document, "/url")?;
    match session.absolute_url(path) {
        Ok(url) => Some(url),
        Err(error) => {
            stdio::write_diagnostic_line(&format!("warning: {error}"));
            None
        }
    }
}

/// Whether the document is published or still a draft.
///
/// Outline reports this through `publishedAt`, which is null for a draft.
fn status(document: &Value) -> &'static str {
    match document.pointer("/publishedAt") {
        Some(Value::String(_)) => "published",
        _ => "draft",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    fn document() -> Value {
        json!({
            "id": "doc-1",
            "title": "Release notes",
            "updatedAt": "2026-08-20T15:30:37.000Z",
            "revision": 4,
            "url": "/doc/release-notes-abc123",
            "publishedAt": "2026-08-20T15:30:37.000Z",
        })
    }

    /// [`document`] as the API actually answers a write: the body, the
    /// rich-text mirror of the body, and the nested actor objects.
    fn full_response() -> Value {
        let mut document = document();
        document["text"] = json!("# Release notes\n\nthe whole page\n");
        document["data"] = json!({ "type": "doc", "content": [] });
        document["collectionId"] = json!("col-1");
        document["tasks"] = json!({ "completed": 0, "total": 0 });
        document["collaboratorIds"] = json!(["user-1"]);
        document["updatedBy"] = json!({ "id": "user-1", "name": "Ada" });
        document
    }

    #[test]
    fn the_receipt_keeps_identity_and_drops_the_body() {
        let receipt = receipt(&full_response());
        for kept in ["id", "title", "url", "revision", "updatedAt", "publishedAt"] {
            assert!(receipt.get(kept).is_some(), "{kept} missing: {receipt}");
        }
        assert_eq!(receipt["collectionId"], json!("col-1"));
        // None of the unbounded fields or nested actors survive.
        for dropped in ["text", "data", "tasks", "collaboratorIds", "updatedBy"] {
            assert!(
                receipt.get(dropped).is_none(),
                "{dropped} survived: {receipt}"
            );
        }
    }

    #[test]
    fn the_receipt_is_a_small_fraction_of_the_response() {
        let mut response = full_response();
        response["text"] = json!("x".repeat(46 * 1024));
        let full = render::render_json_scrubbed(&response).unwrap();
        let slim = render::render_json_scrubbed(&receipt(&response)).unwrap();
        assert!(
            slim.len() * 50 < full.len(),
            "receipt is {} bytes against {} bytes of response",
            slim.len(),
            full.len()
        );
    }

    #[test]
    fn receipt_fields_the_server_did_not_send_are_absent_rather_than_null() {
        let receipt = receipt(&json!({ "id": "doc-1", "text": "body" }));
        assert_eq!(receipt, json!({ "id": "doc-1" }));
    }

    #[test]
    fn a_response_holding_no_known_field_is_forwarded_rather_than_emptied() {
        // Reporting `{}` here would read as "written, and here is nothing".
        let strange = json!({ "unexpected": "shape" });
        assert_eq!(receipt(&strange), strange);
        let not_an_object = json!("done");
        assert_eq!(receipt(&not_an_object), not_an_object);
    }

    #[test]
    fn reports_the_essentials_of_a_published_document() {
        let url = Some("https://docs.example.com/doc/release-notes-abc123".to_string());
        // Golden file: byte-for-byte, including label alignment.
        assert_eq!(
            format!("{}\n", render::render_pairs(&pairs(&document(), url))),
            include_str!("../../../tests/golden/docs_detail_pairs.txt")
        );
    }

    #[test]
    fn a_url_that_could_not_be_built_is_simply_absent() {
        let rendered = render::render_pairs(&pairs(&document(), None));
        assert!(!rendered.contains("url"), "{rendered}");
        assert!(rendered.contains("doc-1"), "{rendered}");
    }

    #[test]
    fn a_draft_is_labelled_as_such() {
        let mut document = document();
        document["publishedAt"] = Value::Null;
        let rendered = render::render_pairs(&pairs(&document, None));
        let status = rendered.lines().last().unwrap_or_default();
        assert!(status.starts_with("status"), "{rendered}");
        assert!(status.ends_with("draft"), "{rendered}");
    }

    #[test]
    fn absent_fields_are_dropped_rather_than_shown_blank() {
        let document = json!({ "id": "doc-1" });
        let rendered = render::render_pairs(&pairs(&document, None));
        assert!(!rendered.contains("title"), "{rendered}");
        assert!(!rendered.contains("revision"), "{rendered}");
    }

    #[test]
    fn a_title_cannot_smuggle_terminal_escapes_or_line_breaks() {
        let mut document = document();
        document["title"] = json!("evil\u{1b}[31m\nstatus  published");
        let rendered = render::render_pairs(&pairs(&document, None));
        assert!(!rendered.contains('\u{1b}'), "escape survived: {rendered}");
        // The forged extra line must have been folded into the title cell.
        assert_eq!(
            rendered.lines().count(),
            pairs(&document, None).len(),
            "{rendered}"
        );
    }
}
