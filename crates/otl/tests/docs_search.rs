//! `otl docs search <query>`.
//!
//! The table only appears on a TTY, so it is golden-tested next to the code.
//! This covers the request, the `--json` payload, `--all` pagination and
//! the paging notice.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{blocking, otl_at};
use predicates::prelude::*;
use serde_json::{json, Value};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A syntactically valid collection id (`format: uuid` in the spec).
const COLLECTION: &str = "77777777-7777-4777-8777-777777777777";

/// One search hit as the API shapes it: a context snippet plus the document.
fn hit(id: &str, title: &str, collection: &str) -> Value {
    json!({
        "context": "the deploy step runs on every merge",
        "ranking": 1.18,
        "document": {
            "id": id,
            "title": title,
            "collectionId": collection,
            "updatedAt": "2026-08-20T15:30:37.000Z",
        }
    })
}

/// A one-page search response (fewer rows than the applied page size, so
/// auto-pagination stops after it).
fn one_page(hits: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": hits,
        "pagination": { "offset": 0, "limit": 100 },
        "status": 200,
        "ok": true,
    }))
}

#[tokio::test(flavor = "multi_thread")]
async fn json_output_carries_the_document_id_for_scripts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .and(body_partial_json(json!({ "query": "deploy" })))
        .respond_with(one_page(vec![hit("doc-1", "Deploy runbook", "col-1")]))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "search", "deploy", "--json"])
            .output()
            .unwrap()
    })
    .await;

    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed[0]["document"]["id"], json!("doc-1"));
    assert_eq!(
        parsed[0]["context"],
        json!("the deploy step runs on every merge")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_terminal_stdout_is_json_without_any_escape_sequences() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .respond_with(one_page(vec![hit("doc-1", "Deploy runbook", "col-1")]))
        .mount(&server)
        .await;

    let uri = server.uri();
    let assert = blocking(move || otl_at(&uri).args(["docs", "search", "deploy"]).assert()).await;

    assert
        .success()
        .stdout(predicate::str::contains("\"doc-1\""))
        .stdout(predicate::str::contains('\u{1b}').not());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_query_and_collection_filter_reach_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .and(body_partial_json(json!({
            "query": "deploy",
            "collectionId": COLLECTION,
            "offset": 0,
            "limit": 26,
        })))
        .respond_with(one_page(vec![]))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let assert = blocking(move || {
        otl_at(&uri)
            .args([
                "docs",
                "search",
                "deploy",
                "--collection",
                COLLECTION,
                "--json",
            ])
            .assert()
    })
    .await;
    assert.success();
}

#[tokio::test(flavor = "multi_thread")]
async fn all_fetches_results_beyond_one_page() {
    // A full first page makes the engine ask for a second.
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| hit(&format!("doc-{index}"), "Page one", "col-1"))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .and(body_partial_json(json!({ "offset": 0 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .and(body_partial_json(json!({ "offset": 100 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [hit("doc-100", "Page two", "col-1")],
            "pagination": { "offset": 100, "limit": 100 },
        })))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "search", "deploy", "--json", "--all"])
            .output()
            .unwrap()
    })
    .await;

    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.as_array().map(Vec::len), Some(101));
    assert_eq!(parsed[100]["document"]["id"], json!("doc-100"));
}

#[tokio::test(flavor = "multi_thread")]
async fn limit_stops_with_a_notice_naming_the_next_page() {
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| hit(&format!("doc-{index}"), "Hit", "col-1"))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "search", "deploy", "--json", "--limit", "3"])
            .output()
            .unwrap()
    })
    .await;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.as_array().map(Vec::len), Some(3));
    assert_eq!(
        stderr,
        "notice: stopped after 3 rows and more exist; pass --offset 3 for \
         the next page, or --all for every row\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unauthorized_search_exits_4() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "ok": false,
            "error": "authentication_required",
            "message": "Authentication error",
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let assert = blocking(move || otl_at(&uri).args(["docs", "search", "deploy"]).assert()).await;

    assert
        .failure()
        .code(4)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("authentication failed"));
}

#[test]
fn a_search_without_configuration_exits_2_before_any_request() {
    common::otl()
        .args(["docs", "search", "deploy"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("OUTLINE_URL"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_stopped_by_the_page_cap_does_not_exit_0() {
    // The hits still go to stdout, but exit 0 would claim they are all.
    const MAX_PAGES: usize = 100;
    let server = MockServer::start().await;
    for page in 0..MAX_PAGES + 1 {
        Mock::given(method("POST"))
            .and(path("/api/documents.search"))
            .and(body_partial_json(json!({ "offset": page })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [hit(&format!("doc-{page}"), "Endless", COLLECTION)],
                "pagination": { "offset": page, "limit": 1 },
            })))
            .mount(&server)
            .await;
    }

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "search", "deploy", "--json", "--all"])
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(
        output.status.code(),
        Some(9),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.as_array().map(Vec::len), Some(MAX_PAGES));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_limited_by_the_user_still_exits_0() {
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| hit(&format!("doc-{index}"), "Hit", COLLECTION))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "search", "deploy", "--json", "--limit", "3"])
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(0), "--limit is not a failure");
}
