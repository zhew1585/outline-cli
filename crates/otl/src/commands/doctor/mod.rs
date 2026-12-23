//! `otl doctor` - one command that says whether this environment works.
//!
//! Eight checks, in dependency order: the config file, the instance URL, the
//! credential file, the credential that would be sent, whether the instance
//! answers, which operation table is in use, how that table differs from the
//! online API description, and - last, because it gates nothing - whether
//! the agent skill installed on this machine matches this binary.
//!
//! It exits 0 when nothing is blocking, and otherwise with the code the
//! first blocking finding would have produced in any other command, taken
//! from `auth::exit_code_of`. The whole report is printed either way, and a
//! warning never changes the exit code.
//!
//! It sends two requests, both skipped by `--offline`: `auth.info` to the
//! instance, and the online API description through
//! [`crate::commands::spec::upstream_table`].

mod checks;
mod credentials;
mod drift;
mod skill;
// Public so the golden-file test can render a synthetic report.
pub mod report;

use clap::Args;

use crate::auth::credentials::CredentialStore;
use crate::auth::{self};
use crate::config::Overrides;
use crate::exit::CliError;
use crate::render::OutputMode;

use report::{Check, Report};

/// Arguments for `otl doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Contact nothing; report local state only.
    #[arg(long)]
    offline: bool,

    /// Compare against this OpenAPI document instead of the upstream one.
    ///
    /// The same override `otl spec sync --url` takes, for the same reasons:
    /// a mirror, an internal copy, or a test server.
    ///
    /// Deliberately NOT declared as conflicting with `--offline`, even though
    /// `--offline` ignores it: accepting both together is what makes the
    /// offline guarantee testable. A test that passed `--offline` alone would
    /// have to point the fetch at the real upstream host to prove nothing is
    /// fetched, which is the very thing the guarantee forbids.
    #[arg(long, value_name = "URL")]
    spec_url: Option<String>,
}

/// Run `otl doctor`.
///
/// The report is emitted before the exit code is decided, so a `--json`
/// consumer gets the same object whether or not something was wrong.
pub fn run(args: &DoctorArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    let report = examine(args, overrides);
    report::emit(&report, mode)?;
    match report.blocking() {
        Some(check) => Err(CliError::new(
            report.exit_code(),
            anyhow::anyhow!("{}: {}", check.key, check.summary),
        )),
        None => Ok(()),
    }
}

/// Run every check, in the order a user should read them.
///
/// Nothing here can fail: a check that cannot be performed becomes a finding
/// rather than an early return.
fn examine(args: &DoctorArgs, overrides: &Overrides) -> Report {
    let instance = auth::resolve_instance(overrides);
    let store = CredentialStore::discover();
    // Sanitized for its length too, which the sink-level scrub in `report`
    // does not bound.
    let profile = crate::config::sanitize_name(
        &instance
            .as_ref()
            .map(|instance| instance.profile_key().to_string())
            .unwrap_or_else(|_| default_profile(overrides)),
    );
    let chosen = checks::choose(&instance, &store);

    let mut all: Vec<Check> = vec![
        checks::configuration(overrides),
        checks::instance(&instance),
        credentials::check(&store),
        checks::credential(&chosen, &profile),
        checks::connectivity(args.offline, &instance, chosen),
    ];
    let (local, cached_hash) = drift::local_spec();
    all.push(local);
    all.push(drift::online_spec(
        args.offline,
        args.spec_url.as_deref(),
        cached_hash.as_deref(),
    ));
    // Last: the agent skill gates nothing.
    all.push(skill::check());
    Report { checks: all }
}

/// The profile name to report when no instance could be resolved.
///
/// Falls back to the default name when even the config file cannot be read;
/// the configuration check has already said so.
fn default_profile(overrides: &Overrides) -> String {
    auth::active_profile(overrides).unwrap_or_else(|_| auth::paths::DEFAULT_PROFILE.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::report::Status;
    use super::*;
    use crate::exit::ExitCode;

    /// Every check key is unique: they are the keys of a `--json` object.
    #[test]
    fn the_report_has_one_entry_per_check_with_distinct_keys() {
        let report = Report {
            checks: vec![
                Check::new("configuration", Status::Ok, ""),
                Check::new("instance", Status::Ok, ""),
                Check::new("credentials", Status::Ok, ""),
                Check::new("credential", Status::Ok, ""),
                Check::new("connectivity", Status::Ok, ""),
                Check::new("local-spec", Status::Ok, ""),
                Check::new("online-spec", Status::Ok, ""),
                Check::new("skill", Status::Ok, ""),
            ],
        };
        let mut keys: Vec<&str> = report.checks.iter().map(|check| check.key).collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), count, "duplicate check key");
    }

    /// The failing path still prints the report, and the error `main` shows
    /// names the check that decided the code.
    #[test]
    fn a_blocking_finding_becomes_an_error_that_names_its_check() {
        let report = Report {
            checks: vec![
                Check::new("configuration", Status::Ok, "profile default"),
                Check::new(
                    "credential",
                    Status::Problem(ExitCode::Usage),
                    "no credential is configured for profile default",
                ),
            ],
        };
        let check = report.blocking().expect("a blocking check");
        let error = CliError::new(
            report.exit_code(),
            anyhow::anyhow!("{}: {}", check.key, check.summary),
        );
        assert_eq!(error.code, ExitCode::Usage);
        let text = error.to_string();
        assert!(text.contains("credential"), "{text}");
        assert!(text.contains("no credential is configured"), "{text}");
    }
}
