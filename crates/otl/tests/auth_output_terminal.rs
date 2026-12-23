//! `otl auth info` scrubs the third-party text it prints: profile names from
//! a config file, paths from the environment, and server fields.
//!
//! Only the JSON state is reachable here, since `assert_cmd` pipes stdout.
//! The human state is covered by `commands::auth::output`'s unit tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// A profile name carrying a right-to-left override and the two `Cf` marks
/// the spec compiler's own table does not cover.
const HOSTILE_PROFILE: &str = "ev\u{202e}il\u{200f}\u{061c}";

/// Write a config file whose default profile has a hostile name.
fn hostile_config() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "default_profile = \"{HOSTILE_PROFILE}\"\n\n\
             [profiles.\"{HOSTILE_PROFILE}\"]\n\
             url = \"https://docs.example.com\"\n"
        ),
    )
    .unwrap();
    dir
}

/// `otl` with the config file above and every other input shut off.
fn otl(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("otl").unwrap();
    cmd.env("OUTLINE_CONFIG", dir.join("config.toml"))
        .env("OUTLINE_CONFIG_DIR", dir)
        .env("OUTLINE_NO_KEY_WARNING", "1")
        .env("OTL_CACHE_DIR", dir.join("no-cache"))
        .env_remove("OUTLINE_URL")
        .env_remove("OUTLINE_API_KEY")
        .env_remove("OUTLINE_PROFILE");
    cmd
}

/// The hazard classes that must not reach stdout. `U+FFFD` is absent:
/// `crate::config` substitutes it for a character it removed from a name.
const HAZARDS: [char; 5] = ['\u{202e}', '\u{200f}', '\u{061c}', '\u{206a}', '\u{200b}'];

#[test]
fn auth_info_json_carries_no_hazard_from_the_config_file() {
    let dir = hostile_config();
    let output = otl(dir.path())
        .args(["auth", "info", "--offline", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.is_empty(), "no output to check");

    for hazard in HAZARDS {
        assert!(
            !stdout.contains(hazard),
            "{hazard:?} reached stdout: {stdout}"
        );
    }
    // The scrub keeps the object intact.
    let report: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    let profile = report["profile"].as_str().expect("a profile field");
    assert!(
        profile.starts_with("ev") && profile.contains("il"),
        "the name was not merely scrubbed: {profile:?}"
    );

    // These keys are published, so semver-protected.
    for key in [
        "profile",
        "instance",
        "method",
        "available",
        "credential_file",
        "credential_file_usable",
        "resolution_error",
    ] {
        assert!(report.get(key).is_some(), "{key} missing: {stdout}");
    }
}

/// Control: the hazards really are in the config file the CLI read.
#[test]
fn the_hostile_name_really_is_in_the_config_file_and_in_the_output_path() {
    let dir = hostile_config();
    let raw = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(raw.contains('\u{202e}'), "the fixture lost the override");
    assert!(raw.contains('\u{200f}'), "the fixture lost the mark");

    // And that file is the one in effect.
    let output = otl(dir.path())
        .args(["auth", "info", "--offline", "--json"])
        .output()
        .unwrap();
    let report: Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).expect("stdout is JSON");
    assert_eq!(report["instance"], "https://docs.example.com", "{report}");
}
