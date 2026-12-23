//! Shared fixtures for `completions.rs` (what the generated script contains)
//! and `completions_shell.rs` (what a real shell does with it).

#![allow(dead_code)]

use assert_cmd::Command;

/// Every shell the CLI must be able to generate a script for.
pub const SHELLS: [&str; 5] = ["bash", "zsh", "fish", "powershell", "elvish"];

/// `otl` with the environment scrubbed: completion generation is purely
/// local, so it must not need (or read) any configuration.
pub fn otl() -> Command {
    let mut cmd = Command::cargo_bin("otl").unwrap();
    cmd.env_remove("OUTLINE_URL")
        .env_remove("OUTLINE_API_KEY")
        .env_remove("OUTLINE_PROFILE")
        .env("OUTLINE_CONFIG", "");
    cmd
}

/// The script for one shell, with the dual-state contract checked in passing:
/// the script is data on stdout and stderr stays empty.
pub fn script_for(shell: &str) -> String {
    let output = otl().args(["completions", shell]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{shell}: {stderr}");
    assert!(stderr.is_empty(), "{shell} wrote to stderr: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

/// A shell that is present and works, or `None`: `--version` must exit 0 and
/// name the shell. Spawning is not enough, since GitHub's Windows runners
/// ship a WSL `bash.exe` that spawns and then fails.
pub fn working_shell(name: &str) -> Option<std::path::PathBuf> {
    let probe = std::process::Command::new(name).arg("--version").output();
    let out = probe.ok()?;
    if !out.status.success() {
        return None;
    }
    if !String::from_utf8_lossy(&out.stdout)
        .to_ascii_lowercase()
        .contains(name)
    {
        return None;
    }
    Some(std::path::PathBuf::from(name))
}
