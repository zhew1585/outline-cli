//! `otl update`: replace this program with the latest release.
//!
//! Runs only when asked; no other command looks for updates. The installed
//! file is written once, by a rename, after the download passed every check,
//! so any failure leaves it as it was.

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use clap::Args;
use serde_json::{json, Value};

use crate::commands::output;
use crate::config::sanitize_path;
use crate::exit::CliError;
use crate::render::OutputMode;
use crate::stdio;

mod install;
mod release;

pub use release::published_triple;
use release::Version;

/// Arguments for `otl update`.
#[derive(Debug, Args)]
#[command(after_long_help = "How it works:
  The latest release is read from GitHub. A newer one is downloaded, checked
  against the SHA-256 checksum published with it, started once to confirm its
  version, and only then moved over the running program. On any failure the
  installed program stays as it was. Never installs an older version.

  Needs `tar` with xz support, like the installer. otl never looks for
  updates on its own.

JSON shape:
  { installed, latest, update_available, updated, path }

  `installed` is the version that ran this command, `path` the file that is
  or would be replaced. With --check, `updated` is always false; the exit
  code is 0 whether or not there is a newer release.")]
pub struct UpdateArgs {
    /// Only report whether a newer release exists; install nothing.
    #[arg(long)]
    check: bool,
}

/// Run `otl update` on the running program.
pub fn run(args: &UpdateArgs, mode: OutputMode) -> Result<(), CliError> {
    let running = std::env::current_exe().map_err(|error| {
        CliError::failure(anyhow!("could not find the running otl: {}", error.kind()))
    })?;
    let report = update_from(release::RELEASES_URL, &running, args.check)?;
    match mode {
        OutputMode::Json => output::emit_authored(&report.json()),
        OutputMode::Table => stdio::write_data_line(&report.line()),
    }
}

/// Bring the program at `target` to the latest release published under
/// `base`, or only compare the two when `check` is set.
///
/// A symlink is followed, so the link keeps pointing at the updated file.
pub fn update_from(base: &str, target: &Path, check: bool) -> Result<Report, CliError> {
    let path = target.canonicalize().map_err(|error| {
        CliError::failure(anyhow!(
            "could not resolve {}: {}",
            sanitize_path(target),
            error.kind()
        ))
    })?;
    let installed = Version::running()?;
    let latest = release::latest(base)?;
    let mut report = Report {
        installed,
        latest: latest.version,
        updated: false,
        path,
    };
    if check || !report.update_available() {
        return Ok(report);
    }
    install::install(base, &latest, &report.path).map_err(unchanged)?;
    report.updated = true;
    Ok(report)
}

/// Say that a failed update did no harm.
fn unchanged(error: CliError) -> CliError {
    let message = format!("{error}\nThe installed otl was not changed.");
    CliError::new(error.code, error.source.context(message))
}

/// What an update did, or what a check found.
#[derive(Debug)]
pub struct Report {
    installed: Version,
    latest: Version,
    updated: bool,
    path: PathBuf,
}

impl Report {
    fn update_available(&self) -> bool {
        self.latest > self.installed
    }

    /// The result as one line for a terminal.
    pub fn line(&self) -> String {
        let Self {
            installed, latest, ..
        } = self;
        if self.updated {
            let path = sanitize_path(&self.path);
            format!("updated {path}: {installed} -> {latest}")
        } else if self.update_available() {
            format!("otl {latest} is available (installed: {installed}); run `otl update`")
        } else if latest == installed {
            format!("otl {installed} is the latest release")
        } else {
            format!("otl {installed} is newer than the latest release ({latest})")
        }
    }

    /// The result for a script; the keys are the same in every case.
    pub fn json(&self) -> Value {
        json!({
            "installed": self.installed.to_string(),
            "latest": self.latest.to_string(),
            "update_available": self.update_available(),
            "updated": self.updated,
            "path": self.path.display().to_string(),
        })
    }
}
