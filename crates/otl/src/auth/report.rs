//! Credential health reporting for `otl auth info` and `otl doctor`.
//!
//! A report states where credentials live, whether they are protected and
//! which kinds are present, never a credential value or a fragment of one.
//! It is built only from paths, permission bits, presence booleans and
//! display labels.

use std::path::PathBuf;

use crate::auth::credentials::{CredentialFile, CredentialStore};
use crate::auth::secret_file::Permissions;
use crate::auth::source::Method;

/// What kinds of credential a profile holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileHealth {
    /// Profile name.
    pub profile: String,
    /// Whether an OAuth session is stored.
    pub oauth: bool,
    /// Whether a refresh token is stored, so renewal is possible.
    pub renewable: bool,
    /// Whether an API key is stored.
    pub api_key: bool,
    /// Whether a client registration is recorded.
    pub client: bool,
    /// Whether that registration was created by `otl` (and can be purged).
    pub dynamic_client: bool,
    /// Whether the registration can still be deleted from the server.
    pub deletable_client: bool,
}

/// The state of the credential file as a whole.
#[derive(Debug, Clone)]
pub struct CredentialHealth {
    /// Absolute path of the credential file.
    pub path: PathBuf,
    /// Whether the file exists.
    pub exists: bool,
    /// Its permission state, as the platform can express it.
    pub permissions: Permissions,
    /// Whether the file may be used as it stands.
    pub usable: bool,
    /// Whether the file's own contents could be read as a credential file.
    /// `true` when there is no file yet.
    ///
    /// Separate from [`CredentialHealth::usable`], which also folds in the
    /// directory: `otl doctor` grades a bad file and a bad directory
    /// differently.
    pub file_readable: bool,
    /// Absolute path of the directory holding it.
    pub directory: PathBuf,
    /// Octal mode of the directory, where the platform has one.
    pub directory_mode: Option<String>,
    /// Why the directory is unusable, if it is.
    ///
    /// A directory other users can write to lets them replace the credential
    /// file or the refresh lock, whatever the file's mode says.
    pub directory_problem: Option<String>,
    /// One entry per profile that has anything stored.
    pub profiles: Vec<ProfileHealth>,
    /// Whether `OUTLINE_API_KEY` is set in this environment.
    pub env_api_key: bool,
}

/// Inspect the credential file without revealing anything in it.
///
/// A file that cannot be read still produces a report, with
/// `usable: false` and an empty profile list.
pub fn credential_health(store: &CredentialStore) -> CredentialHealth {
    let permissions = store.permissions();
    let exists = !matches!(permissions, Permissions::Missing);
    let loaded = store.load().ok();
    // A directory that does not exist yet is a fresh installation.
    let directory_problem = store
        .dir()
        .is_dir()
        .then(|| crate::auth::secret_file::require_private_dir(store.dir()).err())
        .flatten()
        // The condition, not the refusal: see `StoreError::condition`.
        .map(|error| error.condition());
    // `exists` is symlink-aware (see `file_guard::permissions`), so a
    // dangling link still counts as unreadable.
    let file_readable = !exists || loaded.is_some();
    CredentialHealth {
        path: store.path().to_path_buf(),
        exists,
        usable: permissions.usable() && directory_problem.is_none() && file_readable,
        file_readable,
        permissions,
        directory: store.dir().to_path_buf(),
        directory_mode: crate::auth::secret_file::directory_mode(store.dir()),
        directory_problem,
        profiles: loaded.as_ref().map(profiles_of).unwrap_or_default(),
        env_api_key: global_env_key_is_set(),
    }
}

/// Whether `OUTLINE_API_KEY` is set in this environment.
///
/// Presence only, never the value. A hygiene observation, not a credential
/// source: choosing a key belongs to the config gate, so this must never
/// decide anything.
fn global_env_key_is_set() -> bool {
    std::env::var(crate::config::ENV_API_KEY).is_ok_and(|value| !value.trim().is_empty())
}

