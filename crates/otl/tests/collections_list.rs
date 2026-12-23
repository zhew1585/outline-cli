//! `otl collections list`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{blocking, otl_at};
use predicates::prelude::*;
use serde_json::{json, Value};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// One collection row.
fn collection(id: &str, name: &str) -> Value {
    json!({ "id": id, "name": name, "createdAt": "2026-01-01T00:00:00.000Z" })
}

#[tokio::test(flavor = "multi_thread")]
async fn json_output_is_the_servers_own_rows() {
    // No synthetic document-count field: the API has none.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [collection("c1", "Engineering")],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json"])
            .output()
            .unwrap()
    })
    .await;

    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed[0]["id"], json!("c1"));
    assert_eq!(parsed[0]["name"], json!("Engineering"));
    assert!(parsed[0].get("documents").is_none());
    // JSON mode must not pay for the per-collection count lookup either.
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 1, "unexpected extra requests");
}

#[tokio::test(flavor = "multi_thread")]
async fn all_fetches_every_page_of_collections() {
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| collection(&format!("c{index}"), "Page one"))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .and(body_partial_json(json!({ "offset": 0 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .and(body_partial_json(json!({ "offset": 100 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [collection("c100", "Page two")],
            "pagination": { "offset": 100, "limit": 100 },
        })))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--all"])
            .output()
            .unwrap()
    })
    .await;

    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.as_array().map(Vec::len), Some(101));
    assert_eq!(parsed[100]["id"], json!("c100"));
}

#[tokio::test(flavor = "multi_thread")]
async fn limit_names_the_next_page_on_stderr_when_it_cuts_the_list() {
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| collection(&format!("c{index}"), "Name"))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--limit", "2"])
            .output()
            .unwrap()
    })
    .await;

    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.as_array().map(Vec::len), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "notice: stopped after 2 rows and more exist; pass --offset 2 for \
         the next page, or --all for every row\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forbidden_list_exits_4() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "ok": false,
            "error": "authorization_required",
            "message": "Authorization error",
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let assert = blocking(move || otl_at(&uri).args(["collections", "list"]).assert()).await;
    assert.failure().code(4).stdout(predicate::str::is_empty());
}

#[test]
fn listing_without_configuration_exits_2() {
    common::otl()
        .args(["collections", "list"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("OUTLINE_URL"));
}

/// Pages the CLI is willing to fetch before its own safety cap stops it
/// (`paging::MAX_PAGES`).
const MAX_PAGES: usize = 100;

#[tokio::test(flavor = "multi_thread")]
async fn a_listing_stopped_by_the_page_cap_does_not_exit_0() {
    // The rows still go to stdout, but exit 0 would claim every collection
    // was seen.
    let server = MockServer::start().await;
    for page in 0..MAX_PAGES + 1 {
        Mock::given(method("POST"))
            .and(path("/api/collections.list"))
            .and(body_partial_json(json!({ "offset": page })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [collection(&format!("c{page}"), "Endless")],
                "pagination": { "offset": page, "limit": 1 },
            })))
            .mount(&server)
            .await;
    }

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--all"])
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("incomplete"), "{stderr}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_requested_limit_is_not_treated_as_a_failure() {
    // `--limit` truncation was asked for, so it is exit 0 with a notice.
    let server = MockServer::start().await;
    let full: Vec<Value> = (0..100)
        .map(|index| collection(&format!("c{index}"), "Name"))
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": full,
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--limit", "2"])
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--offset 2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unrecognized_document_structure_does_not_become_a_count_of_zero() {
    // A `collections.documents` answer that is not a list of navigation
    // nodes says nothing about how many documents there are.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [collection("c1", "Engineering")],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/collections.documents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": null })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let output =
        blocking(move || otl_at(&uri).args(["collections", "list"]).output().unwrap()).await;

    assert!(output.status.success());
    // Only table mode computes counts, and it needs a terminal. Over a pipe
    // the guard is that the command neither failed nor invented a count.
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed[0]["id"], json!("c1"));
    assert!(parsed[0].get("documents").is_none());
}

/// A server with one collection that counts every request it gets.
async fn one_collection() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [collection("c1", "Engineering")],
            "pagination": { "offset": 0, "limit": 26 },
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test(flavor = "multi_thread")]
async fn counts_add_no_request_in_json_mode() {
    let server = one_collection().await;
    let uri = server.uri();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--counts"])
            .assert()
    })
    .await;
    assert.success();
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 1, "unexpected extra requests");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_old_no_counts_flag_is_still_accepted() {
    let server = one_collection().await;
    let uri = server.uri();
    let assert = blocking(move || {
        otl_at(&uri)
            .args(["collections", "list", "--json", "--no-counts"])
            .assert()
    })
    .await;
    assert.success().stdout(predicate::str::contains("\"c1\""));
}

#[test]
fn counts_and_no_counts_together_are_a_usage_error() {
    common::otl()
        .args(["collections", "list", "--counts", "--no-counts"])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn the_help_offers_counts_and_hides_no_counts() {
    common::otl()
        .args(["collections", "list", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--counts"))
        .stdout(predicate::str::contains("--no-counts").not());
}
