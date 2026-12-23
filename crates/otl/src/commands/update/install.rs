//! Put a downloaded release in place of the installed program.
//!
//! Everything happens in a hidden directory beside the target, which is
//! removed again whatever the outcome. The target itself is touched only by
//! the final rename, and only after every check passed.

use std::fs::{File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::anyhow;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::release::{self, Release, Version};
use crate::config::sanitize_path;
use crate::exit::CliError;
use crate::stdio;

/// Permission bits carried over from the old program. The set-id bits are
/// left out: a downloaded file never gets them.
const MODE_BITS: u32 = 0o777;

/// Replace the program at `target` with `release`, downloaded from `base`.
///
/// The directory is tested before the download, so a target that cannot be
/// replaced costs no traffic.
pub(super) fn install(base: &str, release: &Release, target: &Path) -> Result<(), CliError> {
    let mode = target
        .metadata()
        .map_err(|error| failed("read", target, &error))?
        .permissions()
        .mode()
        & MODE_BITS;
    let stage = stage_beside(target)?;

    stdio::write_diagnostic_line(&format!(
        "downloading otl {} for {}...",
        release.version, release.triple
    ));
    let archive = release::archive(base, release)?;
    verify_checksum(&archive, release)?;

    let program = extract(&archive, release, stage.path())?;
    let staged = stage.path().join("otl");
    write_program(&staged, &program, mode).map_err(|error| failed("write", &staged, &error))?;
    verify_version(&staged, release.version)?;

    std::fs::rename(&staged, target).map_err(|error| failed("replace", target, &error))
}

/// A hidden directory next to `target`, on the same file system so the
/// final rename is a single step.
fn stage_beside(target: &Path) -> Result<TempDir, CliError> {
    let dir = target.parent().unwrap_or(Path::new("/"));
    tempfile::Builder::new()
        .prefix(".otl-update-")
        .tempdir_in(dir)
        .map_err(|error| {
            CliError::failure(anyhow!(
                "cannot write to {}: {}.\nRun `otl update` as the owner of that directory, \
                 or run the installer again.",
                sanitize_path(dir),
                error.kind()
            ))
        })
}

fn verify_checksum(archive: &[u8], release: &Release) -> Result<(), CliError> {
    if format!("{:x}", Sha256::digest(archive)) == release.sha256 {
        return Ok(());
    }
    Err(CliError::failure(anyhow!(
        "the downloaded archive does not match its published SHA-256 checksum"
    )))
}

/// Unpack the program with the system `tar`, to memory: no path stored in
/// the archive is ever created on disk.
fn extract(archive: &[u8], release: &Release, stage: &Path) -> Result<Vec<u8>, CliError> {
    let file = stage.join("archive");
    std::fs::write(&file, archive).map_err(|error| failed("write", &file, &error))?;
    let unpacked = Command::new("tar")
        .arg("-xOf")
        .arg(&file)
        .arg(release.member())
        .stdin(Stdio::null())
        .output()
        .map_err(|error| CliError::failure(anyhow!("could not run `tar`: {}", error.kind())))?;
    if unpacked.status.success() {
        return Ok(unpacked.stdout);
    }
    Err(CliError::failure(anyhow!(
        "`tar` could not unpack the downloaded archive; it needs xz support"
    )))
}

/// Write the new program and close it, so it can be started.
fn write_program(path: &Path, program: &[u8], mode: u32) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(program)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()
}

/// Start the new program once: it must run here and be the expected version.
fn verify_version(program: &Path, expected: Version) -> Result<(), CliError> {
    let answer = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            CliError::failure(anyhow!(
                "the downloaded otl does not start here: {}",
                error.kind()
            ))
        })?;
    if reports_version(&answer, expected) {
        return Ok(());
    }
    Err(CliError::failure(anyhow!(
        "the downloaded otl does not report version {expected}"
    )))
}

fn reports_version(answer: &Output, expected: Version) -> bool {
    answer.status.success() && answer.stdout == format!("otl {expected}\n").into_bytes()
}

fn failed(action: &str, path: &Path, error: &io::Error) -> CliError {
    CliError::failure(anyhow!(
        "could not {action} {}: {}",
        sanitize_path(path),
        error.kind()
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn answer(script: &str) -> Output {
        Command::new("sh").args(["-c", script]).output().unwrap()
    }

    #[test]
    fn only_a_clean_exact_answer_confirms_the_version() {
        let expected = release::Version::running().unwrap();
        assert!(reports_version(
            &answer(&format!("echo otl {expected}")),
            expected
        ));
        let wrong = [
            "echo otl 98.0.0".to_string(),
            format!("echo otl {expected}-dev"),
            "true".to_string(),
            format!("echo otl {expected}; exit 3"),
        ];
        for script in wrong {
            assert!(!reports_version(&answer(&script), expected), "{script}");
        }
    }
}
