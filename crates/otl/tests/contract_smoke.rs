//! Contract smoke test against a real Outline workspace.
//!
//! Ignored by default so `cargo test` never touches the network. The CI
//! contract job runs it with `-- --ignored` and supplies
//! `OUTLINE_TEST_URL` / `OUTLINE_TEST_API_KEY`; without them it skips.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use assert_cmd::Command;

mod common;
use common::{no_cache_dir, CACHE_DIR_ENV};

/// Read contract-test credentials from the environment, or `None` to skip.
fn contract_credentials() -> Option<(String, String)> {
    let url = std::env::var("OUTLINE_TEST_URL").ok()?;
    let key = std::env::var("OUTLINE_TEST_API_KEY").ok()?;
    if url.trim().is_empty() || key.trim().is_empty() {
        return None;
    }
    Some((url, key))
}

#[test]
#[ignore = "contract test: needs OUTLINE_TEST_URL / OUTLINE_TEST_API_KEY"]
fn documents_search_succeeds_against_real_workspace() {
    let Some((url, key)) = contract_credentials() else {
        eprintln!("skipping: OUTLINE_TEST_URL / OUTLINE_TEST_API_KEY not set");
        return;
    };

    // An empty config directory too: a stored credential would outrank
    // OUTLINE_API_KEY.
    let config_dir = tempfile::tempdir().unwrap();
    let output = Command::cargo_bin("otl")
        .unwrap()
        .env("OUTLINE_URL", &url)
        .env("OUTLINE_API_KEY", &key)
        // Test the vendored spec, not a synced cache.
        .env(CACHE_DIR_ENV, no_cache_dir())
        .env_remove("OUTLINE_PROFILE")
        .env("OUTLINE_CONFIG", "")
        .env("OUTLINE_CONFIG_DIR", config_dir.path())
        .args(["api", "documents.search", "query=contract-smoke"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "otl api documents.search failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout should be JSON for jq consumption");
    // `otl api` prints the envelope's `data`: here an array of results.
    assert!(
        payload.is_array(),
        "documents.search data payload should be an array, got: {payload}"
    );
}
