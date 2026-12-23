//! Releasing a credential that came out of the credential file.
//!
//! The `auth` module reads the file and owns its hygiene. This module decides
//! whether what was read may be sent to the resolved instance, by being an
//! ordinary [`TokenSource`], so the binding check in
//! [`crate::config::release_token`] applies to it as to an environment
//! variable.
//!
//! The file is not read here because `config` is the lower layer, and
//! `config_isolation.rs` compiles this module tree on its own against a short
//! list of `--extern` crates. That probe scans for `crate::` in the config
//! sources, doc comments included, so `auth` is named here in prose rather
//! than through an intra-doc link.

use std::path::Path;

use super::release::{BindingChecked, TokenSource};
use super::resolved::Settings;
use super::{AuthMethod, ConfigError};

/// A credential read out of the credential file, awaiting release.
///
/// The path is for the diagnostic when there is nothing to release; the
/// secret is never part of any message.
pub struct StoredCredential<'a> {
    /// What the file holds for the selected profile under the resolved
    /// authentication method, if anything.
    token: Option<&'a str>,
    /// Absolute path of the credential file, for diagnostics only.
    path: &'a Path,
}

impl<'a> StoredCredential<'a> {
    /// A stored credential, or the absence of one, for `path`.
    pub fn new(token: Option<&'a str>, path: &'a Path) -> Self {
        Self { token, path }
    }

    /// Whether there is anything here to release.
    pub fn is_present(&self) -> bool {
        self.token.is_some()
    }
}

impl TokenSource for StoredCredential<'_> {
    /// Release the stored credential, or explain that there is none.
    fn fetch(&self, checked: &BindingChecked<'_>) -> Result<String, ConfigError> {
        let settings = checked.settings();
        self.token
            .map(str::to_string)
            .ok_or_else(|| ConfigError::MissingStoredCredential {
                profile: settings.profile().map(str::to_string),
                method: settings.auth(),
                path: self.path.to_path_buf(),
            })
    }
}

/// Which store a credential should be released from for these settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `OUTLINE_API_KEY` / `OUTLINE_API_KEY_<PROFILE>`.
    Environment,
    /// The credential file, written by `otl auth login` / `set-key`.
    CredentialFile,
}

/// Pick the source for `settings`, given whether the file has anything.
///
/// 1. `auth = "oauth"` can only come from the credential file. An
///    environment variable cannot hold a renewable session.
/// 2. Otherwise the credential file wins when it has something. A stored key
///    was put there deliberately by `otl auth set-key`; an exported variable
///    is often left over from another shell.
///
/// This decides file vs environment only. Which credential inside the file
/// is used is decided by `auth`, which passes only a stored API key in as
/// `file_has_credential`.
pub fn select(settings: &Settings, file_has_credential: bool) -> Source {
    match settings.auth() {
        AuthMethod::Oauth => Source::CredentialFile,
        AuthMethod::ApiKey if file_has_credential => Source::CredentialFile,
        AuthMethod::ApiKey => Source::Environment,
    }
}

// Tests live in `crates/otl/tests/config_credentials.rs`, because a real
// `Settings` comes only from `resolve_settings`.
