//! The credential-release boundary, and the only place a secret is obtained.
//!
//! Resolution ([`super::resolve_settings`]) applies flag > env > file to every
//! key, the base URL included. This module asks the separate question of
//! whether the resolved origin is one the resolved credential belongs to.
//!
//! This module must stay a leaf: a submodule of it could mint
//! [`BindingChecked`] without running the check. `config_isolation.rs`
//! asserts that.

use super::{ConfigError, Settings, UrlSource};

/// Proof that the credential-binding check ran for these settings.
///
/// It carries the approved settings so the proof cannot be spent on other
/// ones. Only this module can build it.
#[derive(Debug)]
pub struct BindingChecked<'settings>(&'settings Settings);

impl<'settings> BindingChecked<'settings> {
    /// The settings this check approved - the only ones a
    /// [`TokenSource`] may serve.
    pub fn settings(&self) -> &'settings Settings {
        self.0
    }
}

/// Where the secret comes from: the interface between profile resolution and
/// credential storage.
pub trait TokenSource {
    /// The bearer token for the approved settings, or a readable
    /// configuration error.
    ///
    /// The settings come out of `checked`, so an implementation cannot serve
    /// any others. Call it through [`release_token`].
    fn fetch(&self, checked: &BindingChecked<'_>) -> Result<String, ConfigError>;
}

/// Release the secret from `source`, unless the resolved origin is not one
/// the resolved credential belongs to.
///
/// It sits outside [`TokenSource`] so every source is covered.
pub fn release_token(
    source: &impl TokenSource,
    settings: &Settings,
) -> Result<String, ConfigError> {
    let checked = check_credential_binding(settings)?;
    source.fetch(&checked)
}

/// Refuse to release a profile-scoped credential to an origin the profile
/// never named.
///
/// No profile in effect means no scoping question: the global credential and
/// the global URL variable belong to the same (single) scope.
fn check_credential_binding(settings: &Settings) -> Result<BindingChecked<'_>, ConfigError> {
    let Some(profile) = settings.profile() else {
        return Ok(BindingChecked(settings));
    };
    match settings.url_source() {
        // Stated in the same command as --profile: a deliberate redirect.
        UrlSource::Flag => Ok(BindingChecked(settings)),
        // The profile named this origin itself.
        UrlSource::Profile => Ok(BindingChecked(settings)),
        UrlSource::Env => check_env_url_binding(profile, settings),
    }
}

/// Decide whether an environment-supplied base URL is the profile's own
/// instance.
///
/// - The resolved URL has no origin: nothing can be sent to it, so pass and
///   let the request channel report the invalid base URL.
/// - The profile's declared `url` has no origin: the profile needs fixing.
/// - Both parse: compare normalized origins.
fn check_env_url_binding<'settings>(
    profile: &str,
    settings: &'settings Settings,
) -> Result<BindingChecked<'settings>, ConfigError> {
    // Nothing to bind to: the profile scopes the credential but named no
    // instance, so an ambient variable would be deciding where it goes.
    let Some(declared) = settings.profile_url() else {
        return Err(ConfigError::UnboundProfileCredential {
            profile: profile.to_string(),
        });
    };
    let Some(resolved_origin) = engine::base_url_origin(settings.base_url()) else {
        return Ok(BindingChecked(settings));
    };
    let Some(declared_origin) = engine::base_url_origin(declared) else {
        return Err(ConfigError::InvalidProfileUrl {
            profile: profile.to_string(),
        });
    };
    if resolved_origin == declared_origin {
        Ok(BindingChecked(settings))
    } else {
        Err(ConfigError::ConflictingUrl {
            profile: profile.to_string(),
            source: settings.profile_source(),
        })
    }
}