/// Summarize every profile in a loaded credential file.
fn profiles_of(file: &CredentialFile) -> Vec<ProfileHealth> {
    file.profiles
        .iter()
        .filter(|(_, entry)| !entry.is_empty())
        .map(|(name, entry)| ProfileHealth {
            profile: name.clone(),
            oauth: entry.oauth.is_some(),
            renewable: entry
                .oauth
                .as_ref()
                .is_some_and(|session| session.refresh_token.is_some()),
            api_key: entry.api_key.is_some(),
            client: entry.client.is_some(),
            dynamic_client: entry
                .client
                .as_ref()
                .is_some_and(|registration| registration.dynamic),
            deletable_client: entry.client.as_ref().is_some_and(|registration| {
                registration.dynamic
                    && registration.registration_access_token.is_some()
                    && registration.registration_client_uri.is_some()
            }),
        })
        .collect()
}

impl ProfileHealth {
    /// The credential kinds this profile holds, for display.
    pub fn kinds(&self) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        if self.oauth {
            kinds.push(if self.renewable {
                "oauth session (renewable)"
            } else {
                "oauth session (not renewable, no refresh token)"
            });
        }
        if self.api_key {
            kinds.push("api key");
        }
        if self.client {
            kinds.push(if self.dynamic_client {
                "client registration (created by otl)"
            } else {
                "client registration (from an administrator)"
            });
        }
        kinds
    }
}

impl CredentialHealth {
    /// The health report as lines suitable for stdout.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = self.where_lines();
        lines.push(format!("usable:           {}", yes_no(self.usable)));
        lines.extend(self.what_lines());
        lines
    }

    /// The same lines without the store-wide `usable:` verdict, for
    /// `otl doctor`, which grades the file and the directory separately.
    pub fn lines_without_verdict(&self) -> Vec<String> {
        let mut lines = self.where_lines();
        lines.extend(self.what_lines());
        lines
    }

    /// Where the credentials live, and what state that location is in.
    fn where_lines(&self) -> Vec<String> {
        vec![
            format!("credential file:  {}", self.path.display()),
            format!("exists:           {}", yes_no(self.exists)),
            format!("permissions:      {}", self.permissions.describe()),
            format!("directory:        {}", self.describe_directory()),
        ]
    }

    /// What is stored, and what else is lying around in the environment.
    fn what_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "OUTLINE_API_KEY:  {}",
            if self.env_api_key {
                "set (plaintext in the environment)"
            } else {
                "not set"
            }
        )];
        if self.profiles.is_empty() {
            lines.push("stored profiles:  none".to_string());
            return lines;
        }
        for profile in &self.profiles {
            lines.push(format!(
                "profile {}: {}",
                profile.profile,
                profile.kinds().join(", ")
            ));
            if profile.dynamic_client && !profile.deletable_client {
                lines.push(
                    "\x20 warning: this registration has no management token, so \
                     `otl auth logout --purge` cannot delete it from the server"
                        .to_string(),
                );
            }
        }
        lines
    }
}

impl CredentialHealth {
    /// One line about the directory holding the credential file.
    ///
    /// States the actual mode rather than a label: `0755` passes the
    /// "only the owner can write" rule but is not owner-only.
    fn describe_directory(&self) -> String {
        let path = self.directory.display();
        match (&self.directory_problem, &self.directory_mode) {
            (Some(problem), _) => format!("{path} - PROBLEM: {problem}"),
            (None, Some(mode)) => format!("{path} ({mode}, not writable by other users)"),
            (None, None) => format!("{path} (present)"),
        }
    }
}

