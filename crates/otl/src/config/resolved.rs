//! Resolved settings, and the only code that can produce them.
//!
//! Rust privacy is module-tree wide, so [`Settings`]'s fields live here, in a
//! module with no children, which makes [`resolve_settings`] the only
//! constructor. The credential-release gate decides from
//! [`Settings::url_source`], so a hand-built `Settings` claiming
//! [`UrlSource::Flag`] would be handed any profile's key for any origin.
//!
//! This module must stay a leaf; `config_isolation.rs` asserts it.

use std::fmt;

use super::{
    check_api_key_var_is_unambiguous, lookup_profile, non_blank, redacted_name, redacted_origin,
    AuthMethod, ConfigError, EnvLayer, LoadedConfig, Overrides,
};

/// Which layer selected the profile, so a diagnostic can name the action that
/// undoes the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSource {
    /// `--profile NAME`.
    Flag,
    /// `OUTLINE_PROFILE`.
    Env,
    /// `default_profile` in the user config file.
    DefaultProfile,
}

impl ProfileSource {
    /// How to stop selecting this profile, phrased for this source.
    pub fn how_to_drop(self) -> &'static str {
        match self {
            Self::Flag => "drop --profile",
            Self::Env => "unset OUTLINE_PROFILE",
            Self::DefaultProfile => "remove `default_profile` from your config file",
        }
    }
}

/// Which layer supplied the base URL.
///
/// The credential-release gate treats them differently: a `--url` in the same
/// command is a deliberate redirect, while an environment variable is ambient
/// and has to agree with the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlSource {
    /// `--url`.
    Flag,
    /// `OUTLINE_URL`.
    Env,
    /// The selected profile's `url`.
    Profile,
}

/// Everything resolved except the secret itself.
///
/// The only way to obtain one is [`resolve_settings`].
#[derive(Clone)]
pub struct Settings {
    /// Named profile in effect, if any.
    profile: Option<String>,
    /// Base URL of the Outline instance.
    base_url: String,
    /// Which layer supplied `base_url`.
    url_source: UrlSource,
    /// Which layer selected the profile, when one is in effect.
    profile_source: ProfileSource,
    /// The selected profile's own `url`, when it declared one, so
    /// [`super::release::release_token`] can compare origins.
    profile_url: Option<String>,
    /// How to authenticate to it.
    auth: AuthMethod,
}

impl Settings {
    /// The named profile in effect, if any.
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// The resolved base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Which layer supplied the base URL.
    pub fn url_source(&self) -> UrlSource {
        self.url_source
    }

    /// Which layer selected the profile. Meaningless when no profile is in
    /// effect; a diagnostic only reads it when one is.
    pub fn profile_source(&self) -> ProfileSource {
        self.profile_source
    }

    /// The selected profile's own `url`, when it declared one.
    pub fn profile_url(&self) -> Option<&str> {
        self.profile_url.as_deref()
    }

    /// The resolved authentication method.
    pub fn auth(&self) -> AuthMethod {
        self.auth
    }
}

impl fmt::Debug for Settings {
    /// Manual impl: same base-URL redaction rule as `super::Config`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("profile", &redacted_name(self.profile.as_deref()))
            .field("base_url_origin", &redacted_origin(Some(&self.base_url)))
            .field("url_source", &self.url_source)
            .field("profile_source", &self.profile_source)
            .field(
                "profile_url_origin",
                &redacted_origin(self.profile_url.as_deref()),
            )
            .field("auth", &self.auth)
            .finish()
    }
}

/// Which profile is selected, and which layer selected it.
///
/// Needs no base URL, so `otl auth logout` can use it when no instance is
/// configured.
pub fn resolve_profile_name<'a>(
    overrides: &'a Overrides,
    env: &'a EnvLayer,
    loaded: &'a LoadedConfig,
) -> (Option<&'a str>, ProfileSource) {
    // `non_blank` on the flag as well as the env value: the two layers are
    // interchangeable everywhere else, so `--profile "  work  "` must not
    // mean something different from `OUTLINE_PROFILE="  work  "`.
    match non_blank(overrides.profile.as_deref()) {
        Some(_) => (
            overrides.profile.as_deref().map(str::trim),
            ProfileSource::Flag,
        ),
        None => match env.profile() {
            Some(name) => (Some(name), ProfileSource::Env),
            None => (
                loaded.file.default_profile.as_deref(),
                ProfileSource::DefaultProfile,
            ),
        },
    }
}

/// Resolve everything but the secret, applying flag > env > file per key.
pub fn resolve_settings(
    overrides: &Overrides,
    env: &EnvLayer,
    loaded: &LoadedConfig,
) -> Result<Settings, ConfigError> {
    let (requested, profile_source) = resolve_profile_name(overrides, env, loaded);
    let from_file = profile_source == ProfileSource::DefaultProfile;
    let profile = match requested {
        Some(name) => Some(lookup_profile(name, loaded, from_file)?),
        None => None,
    };
    if let Some((name, _)) = profile {
        check_api_key_var_is_unambiguous(name, loaded)?;
    }
    // Whether the resolved origin may receive the credential is asked later,
    // at the credential-release boundary, not by bending precedence here.
    let profile_url = profile.and_then(|(_, p)| non_blank(p.url.as_deref()));
    let (base_url, url_source) = non_blank(overrides.url.as_deref())
        .map(|url| (url, UrlSource::Flag))
        .or_else(|| env.url.clone().map(|url| (url, UrlSource::Env)))
        .or_else(|| profile_url.clone().map(|url| (url, UrlSource::Profile)))
        .ok_or_else(|| ConfigError::MissingUrl {
            profile: profile.map(|(name, _)| name.to_string()),
        })?;
    Ok(Settings {
        profile: profile.map(|(name, _)| name.to_string()),
        base_url,
        url_source,
        profile_source,
        profile_url,
        auth: profile.and_then(|(_, p)| p.auth).unwrap_or_default(),
    })
}
