//! `otl docs export` - what reaches the terminal. Titles, ids, file names
//! and paths all end up in diagnostics.
//!
//! Two layers are tested separately: `text::quote` at call sites that must
//! keep a value on one line, and the scrub in `stdio::write_diagnostic_line`.
//! The unquoted-path test fails if the scrub is removed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::export::COLLECTION;
use common::{blocking, otl_at};
use serde_json::{json, Value};
use wiremock::matchers::{method, path as request_path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_title_on_an_unusable_row_cannot_rewrite_the_terminal() {
    // OSC 52 sets the clipboard; a newline could forge a failure entry.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "title": "evil\u{1b}]52;c;cGF5bG9hZA==\u{7}\nfake-id: forged failure" },
            ],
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
    assert!(!stderr.contains('\u{1b}'), "ESC reached stderr: {stderr:?}");
    assert!(!stderr.contains('\u{7}'), "BEL reached stderr: {stderr:?}");
    // The title is still shown, folded onto its row's one line.
    let forged_lines = stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("fake-id:"))
        .count();
    assert_eq!(forged_lines, 0, "a title forged a failure line: {stderr:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_document_id_cannot_rewrite_the_terminal() {
    // The terminal summary quotes the id; the JSON keeps it raw for a retry.
    const HOSTILE: &str = "evil\u{1b}]52;c;cGF5bG9hZA==\u{7}\n  forged: failure";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": HOSTILE,
                "title": "Hostile",
                "updatedAt": "2026-08-01T00:00:00.000Z",
            }],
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains('\u{1b}'), "ESC reached stderr: {stderr:?}");
    assert!(!stderr.contains('\u{7}'), "BEL reached stderr: {stderr:?}");
    let forged = stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("forged:"))
        .count();
    assert_eq!(forged, 0, "an id forged a failure line: {stderr:?}");

    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["failed"][0]["id"], json!(HOSTILE));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_leftover_filename_cannot_rewrite_the_terminal() {
    // A filename may contain any byte but NUL and `/`.
    use std::os::unix::ffi::OsStrExt;

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("export");
    std::fs::create_dir_all(&out).unwrap();
    let hostile = std::ffi::OsStr::from_bytes(b".otl-export-\x1b]52;c;cGF5bG9hZA==\x07\nforged.md")
        .to_owned();
    std::fs::write(out.join(&hostile), "leftover").unwrap();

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

    // Not one of ours (the hex part is not hex), so ordinary content.
    assert_eq!(output.status.code(), Some(2));
    assert!(
        !output.stderr.contains(&0x1b),
        "ESC reached stderr: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.stderr.contains(&0x07),
        "BEL reached stderr: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn our_own_leftover_in_a_hostile_directory_is_reported_scrubbed() {
    // A name of our exact shape cannot carry control bytes, but the
    // leftover message also prints the directory, unquoted.
    use std::os::unix::ffi::OsStrExt;

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(std::ffi::OsStr::from_bytes(
        b"out\x1b]52;c;cGF5bG9hZA==\x07dir",
    ));
    std::fs::create_dir_all(&out).unwrap();
    // Exactly our shape, so `is_our_leftover` accepts it.
    std::fs::write(out.join(".otl-export-0123456789abcdef.md"), "leftover").unwrap();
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

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("leftover temporary file"), "{stderr}");
    assert!(
        !stderr.contains("--overwrite to export over them"),
        "--overwrite does not replace leftovers, so it must not be offered \
         as if it did: {stderr}"
    );
    assert!(
        !output.stderr.contains(&0x1b),
        "ESC reached stderr: {stderr:?}"
    );
    assert!(
        !output.stderr.contains(&0x07),
        "BEL reached stderr: {stderr:?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_path_in_a_diagnostic_cannot_carry_control_characters() {
    // The non-empty-directory message does not quote the path, so only the
    // scrub in `write_diagnostic_line` stands in the way.
    use std::os::unix::ffi::OsStrExt;

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let hostile = dir.path().join(std::ffi::OsStr::from_bytes(
        b"out\x1b]52;c;cGF5bG9hZA==\x07dir",
    ));
    std::fs::create_dir(&hostile).unwrap();
    std::fs::write(hostile.join("mine.md"), "mine").unwrap();

    let uri = server.uri();
    let target = hostile.clone();
    let output = blocking(move || {
        otl_at(&uri)
            .args(["docs", "export", "--collection", COLLECTION, "--out"])
            .arg(&target)
            .output()
            .unwrap()
    })
    .await;

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("is not empty"), "{stderr:?}");
    assert!(
        !output.stderr.contains(&0x1b),
        "ESC reached stderr through an unquoted path: {stderr:?}"
    );
    assert!(
        !output.stderr.contains(&0x07),
        "BEL reached stderr through an unquoted path: {stderr:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn no_diagnostic_ever_carries_a_terminal_control_sequence() {
    // Backstop over the whole command, for messages added later.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "title": "no id \u{1b}]52;c;x\u{7}\nforged" },
                { "id": "id\u{1b}[31m\nforged", "title": "hostile\u{1b}]8;;http://evil\u{7}" },
            ],
            "pagination": { "offset": 0, "limit": 100 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(request_path("/api/documents.info"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "ok": false,
            "error": "internal\u{1b}[2Jerror",
            "message": "boom\u{1b}]52;c;y\u{7}",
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

    let stderr = String::from_utf8_lossy(&output.stderr);
    let executable: Vec<char> = stderr
        .chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect();
    assert!(
        executable.is_empty(),
        "stderr carries {} control character(s) a terminal would act on: {stderr:?}",
        executable.len()
    );
}
