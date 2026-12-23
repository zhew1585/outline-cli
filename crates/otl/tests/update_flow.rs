//! `otl update` against a fake release host.
//!
//! The installed program is a shell script in a temp directory, so a test
//! can ask it for its version afterwards. Nothing here can reach the real
//! `otl` or the real release host: both are arguments of `update_from`.

// Only where a release is published; elsewhere the command refuses to run.
#![cfg(any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64")))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::Mutex;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use otl::commands::update::{published_triple, update_from, Report};
use otl::exit::{CliError, ExitCode};

mod common;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "99.0.0";
const MANIFEST_PATH: &str = "/latest/download/dist-manifest.json";
const UNCHANGED: &str = "The installed otl was not changed.";

/// Held by every test for its whole length: a program that was just written
/// cannot run while another test's forked child still holds it open
/// (`ETXTBSY`).
static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());

/// A script that answers `--version` the way `otl` does.
fn program(version: &str) -> Vec<u8> {
    format!("#!/bin/sh\necho 'otl {version}'\n").into_bytes()
}

/// An installed `otl`, alone in its directory.
struct Installed {
    dir: TempDir,
}

impl Installed {
    fn new() -> Self {
        let installed = Self {
            dir: TempDir::new().unwrap(),
        };
        std::fs::write(installed.path(), program(CURRENT)).unwrap();
        installed.chmod(&installed.path(), 0o750);
        installed
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("otl")
    }

    fn chmod(&self, path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn version(&self) -> String {
        let output = Command::new(self.path()).arg("--version").output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// The program is byte for byte the old one, still runs, and has no
    /// leftovers beside it.
    fn assert_untouched(&self) {
        assert_eq!(std::fs::read(self.path()).unwrap(), program(CURRENT));
        assert_eq!(self.version(), format!("otl {CURRENT}"));
        self.assert_alone();
    }

    fn assert_alone(&self) {
        let names: Vec<_> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["otl"], "leftovers in the install directory");
    }
}

fn triple() -> &'static str {
    published_triple().expect("the test host has a published build")
}

fn archive_name() -> String {
    format!("outline-cli-{}.tar.xz", triple())
}

/// A release archive holding `files`, relative to the archive root.
///
/// Compressed with xz like a real one, or left as a plain tar where `xz` is
/// not installed; `tar -x` tells the two apart by itself.
fn archive(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    for (name, body) in files {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
    }
    for flags in ["-cJf", "-cf"] {
        let made = Command::new("tar")
            .current_dir(dir.path())
            .args([flags, "release.archive"])
            .args(files.iter().map(|(name, _)| name))
            .output()
            .unwrap();
        if made.status.success() {
            return std::fs::read(dir.path().join("release.archive")).unwrap();
        }
    }
    panic!("tar could not build a test archive");
}

/// The archive of a release whose program reports `version`.
fn release_archive(version: &str) -> Vec<u8> {
    archive(&[(member(), program(version))])
}

fn member() -> String {
    format!("outline-cli-{}/otl", triple())
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn manifest(version: &str, checksum: &str) -> Value {
    json!({
        "releases": [
            { "app_name": "something-else", "app_version": "7.7.7" },
            { "app_name": "outline-cli", "app_version": version },
        ],
        "artifacts": { archive_name(): { "checksums": { "sha256": checksum } } },
    })
}

/// A release host offering `version` with `archive`, which must be
/// downloaded exactly `downloads` times.
async fn host(version: &str, checksum: &str, archive: Vec<u8>, downloads: u64) -> MockServer {
    let server = MockServer::start().await;
    serve_manifest(
        &server,
        ResponseTemplate::new(200).set_body_json(manifest(version, checksum)),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("/download/v{version}/{}", archive_name())))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
        .expect(downloads)
        .mount(&server)
        .await;
    server
}

async fn serve_manifest(server: &MockServer, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(MANIFEST_PATH))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn update(server: &MockServer, target: PathBuf, check: bool) -> Result<Report, CliError> {
    update_at(server.uri(), target, check).await
}

async fn update_at(base: String, target: PathBuf, check: bool) -> Result<Report, CliError> {
    common::blocking(move || update_from(&base, &target, check)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_reports_the_newer_release_and_installs_nothing() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let installed = Installed::new();
    let archive = release_archive(NEWER);
    let server = host(NEWER, &sha256(&archive), archive, 0).await;

    let report = update(&server, installed.path(), true).await.unwrap();

    let path = installed.path().canonicalize().unwrap();
    assert_eq!(
        report.json(),
        json!({
            "installed": CURRENT,
            "latest": NEWER,
            "update_available": true,
            "updated": false,
            "path": path.to_str().unwrap(),
        })
    );
    assert_eq!(
        report.line(),
        format!("otl {NEWER} is available (installed: {CURRENT}); run `otl update`")
    );
    installed.assert_untouched();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_replaces_the_program_and_keeps_its_mode() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let installed = Installed::new();
    let archive = release_archive(NEWER);
    let server = host(NEWER, &sha256(&archive), archive, 1).await;

    let report = update(&server, installed.path(), false).await.unwrap();

    assert_eq!(installed.version(), "otl 99.0.0");
    let mode = std::fs::metadata(installed.path()).unwrap().permissions();
    assert_eq!(mode.mode() & 0o7777, 0o750);
    installed.assert_alone();
    assert_eq!(report.json()["updated"], true);
    let path = installed.path().canonicalize().unwrap();
    assert_eq!(
        report.line(),
        format!("updated {}: {CURRENT} -> 99.0.0", path.display())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_through_a_symlink_keeps_the_link() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let installed = Installed::new();
    let links = TempDir::new().unwrap();
    let link = links.path().join("otl");
    std::os::unix::fs::symlink(installed.path(), &link).unwrap();
    let archive = release_archive(NEWER);
    let server = host(NEWER, &sha256(&archive), archive, 1).await;

    update(&server, link.clone(), false).await.unwrap();

    assert_eq!(std::fs::read_link(&link).unwrap(), installed.path());
    assert_eq!(installed.version(), "otl 99.0.0");
    installed.assert_alone();
}

/// No newer release: nothing is downloaded, and the directory need not be
/// writable to find that out.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_or_an_older_release_is_not_installed() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let cases = [
        (CURRENT, format!("otl {CURRENT} is the latest release")),
        (
            "0.0.1",
            format!("otl {CURRENT} is newer than the latest release (0.0.1)"),
        ),
    ];
    for (latest, line) in cases {
        let installed = Installed::new();
        let archive = release_archive(latest);
        let server = host(latest, &sha256(&archive), archive, 0).await;
        installed.chmod(installed.dir.path(), 0o555);

        let report = update(&server, installed.path(), false).await.unwrap();

        assert_eq!(report.line(), line);
        assert_eq!(report.json()["update_available"], false, "{latest}");
        assert_eq!(report.json()["updated"], false, "{latest}");
        installed.assert_untouched();
        installed.chmod(installed.dir.path(), 0o755);
    }
}

