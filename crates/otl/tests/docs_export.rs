//! `otl docs export` - what ends up in the exported tree, and how the run
//! accounts for it.
//!
//! Robustness and hostile-input cases live in `docs_export_safety.rs`; the
//! two files share their fixtures through `common::export`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::export::{row, server_with, tree, COLLECTION};
use common::{blocking, otl_at};
use predicates::prelude::*;
use serde_json::{json, Value};
use wiremock::matchers::{body_partial_json, method, path as request_path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test(flavor = "multi_thread")]
async fn a_hierarchy_becomes_nested_directories() {
    // Alpha has a child, so it becomes `Alpha/` holding its own `Alpha.md`
    // and the child; Solo is a leaf and stays one file.
    let server = server_with(vec![
        row("a", "Alpha", None),
        row("b", "Beta", Some("a")),
        row("s", "Solo", None),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");

    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    assert_eq!(
        tree(&out),
        BTreeSet::from([
            "Alpha/Alpha.md".to_string(),
            "Alpha/Beta.md".to_string(),
            "Solo.md".to_string(),
        ])
    );
    let alpha = std::fs::read_to_string(out.join("Alpha/Alpha.md")).unwrap();
    // The real title survives as a heading after the front matter.
    assert!(
        alpha.starts_with("---\noutline_id: \"a\"\ntitle: \"Alpha\"\n---\n\n# Alpha\n\n"),
        "{alpha:?}"
    );
    assert!(alpha.contains("body of a"), "{alpha:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_file_names_the_document_it_came_from() {
    // A file name is a sanitized title, so only the id allows a write-back.
    let server = server_with(vec![row("a", "Alpha", None), row("b", "Beta", Some("a"))]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");

    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    for (path, id) in [("Alpha/Alpha.md", "a"), ("Alpha/Beta.md", "b")] {
        let written = std::fs::read_to_string(out.join(path)).unwrap();
        assert!(
            written.contains(&format!("outline_id: \"{id}\"")),
            "{path}: {written:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_front_matter_writes_plain_markdown() {
    let server = server_with(vec![row("a", "Alpha", None)]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");

    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args([
                "docs",
                "export",
                "--no-front-matter",
                "--collection",
                COLLECTION,
                "--out",
            ])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    assert_eq!(
        std::fs::read_to_string(out.join("Alpha.md")).unwrap(),
        "# Alpha\n\nbody of a\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_page_of_the_collection_is_exported() {
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| row(&format!("d{index}"), &format!("Doc {index}"), None))
        .collect();
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .and(body_partial_json(json!({ "offset": 0 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .and(body_partial_json(json!({ "offset": 100 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [row("d100", "Doc 100", None)],
            "pagination": { "offset": 100, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": "x", "title": "T", "text": "body\n" },
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    // 101 documents across two pages.
    assert_eq!(tree(&out).len(), 101);
}

/// A listing row that carries the document's markdown, as Outline's do.
fn row_with_text(index: usize) -> Value {
    let mut listed = row(&format!("d{index}"), &format!("Doc {index}"), None);
    listed["text"] = json!(format!("listed body {index}"));
    listed["urlId"] = json!(format!("url{index}"));
    listed["revision"] = json!(3);
    listed
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_that_carry_their_markdown_are_written_without_a_request_each() {
    let server = MockServer::start().await;
    for (offset, rows) in [(0, 0..100), (100, 100..101)] {
        Mock::given(method("POST"))
            .and(request_path("/api/documents.list"))
            .and(body_partial_json(json!({ "offset": offset })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": rows.map(row_with_text).collect::<Vec<_>>(),
                "pagination": { "offset": offset, "limit": 100 },
            })))
            .mount(&server)
            .await;
    }

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    assert_eq!(tree(&out).len(), 101);
    let calls = server.received_requests().await.unwrap();
    let info = calls
        .iter()
        .filter(|call| call.url.path() == "/api/documents.info")
        .count();
    assert_eq!(info, 0, "a listed body was fetched again");
    assert_eq!(
        std::fs::read_to_string(out.join("Doc 100.md")).unwrap(),
        "---\noutline_id: \"d100\"\noutline_url_id: \"url100\"\ntitle: \"Doc 100\"\n\
         revision: 3\nupdated_at: \"2026-08-01T00:00:00.000Z\"\n---\n\n\
         # Doc 100\n\nlisted body 100\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_failing_document_exits_9_and_the_rest_are_written() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [row("ok", "Good", None), row("bad", "Broken", None)],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .and(body_partial_json(json!({ "id": "ok" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": "ok", "title": "Good", "text": "kept\n" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .and(body_partial_json(json!({ "id": "bad" })))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "ok": false,
            "error": "not_found",
            "message": "Document not found",
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(9), "expected partial failure");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("bad"), "failure not reported: {stderr}");
    assert!(
        stderr.contains("could not be exported"),
        "no summary: {stderr}"
    );
    assert_eq!(tree(&out), BTreeSet::from(["Good.md".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_enumeration_reports_its_own_exit_code_and_writes_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "ok": false,
            "error": "not_found",
            "message": "Collection not found",
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;

    // Not 9: nothing was exported, so this is a plain not-found.
    assert.failure().code(5);
    assert!(tree(&out).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_empty_output_directory_is_refused_before_any_request() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("keep.md"), "mine").unwrap();

    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;

    assert
        .failure()
        .code(2)
        .stderr(predicate::str::contains("--overwrite"));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(out.join("keep.md")).unwrap(),
        "mine"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn overwrite_allows_exporting_into_an_existing_directory() {
    let server = server_with(vec![row("a", "Alpha", None)]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("Alpha.md"), "stale").unwrap();

    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args([
                "docs",
                "export",
                "--collection",
                COLLECTION,
                "--overwrite",
                "--out",
            ])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();

    let written = std::fs::read_to_string(out.join("Alpha.md")).unwrap();
    assert!(written.contains("body of a"), "{written:?}");
    assert!(!written.contains("stale"), "{written:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_written_paths_go_to_stdout_and_progress_to_stderr() {
    let server = server_with(vec![row("a", "Alpha", None)]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    // Non-terminal stdout gets the JSON summary.
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["exported"], json!(["Alpha.md"]));
    assert_eq!(parsed["failed"], json!([]));
    assert!(String::from_utf8_lossy(&output.stderr).contains("exported 1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_collection_exports_nothing_and_says_so() {
    let server = server_with(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert!(output.status.success());
    assert!(tree(&out).is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no documents"));
}

/// Mirrors `paging::MAX_PAGES`; the test below fails if they drift.
const MAX_PAGES: usize = 100;

/// Mount a `documents.list` that never runs out of pages: each page is a
/// full page of one row, until the engine's page cap stops it.
async fn server_that_never_runs_out(row_id: &str) -> MockServer {
    let server = MockServer::start().await;
    for page in 0..MAX_PAGES + 1 {
        Mock::given(method("POST"))
            .and(request_path("/api/documents.list"))
            .and(body_partial_json(json!({ "offset": page })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [row(row_id, "Endless", None)],
                "pagination": { "offset": page, "limit": 1 },
            })))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": row_id, "title": "Endless", "text": "body\n" },
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test(flavor = "multi_thread")]
async fn an_enumeration_stopped_by_the_page_cap_is_not_a_successful_backup() {
    // Written files are kept, but exit code and summary say partial.
    let server = server_that_never_runs_out("d1").await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");

    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(
        output.status.code(),
        Some(9),
        "an incomplete export must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("NOT a complete copy"),
        "the summary must say the export is partial: {stderr}"
    );

    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["complete"], json!(false));
    assert_eq!(parsed["enumeration_truncated"], json!(true));

    // The page cap really was reached, not a mock mismatch.
    let calls = server.received_requests().await.unwrap();
    let list_calls = calls
        .iter()
        .filter(|call| call.url.path() == "/api/documents.list")
        .count();
    assert_eq!(
        list_calls, MAX_PAGES,
        "the fetch did not reach the page cap; MAX_PAGES may have changed"
    );

    // Every page returned the same id: exported once.
    assert_eq!(tree(&out), BTreeSet::from(["Endless.md".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_with_no_markdown_body_is_a_failure_not_an_empty_file() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [row("ok", "Good", None), row("nobody", "Bodyless", None)],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .and(body_partial_json(json!({ "id": "ok" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": "ok", "title": "Good", "text": "kept\n" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .and(body_partial_json(json!({ "id": "nobody" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            // An absent field takes the same code path.
            "data": { "id": "nobody", "title": "Bodyless", "text": null },
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(9));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nobody"), "not reported: {stderr}");
    assert!(stderr.contains("no markdown body"), "{stderr}");
    assert_eq!(tree(&out), BTreeSet::from(["Good.md".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_document_body_is_still_exported() {
    // An empty string is a real body, unlike a missing one.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [row("blank", "Blank", None)],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": "blank", "title": "Blank", "text": "" },
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .assert()
    })
    .await;
    assert.success();
    assert_eq!(tree(&out), BTreeSet::from(["Blank.md".to_string()]));
    assert_eq!(
        std::fs::read_to_string(out.join("Blank.md")).unwrap(),
        "---\noutline_id: \"blank\"\ntitle: \"Blank\"\n---\n\n# Blank\n\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_requested_limit_is_not_reported_as_an_incomplete_export() {
    // `--limit N` stopping at N is the requested outcome: exit 0, as
    // docs/exit-codes.md publishes.
    let server = server_with(vec![
        row("a", "Alpha", None),
        row("b", "Beta", None),
        row("c", "Gamma", None),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");

    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args([
                "docs",
                "export",
                "--collection",
                COLLECTION,
                "--limit",
                "1",
                "--out",
            ])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(
        output.status.code(),
        Some(0),
        "--limit must not be reported as a failure; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["complete"], json!(true));
    assert_eq!(parsed["enumeration_truncated"], json!(false));
    // Still visible that only part of the collection was exported.
    assert_eq!(parsed["limit_reached"], json!(true));
    assert_eq!(tree(&out).len(), 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("truncated"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listing_row_without_an_id_is_counted_as_a_failure() {
    // A listed row with no id is a document the export is missing.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "title": "Unidentified" },
                { "id": "", "title": "Empty id" },
                { "id": 42, "title": "Numeric id" },
                row("ok", "Good", None),
            ],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "id": "ok", "title": "Good", "text": "kept\n" },
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(9));
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["complete"], json!(false));
    let failed = parsed["failed"].as_array().expect("a failed array");
    assert_eq!(failed.len(), 3, "{parsed}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("listing row 1 (Unidentified)"), "{stderr}");
    assert!(stderr.contains("no usable id"), "{stderr}");
    assert_eq!(tree(&out), BTreeSet::from(["Good.md".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_row_is_not_counted_as_a_failure() {
    // A repeated id is not a missing document.
    let server = server_with(vec![row("a", "Alpha", None), row("a", "Alpha", None)]).await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(0));
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["complete"], json!(true));
    assert_eq!(tree(&out), BTreeSet::from(["Alpha.md".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_of_only_unusable_rows_does_not_claim_to_be_empty() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "title": "Unidentified" }],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(9));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("no documents to export"),
        "claimed the collection was empty while reporting a failure: {stderr}"
    );
    assert!(stderr.contains("listing row 1"), "{stderr}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unusable_row_has_no_id_to_retry_with() {
    // `failed[].id` is what a script feeds back to the API, so it is null
    // rather than a human-readable stand-in.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "title": "Unidentified" },
                row("ok", "Good", None),
            ],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "ok": false,
            "error": "not_found",
            "message": "Document not found",
        })))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    let uri = server.uri();
    let target = out.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(9));
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let failed = parsed["failed"].as_array().expect("a failed array");
    assert_eq!(failed.len(), 2, "{parsed}");

    let unusable = failed
        .iter()
        .find(|entry| entry["id"].is_null())
        .expect("the unusable row must report a null id");
    assert_eq!(unusable["label"], json!("listing row 1 (Unidentified)"));

    let retryable = failed
        .iter()
        .find(|entry| !entry["id"].is_null())
        .expect("the document with an id");
    assert_eq!(retryable["id"], json!("ok"));
    assert_eq!(retryable["label"], json!("ok"));
}