/// Render a boolean for a report line.
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Label for the credential a request would actually use.
pub fn method_line(method: Method) -> String {
    format!("method:           {}", method.label())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::auth::credentials::{ClientRegistration, OAuthSession};

    const SECRET: &str = "TOKEN-SECRET-9c7a";

    fn scratch() -> (tempfile::TempDir, CredentialStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::at(dir.path().to_path_buf());
        (dir, store)
    }

    fn populated(store: &CredentialStore) {
        let mut file = CredentialFile::default();
        let entry = file.profile_mut("default");
        entry.api_key = Some(SECRET.to_string());
        entry.oauth = Some(OAuthSession {
            access_token: SECRET.to_string(),
            refresh_token: Some(SECRET.to_string()),
            expires_at: Some(1_900_000_000),
            scope: Some("read write".to_string()),
            client_id: SECRET.to_string(),
            token_endpoint: "https://docs.example.com/oauth/token".to_string(),
            revocation_endpoint: None,
            account: Some("Alice <alice@example.com>".to_string()),
            workspace: Some("Acme".to_string()),
        });
        entry.client = Some(ClientRegistration {
            client_id: SECRET.to_string(),
            client_secret: Some(SECRET.to_string()),
            registration_access_token: Some(SECRET.to_string()),
            registration_client_uri: Some("https://docs.example.com/oauth/clients/1".to_string()),
            redirect_uri: "http://127.0.0.1:41234/callback".to_string(),
            dynamic: true,
            origin: Some("https://docs.example.com".to_string()),
        });
        store.save(&file).unwrap();
    }

    #[test]
    fn the_report_never_contains_a_credential_or_a_fragment_of_one() {
        let (_dir, store) = scratch();
        populated(&store);
        let health = credential_health(&store);
        let rendered = format!("{}\n{health:?}", health.lines().join("\n"));
        assert!(
            !rendered.contains("TOKEN-SECRET"),
            "credential leaked into the health report: {rendered}"
        );
        // Not even a prefix of it.
        assert!(!rendered.contains("TOKEN-"), "{rendered}");
        assert!(!rendered.contains("9c7a"), "{rendered}");
    }

    #[test]
    fn the_report_states_where_credentials_live_and_which_kinds_exist() {
        let (_dir, store) = scratch();
        populated(&store);
        let health = credential_health(&store);
        let rendered = health.lines().join("\n");
        assert!(
            rendered.contains(&store.path().display().to_string()),
            "{rendered}"
        );
        assert!(rendered.contains("oauth session (renewable)"), "{rendered}");
        assert!(rendered.contains("api key"), "{rendered}");
        assert!(rendered.contains("created by otl"), "{rendered}");
        assert!(health.usable);
        assert!(health.exists);
    }

    #[test]
    fn a_fresh_installation_reports_an_absent_file_rather_than_a_problem() {
        let (_dir, store) = scratch();
        let health = credential_health(&store);
        assert!(!health.exists);
        assert!(health.usable, "a missing file is not a permissions problem");
        assert_eq!(health.permissions, Permissions::Missing);
        assert!(health.lines().iter().any(|line| line.contains("none")));
    }

    #[cfg(unix)]
    #[test]
    fn an_over_wide_file_is_reported_as_unusable_with_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, store) = scratch();
        populated(&store);
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let health = credential_health(&store);
        assert!(!health.usable, "a world-readable file must not be usable");
        let rendered = health.lines().join("\n");
        assert!(rendered.contains("0644"), "{rendered}");
        assert!(rendered.contains("TOO OPEN"), "{rendered}");
        assert!(!rendered.contains("TOKEN-SECRET"), "{rendered}");
        // Profiles cannot be listed from a file that must not be read.
        assert!(health.profiles.is_empty());
    }

    #[test]
    fn a_registration_that_cannot_be_deleted_is_called_out() {
        let (_dir, store) = scratch();
        let mut file = CredentialFile::default();
        file.profile_mut("default").client = Some(ClientRegistration {
            client_id: "c".to_string(),
            client_secret: None,
            registration_access_token: None,
            registration_client_uri: None,
            redirect_uri: "http://127.0.0.1:41234/callback".to_string(),
            dynamic: true,
            origin: None,
        });
        store.save(&file).unwrap();

        let health = credential_health(&store);
        assert!(!health.profiles[0].deletable_client);
        let rendered = health.lines().join("\n");
        assert!(
            rendered.contains("cannot delete it from the server"),
            "{rendered}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_other_users_can_write_is_reported_as_a_problem() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, store) = scratch();
        populated(&store);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

        let health = credential_health(&store);
        assert!(health.directory_problem.is_some(), "{health:?}");
        assert!(
            !health.usable,
            "a directory anyone can write to must make the store unusable"
        );
        let rendered = health.lines().join("\n");
        assert!(rendered.contains("directory:"), "{rendered}");
        assert!(rendered.contains("PROBLEM"), "{rendered}");
        assert!(rendered.contains("0777"), "{rendered}");
        assert!(!rendered.contains(SECRET), "{rendered}");

        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
    }

    #[cfg(unix)]
    #[test]
    fn a_0755_directory_is_reported_with_its_real_mode() {
        // Allowed, since others cannot write it, but not owner-only.
        use std::os::unix::fs::PermissionsExt;

        let (dir, store) = scratch();
        populated(&store);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        let health = credential_health(&store);
        assert!(health.usable, "0755 must remain usable");
        let rendered = health.lines().join("\n");
        assert!(rendered.contains("0755"), "{rendered}");
        assert!(
            !rendered.contains("owner-only"),
            "0755 was described as owner-only: {rendered}"
        );
        assert!(
            rendered.contains("not writable by other users"),
            "{rendered}"
        );

        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
    }

    #[test]
    fn a_healthy_directory_is_named_without_a_problem() {
        let (_dir, store) = scratch();
        populated(&store);
        let health = credential_health(&store);
        assert!(health.directory_problem.is_none(), "{health:?}");
        let rendered = health.lines().join("\n");
        assert!(
            rendered.contains(&store.dir().display().to_string()),
            "the directory must be named: {rendered}"
        );
        assert!(!rendered.contains("PROBLEM"), "{rendered}");
    }

    /// A file that cannot be parsed is distinguishable from a directory
    /// problem; both leave `usable` false.
    #[test]
    fn an_unparsable_file_is_reported_as_unreadable_rather_than_as_a_directory_problem() {
        let (_dir, store) = scratch();
        populated(&store);
        // Keeps the 0600 mode; only the content is bad.
        std::fs::write(store.path(), b"this is not a credential file").unwrap();

        let health = credential_health(&store);
        assert!(!health.file_readable, "{health:?}");
        assert!(!health.usable);
        assert!(health.permissions.usable(), "the mode is still 0600");
        assert!(health.directory_problem.is_none(), "{health:?}");
        assert!(health.profiles.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_sound_file_in_a_writable_directory_is_readable_but_not_usable() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, store) = scratch();
        populated(&store);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

        let health = credential_health(&store);
        // The file is fine, the directory is not.
        assert!(health.file_readable, "{health:?}");
        assert!(health.directory_problem.is_some());
        assert!(!health.usable);

        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
    }

    #[test]
    fn a_missing_file_counts_as_readable() {
        let (_dir, store) = scratch();
        let health = credential_health(&store);
        assert!(
            health.file_readable,
            "there is nothing wrong with a file that does not exist yet"
        );
    }

    /// A dangling symlink is something at the path that every read refuses
    /// (`read_checked` opens `O_NOFOLLOW`).
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_a_file_problem_and_not_an_absent_file() {
        let (dir, store) = scratch();
        std::os::unix::fs::symlink(dir.path().join("nowhere"), store.path()).unwrap();

        let health = credential_health(&store);
        assert!(health.exists, "something IS at that path: {health:?}");
        assert!(!health.file_readable, "every read of it fails: {health:?}");
        assert!(!health.usable);
        let rendered = health.lines().join("\n");
        assert!(rendered.contains("symbolic link"), "{rendered}");
        assert!(
            !rendered.contains("does not exist yet"),
            "the path is not empty: {rendered}"
        );
    }

    /// A symlink to a sound file is refused too: the read path opens
    /// `O_NOFOLLOW`.
    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_sound_file_is_also_a_file_problem() {
        let (dir, store) = scratch();
        let real = dir.path().join("real.toml");
        let inner = CredentialStore::at(dir.path().to_path_buf());
        populated(&inner);
        std::fs::rename(inner.path(), &real).unwrap();
        std::os::unix::fs::symlink(&real, store.path()).unwrap();

        let health = credential_health(&store);
        assert!(health.exists);
        assert!(!health.file_readable, "{health:?}");
        assert!(!health.usable);
        assert!(health.profiles.is_empty(), "nothing may be read from it");
    }

    #[test]
    fn the_verdict_free_rendering_drops_only_the_usable_line() {
        let (_dir, store) = scratch();
        populated(&store);
        let health = credential_health(&store);

        let full = health.lines();
        let without = health.lines_without_verdict();
        assert_eq!(
            full.len(),
            without.len() + 1,
            "exactly one line differs:\n{full:?}\n{without:?}"
        );
        assert!(full.iter().any(|line| line.starts_with("usable:")));
        assert!(
            !without.iter().any(|line| line.starts_with("usable:")),
            "the composite verdict must be gone: {without:?}"
        );
        // Everything else survives, in order.
        let kept: Vec<&String> = full
            .iter()
            .filter(|line| !line.starts_with("usable:"))
            .collect();
        assert_eq!(kept, without.iter().collect::<Vec<&String>>());
    }

    // --- what a health report may print about a store error ----------
    //
    // `directory_problem` describes; it must not carry the write path's
    // "refusing" verdict.

    fn too_open() -> crate::auth::error::StoreError {
        crate::auth::error::StoreError::DirectoryTooOpen {
            path: "/home/u/.config/outline-cli".to_string(),
            mode: "0777".to_string(),
        }
    }

    /// `Display` is the write path refusing; `condition` is a report
    /// describing.
    #[test]
    fn the_display_refuses_and_the_condition_only_describes() {
        let displayed = too_open().to_string();
        assert!(displayed.contains("refusing to use it"), "{displayed}");
        assert!(displayed.contains("chmod 700"), "{displayed}");

        let condition = too_open().condition();
        assert!(
            !condition.contains("refusing"),
            "a description must not carry the write path's verdict: {condition}"
        );
        // The facts survive.
        assert!(
            condition.contains("/home/u/.config/outline-cli"),
            "{condition}"
        );
        assert!(condition.contains("0777"), "{condition}");
        assert!(condition.contains("writable by other users"), "{condition}");
    }

    #[test]
    fn the_other_two_directory_conditions_also_drop_the_verdict() {
        let foreign = crate::auth::error::StoreError::ForeignOwner {
            path: "/d".to_string(),
            owner: 501,
            us: 502,
        };
        assert!(!foreign.condition().contains("refusing"), "{foreign}");
        assert!(foreign.condition().contains("501"), "{foreign}");

        let wrong_type = crate::auth::error::StoreError::NotARegularFile {
            path: "/d".to_string(),
            kind: "a directory",
        };
        assert!(!wrong_type.condition().contains("refusing"), "{wrong_type}");
        assert!(
            wrong_type.condition().contains("a directory"),
            "{wrong_type}"
        );
    }

    /// A variant that carries no verdict keeps its own message.
    #[test]
    fn a_verdict_free_variant_describes_itself() {
        let error = crate::auth::error::StoreError::Parse {
            path: "/d/credentials.toml".to_string(),
            reason: "line 3".to_string(),
        };
        assert_eq!(error.condition(), error.to_string());
    }

    #[test]
    fn profiles_with_nothing_stored_are_not_listed() {
        let (_dir, store) = scratch();
        let mut file = CredentialFile::default();
        file.profile_mut("empty");
        file.profile_mut("real").api_key = Some("k".to_string());
        store.save(&file).unwrap();

        let health = credential_health(&store);
        let names: Vec<_> = health.profiles.iter().map(|p| p.profile.as_str()).collect();
        assert_eq!(names, vec!["real"]);
    }
}