/// Each archive passes the download but is not the promised program.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_fails_a_check_leaves_the_program_alone() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let good = release_archive(NEWER);
    let garbage = archive(&[(member(), b"\x00\x01 not a program".to_vec())]);
    let elsewhere = archive(&[("other/otl".to_string(), program(NEWER))]);
    let cases = [
        ("checksum", "0".repeat(64), good),
        ("report version", String::new(), release_archive("98.0.0")),
        ("downloaded otl", String::new(), garbage),
        ("tar", String::new(), elsewhere),
        ("tar", String::new(), b"not an archive".to_vec()),
    ];
    for (names, checksum, archive) in cases {
        let installed = Installed::new();
        let checksum = if checksum.is_empty() {
            sha256(&archive)
        } else {
            checksum
        };
        let server = host(NEWER, &checksum, archive, 1).await;

        let error = update(&server, installed.path(), false).await.unwrap_err();

        assert_eq!(error.code, ExitCode::Failure, "{names}");
        let message = error.to_string();
        assert!(message.contains(names), "{names}: {message}");
        assert!(message.ends_with(UNCHANGED), "{message}");
        installed.assert_untouched();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_directory_fails_before_the_download() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let installed = Installed::new();
    let archive = release_archive(NEWER);
    let server = host(NEWER, &sha256(&archive), archive, 0).await;
    installed.chmod(installed.dir.path(), 0o555);
    if std::fs::write(installed.dir.path().join("probe"), "").is_ok() {
        // Root ignores the mode, so there is nothing to observe.
        return;
    }

    let error = update(&server, installed.path(), false).await.unwrap_err();

    assert_eq!(error.code, ExitCode::Failure);
    let message = error.to_string();
    let dir = installed.dir.path().canonicalize().unwrap();
    assert!(message.contains(dir.to_str().unwrap()), "{message}");
    assert!(message.ends_with(UNCHANGED), "{message}");
    installed.assert_untouched();
    installed.chmod(installed.dir.path(), 0o755);
}

/// The host's answer decides the exit code, and the advice is about updating
/// rather than about specs or credentials.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_release_host_keeps_the_exit_code_contract() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let limited = ResponseTemplate::new(429).insert_header("Retry-After", "0");
    let cases = [
        (ResponseTemplate::new(404), ExitCode::NotFound),
        (ResponseTemplate::new(500), ExitCode::Server),
        (limited, ExitCode::RateLimited),
        (
            ResponseTemplate::new(200).set_body_string("<html>"),
            ExitCode::Failure,
        ),
    ];
    for (answer, code) in cases {
        let installed = Installed::new();
        let server = MockServer::start().await;
        serve_manifest(&server, answer).await;

        let error = update(&server, installed.path(), false).await.unwrap_err();

        assert_advice_is_about_updating(&error, code);
        installed.assert_untouched();
    }

    let installed = Installed::new();
    let closed = "http://127.0.0.1:1".to_string();
    let error = update_at(closed, installed.path(), false)
        .await
        .unwrap_err();
    assert_advice_is_about_updating(&error, ExitCode::Network);
    installed.assert_untouched();
}

fn assert_advice_is_about_updating(error: &CliError, code: ExitCode) {
    let message = error.to_string();
    assert_eq!(error.code, code, "{message}");
    for foreign in ["spec", "OUTLINE_"] {
        assert!(!message.contains(foreign), "{foreign}: {message}");
    }
}

/// `localhost` is a name, not a loopback address, so plain HTTP to it counts
/// as insecure.
#[tokio::test(flavor = "multi_thread")]
async fn an_insecure_release_host_is_refused() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let installed = Installed::new();
    let archive = release_archive(NEWER);
    let server = host(NEWER, &sha256(&archive), archive, 0).await;
    let base = format!("http://localhost:{}", server.address().port());

    let error = update_at(base, installed.path(), false).await.unwrap_err();

    assert_eq!(error.code, ExitCode::Failure);
    assert!(error.to_string().contains("HTTPS"), "{error}");
    installed.assert_untouched();
}

#[test]
fn help_describes_the_json_and_offers_no_other_release_host() {
    let help = common::otl().args(["update", "--help"]).output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("JSON shape"), "{help}");
    assert!(help.contains("--check"), "{help}");
    assert!(!help.contains("release-url"), "{help}");
}
