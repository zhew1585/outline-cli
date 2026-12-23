//! `--json` output preserves the server's key order.
//!
//! The spec compiler is shared by the build script and `otl spec sync`, and
//! it needs `serde_json`'s `preserve_order` to rank response columns by
//! declaration order. The feature therefore unifies into the runtime, so
//! response JSON comes out in the order the server sent it.
//!
//! That is allowed on the curated commands' `--json` contract too: a JSON
//! object is unordered (RFC 8259), so the contracted shape never covered key
//! order, and the README promises `--json` "round-trips what the server
//! sent", which the server's order honours better than sorting did.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use assert_cmd::Command;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;
use common::{no_cache_dir, CACHE_DIR_ENV};

/// The unstable surface: `otl api`.
#[tokio::test(flavor = "multi_thread")]
async fn api_json_output_keeps_the_servers_key_order() {
    let server = MockServer::start().await;
    // Not alphabetical: "zebra" before "alpha".
    Mock::given(method("POST"))
        .and(path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "zebra": 1, "middle": 2, "alpha": 3 }
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let stdout = tokio::task::spawn_blocking(move || {
        let output = Command::cargo_bin("otl")
            .unwrap()
            .env("OUTLINE_URL", &uri)
            .env("OUTLINE_API_KEY", "test-key")
            .env(CACHE_DIR_ENV, no_cache_dir())
            .env_remove("OUTLINE_PROFILE")
            .env("OUTLINE_CONFIG", "")
            .args(["api", "documents.info", "id=doc-1", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8_lossy(&output.stdout).into_owned()
    })
    .await
    .unwrap();

    let zebra = stdout.find("zebra").expect("zebra in output");
    let middle = stdout.find("middle").expect("middle in output");
    let alpha = stdout.find("alpha").expect("alpha in output");
    assert!(
        zebra < middle && middle < alpha,
        "keys were reordered (sorted?) instead of kept as the server sent \
         them; see this file's header for why that matters:\n{stdout}"
    );
}

/// The contracted surface: a curated command.
#[tokio::test(flavor = "multi_thread")]
async fn curated_json_output_keeps_the_servers_key_order() {
    let server = MockServer::start().await;
    // Not alphabetical, and nested one level down so this also covers an
    // object inside the payload.
    Mock::given(method("POST"))
        .and(path("/api/documents.search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "context": "ctx",
                "document": { "zebra": "z", "middle": "m", "alpha": "a" }
            }],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;

    let uri = server.uri();
    let stdout = tokio::task::spawn_blocking(move || {
        let output = Command::cargo_bin("otl")
            .unwrap()
            .env("OUTLINE_URL", &uri)
            .env("OUTLINE_API_KEY", "test-key")
            .env(CACHE_DIR_ENV, no_cache_dir())
            .env_remove("OUTLINE_PROFILE")
            .env("OUTLINE_CONFIG", "")
            .args(["docs", "search", "deploy", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    })
    .await
    .unwrap();

    let zebra = stdout.find("zebra").expect("zebra in output");
    let middle = stdout.find("middle").expect("middle in output");
    let alpha = stdout.find("alpha").expect("alpha in output");
    assert!(
        zebra < middle && middle < alpha,
        "a curated command reordered the server's keys; the contract this \
         does and does not cover is argued in this file's header:\n{stdout}"
    );
}
