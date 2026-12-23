//! The published releases: where they are, which one is latest, and the
//! downloads. The only part of `otl update` that uses the network.

use std::fmt;
use std::time::Duration;

use anyhow::anyhow;
use engine::fetch::{DocumentFetch, FetchedBytes};
use serde_json::Value;
use url::Url;

use crate::auth::transport;
use crate::errors::map_release_error;
use crate::exit::CliError;

/// Where this project publishes its releases.
pub(super) const RELEASES_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");

/// The name releases and their archives carry.
const APP_NAME: &str = "outline-cli";

/// Time allowed for the release description, a few kilobytes.
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Time allowed for the archive, one or two megabytes.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(120);

/// Length of a SHA-256 checksum in hex.
const SHA256_HEX_LEN: usize = 64;

/// The published build that can replace this program, or `None` when there is
/// none for this platform. Any x86_64 Linux takes the static musl build.
pub const fn published_triple() -> Option<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else {
        None
    }
}

/// A release version: major, minor and patch, compared as numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version(u64, u64, u64);

impl Version {
    /// Parse exactly `N.N.N`. Anything more, such as a pre-release suffix,
    /// is not a version this command installs.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| {
            let digits = part.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| part.parse::<u64>().ok()).flatten()
        });
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    /// The version of the running program.
    pub(super) fn running() -> Result<Self, CliError> {
        let version = env!("CARGO_PKG_VERSION");
        Self::parse(version).ok_or_else(|| {
            CliError::failure(anyhow!(
                "this otl is version {version}, not a published release, so it \
                 cannot be compared with one"
            ))
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The latest release, as far as this platform is concerned.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Release {
    pub(super) version: Version,
    /// Lowercase hex SHA-256 of this platform's archive.
    pub(super) sha256: String,
    pub(super) triple: &'static str,
}

impl Release {
    /// Path of the program inside the archive.
    pub(super) fn member(&self) -> String {
        format!("{APP_NAME}-{}/otl", self.triple)
    }
}

/// File name of the archive for one platform.
fn archive_name(triple: &str) -> String {
    format!("{APP_NAME}-{triple}.tar.xz")
}

/// Look up the latest release under `base`.
pub(super) fn latest(base: &str) -> Result<Release, CliError> {
    let triple = published_triple().ok_or_else(|| {
        CliError::failure(anyhow!(
            "no release of otl is published for this platform; build it from source instead"
        ))
    })?;
    let url = format!("{base}/latest/download/dist-manifest.json");
    let manifest = download(&url, MANIFEST_TIMEOUT)?;
    parse_manifest(&manifest, triple).map_err(|reason| {
        CliError::failure(anyhow!(
            "the description of the latest release is unusable: {reason}"
        ))
    })
}

/// Download the archive of `release`.
///
/// The address is built from the parsed version and the compiled-in
/// platform, never from text in the release description.
pub(super) fn archive(base: &str, release: &Release) -> Result<Vec<u8>, CliError> {
    let url = format!(
        "{base}/download/v{}/{}",
        release.version,
        archive_name(release.triple)
    );
    download(&url, ARCHIVE_TIMEOUT)
}

/// GET one release file, and require that a secure host answered.
fn download(url: &str, timeout: Duration) -> Result<Vec<u8>, CliError> {
    let FetchedBytes { bytes, origin } = DocumentFetch::new(timeout)
        .and_then(|fetch| fetch.get_bytes(url))
        .map_err(map_release_error)?;
    if Url::parse(&origin).is_ok_and(|origin| transport::is_secure(&origin)) {
        return Ok(bytes);
    }
    Err(CliError::failure(anyhow!(
        "the release host redirected to an address without HTTPS; refusing what it sent"
    )))
}

/// Read the version and this platform's checksum out of a release
/// description. The error says what is wrong with it, without quoting it.
fn parse_manifest(manifest: &[u8], triple: &'static str) -> Result<Release, &'static str> {
    let manifest: Value = serde_json::from_slice(manifest).map_err(|_| "it is not JSON")?;
    let version = manifest["releases"]
        .as_array()
        .and_then(|releases| releases.iter().find(|entry| entry["app_name"] == APP_NAME))
        .and_then(|release| release["app_version"].as_str())
        .and_then(Version::parse)
        .ok_or("it names no version of otl this command understands")?;
    let sha256 = manifest["artifacts"][archive_name(triple)]["checksums"]["sha256"]
        .as_str()
        .filter(|sum| sum.len() == SHA256_HEX_LEN && sum.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("it has no checksum for this platform's archive")?
        .to_ascii_lowercase();
    Ok(Release {
        version,
        sha256,
        triple,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    const MUSL: &str = "x86_64-unknown-linux-musl";
    const MUSL_SHA256: &str = "b6e64b6aeb658a24cd8e0b3523c8bce139a494aff7dbcc1039df52bcd95f8477";

    /// What the 0.2.1 release published, reduced to the fields read here.
    fn published() -> Value {
        json!({
            "releases": [{ "app_name": "outline-cli", "app_version": "0.2.1" }],
            "artifacts": {
                "outline-cli-aarch64-apple-darwin.tar.xz": { "checksums": {
                    "sha256": "5e716cadb7b9fb44ded942b1c39b4fee774be5b812b0bba8fa997faea569c188",
                } },
                "outline-cli-x86_64-apple-darwin.tar.xz": { "checksums": {
                    "sha256": "0622e0844ae996772e9b39c5abcbce97530425045c450e8a57993a44d9b4a943",
                } },
                "outline-cli-x86_64-unknown-linux-musl.tar.xz": { "checksums": {
                    "sha256": MUSL_SHA256,
                } },
            },
        })
    }

    #[test]
    fn a_version_is_exactly_three_numbers() {
        assert_eq!(Version::parse("0.2.1"), Some(Version(0, 2, 1)));
        let others = [
            "",
            "v0.2.1",
            "0.2",
            "0.2.1.0",
            "0.2.1-rc.1",
            "0.2.x",
            "0..1",
            "+0.2.1",
            " 0.2.1",
            "0.2.1/../..",
            "0.2.99999999999999999999",
        ];
        for text in others {
            assert_eq!(Version::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert!(Version(1, 0, 0) > Version(0, 99, 99));
    }

    #[test]
    fn every_published_platform_finds_its_own_checksum() {
        let manifest = published().to_string();
        let expected = [
            ("aarch64-apple-darwin", "5e716cad"),
            ("x86_64-apple-darwin", "0622e084"),
            (MUSL, "b6e64b6a"),
        ];
        for (triple, start) in expected {
            let release = parse_manifest(manifest.as_bytes(), triple).unwrap();
            assert_eq!(release.version, Version(0, 2, 1));
            assert!(release.sha256.starts_with(start), "{triple}");
            assert_eq!(release.member(), format!("outline-cli-{triple}/otl"));
        }
    }

    #[test]
    fn an_incomplete_manifest_is_refused() {
        let archive = &format!("/artifacts/outline-cli-{MUSL}.tar.xz");
        let sum = &format!("{archive}/checksums/sha256");
        let changes = [
            ("/releases", json!([])),
            ("/releases/0/app_name", json!("another")),
            ("/releases/0/app_version", json!("0.3.0-rc.1")),
            ("/artifacts", json!({})),
            (archive.as_str(), json!({})),
            (sum.as_str(), json!("abc123")),
            (sum.as_str(), json!("z".repeat(64))),
        ];
        for (place, value) in changes {
            let mut manifest = published();
            *manifest.pointer_mut(place).unwrap() = value;
            let parsed = parse_manifest(manifest.to_string().as_bytes(), MUSL);
            assert!(parsed.is_err(), "{place}");
        }
        assert!(parse_manifest(b"<html>", MUSL).is_err());
    }

    #[test]
    fn releases_come_from_this_projects_repository() {
        assert_eq!(
            RELEASES_URL,
            "https://github.com/zhew1585/outline-cli/releases"
        );
    }
}
