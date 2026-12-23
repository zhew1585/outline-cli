//! Which credential a profile offers, and whether it may be used against
//! the instance in hand.
//!
//! Pure functions over stored state. [`crate::auth::source`] owns the
//! provider that serves and renews the chosen credential.

use std::env;

use crate::auth::credentials::{OAuthSession, ProfileCredentials};
use crate::auth::error::OAuthError;
use crate::auth::oauth;

/// Environment variable that silences the plaintext-key warning.
pub const ENV_NO_KEY_WARNING: &str = "OUTLINE_NO_KEY_WARNING";

/// The one-time warning about keeping an API key in the environment.
///
/// `{variable}` is the variable the key came from, global or
/// profile-scoped.
const ENV_KEY_WARNING: &str = "warning: authenticating with the API key in \
     {variable}. An environment variable is readable by every process \
     you start and tends to end up in shell history, CI logs and crash \
     reports. Run `otl auth set-key` to store it in the credential file \
     (owner-only) instead. Set OUTLINE_NO_KEY_WARNING=1 to silence this.";

/// How long before its stated expiry an access token is treated as spent,
/// to cover clock skew and time in flight.
pub const EXPIRY_SKEW_SECONDS: i64 = 60;

/// How a profile is authenticating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// An OAuth session obtained through `otl auth login`.
    OAuth,
    /// An API key stored in the credential file.
    StoredApiKey,
    /// An API key taken from the environment.
    EnvApiKey,
}

impl Method {
    /// Label for `auth info`.
    pub fn label(self) -> &'static str {
        match self {
            Self::OAuth => "oauth (browser login)",
            Self::StoredApiKey => "api key (credential file)",
            Self::EnvApiKey => "api key (OUTLINE_API_KEY environment variable)",
        }
    }
}

/// What `otl auth info` prints about the chosen credential. No secret.
///
/// Built by [`crate::auth::resolve_credential`], so it describes the
/// decision that was actually made.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The method actually in use.
    pub method: Method,
    /// Every credential available for this profile, highest priority
    /// first, so `auth info` can show what is being shadowed.
    pub available: Vec<Method>,
    /// Granted scope, when known. Sessions only.
    pub scope: Option<String>,
    /// Account label captured at login, when known. Sessions only.
    pub account: Option<String>,
    /// Workspace label captured at login, when known. Sessions only.
    pub workspace: Option<String>,
    /// Seconds until the access token expires; negative when already
    /// expired, `None` for credentials that do not expire.
    pub expires_in: Option<i64>,
    /// Whether the credential renews itself. Sessions only.
    pub renewable: bool,
}

impl Snapshot {
    /// The report for a fixed key: no expiry, no scope, no renewal.
    ///
    /// `available` lists what else the profile could have used, `method` at
    /// its head, so the "also available" line names what is shadowed.
    pub fn fixed(method: Method, available: Vec<Method>) -> Self {
        let available = Self::ordered(method, available);
        Self {
            method,
            available,
            scope: None,
            account: None,
            workspace: None,
            expires_in: None,
            renewable: false,
        }
    }

    /// The report for a session, from the provider's non-secret detail.
    pub fn from_session(
        available: Vec<Method>,
        detail: crate::auth::source::SessionDetail,
    ) -> Self {
        let available = Self::ordered(Method::OAuth, available);
        Self {
            method: Method::OAuth,
            available,
            scope: detail.scope,
            account: detail.account,
            workspace: detail.workspace,
            expires_in: detail.expires_in,
            renewable: detail.renewable,
        }
    }

    /// `method` first, everything else after it, no duplicates.
    ///
    /// `auth info` reads the tail as "shadowed", so the head must be the
    /// method in use.
    fn ordered(method: Method, available: Vec<Method>) -> Vec<Method> {
        let mut ordered = vec![method];
        ordered.extend(available.into_iter().filter(|other| *other != method));
        ordered
    }
}

/// Which credentials the credential file holds for a profile, in precedence
/// order.
///
/// The file only: whether the environment supplies a key is the config
/// gate's decision, combined in [`crate::auth::resolve_credential`].
pub fn available(profile: Option<&ProfileCredentials>) -> Vec<Method> {
    let mut methods = Vec::new();
    if profile.is_some_and(|p| p.oauth.is_some()) {
        methods.push(Method::OAuth);
    }
    if profile.is_some_and(|p| p.api_key.is_some()) {
        methods.push(Method::StoredApiKey);
    }
    methods
}

/// Warn once about a key living in the environment. Called where the key is
/// chosen, once per command run.
pub fn warn_about_env_key(variable: &str) {
    if env::var(ENV_NO_KEY_WARNING).is_ok() {
        return;
    }
    crate::stdio::write_diagnostic_line(&ENV_KEY_WARNING.replace("{variable}", variable));
}

/// Whether a session may be sent without refreshing it first.
///
/// A token inside [`EXPIRY_SKEW_SECONDS`] of its expiry is refreshed early.
pub fn fresh_enough(session: &OAuthSession) -> bool {
    match session.expires_at {
        Some(at) => oauth::now_unix() + EXPIRY_SKEW_SECONDS < at,
        // No expiry recorded: use it and let a 401 sort it out.
        None => true,
    }
}

/// Whether the session on disk already replaces `superseded`.
///
/// The single-flight acceptance test. It does not apply the safety margin:
/// with a short-lived token, every waiting process would refresh again and
/// spend a single-use refresh token each.
pub fn superseded_by(session: &OAuthSession, superseded: &str) -> bool {
    if session.access_token == superseded {
        return false;
    }
    match session.expires_at {
        Some(at) => oauth::now_unix() < at,
        None => true,
    }
}

/// Refuse stored credentials that belong to another instance.
///
/// 1. The profile-level binding, which covers the API key.
/// 2. The OAuth session's own origin, from the token endpoint captured at
///    login, in case `profile.origin` was rewritten around another
///    instance's session.
///
/// A client registration authenticates nothing, so it is not considered.
pub fn check_binding(
    entry: Option<&ProfileCredentials>,
    profile: &str,
    origin: &str,
) -> Result<(), OAuthError> {
    let Some(entry) = entry else {
        return Ok(());
    };
    // Nothing that could authenticate means nothing to misdirect.
    if !entry.has_authenticator() {
        return Ok(());
    }
    let mismatch = |stored: String| OAuthError::InstanceMismatch {
        profile: profile.to_string(),
        stored,
        current: origin.to_string(),
    };
    if !entry.is_bound_to(origin) {
        return Err(mismatch(
            entry
                .origin
                .clone()
                .unwrap_or_else(|| "an unrecorded instance".to_string()),
        ));
    }
    match entry.session_origin() {
        Some(session_origin) if session_origin != origin => Err(mismatch(session_origin)),
        _ => Ok(()),
    }
}
