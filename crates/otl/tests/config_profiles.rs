//! User config file, named profiles, and the strict
//! flag > env > config-file precedence (applied per key, not per layer).
//!
//! Layers are built as data (`Overrides` + `EnvLayer`) against a temp config
//! path: no test touches the real user config or the process environment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use otl::config::{
    release_token, resolve_settings, AuthMethod, Config, ConfigError, ConfigSource, EnvLayer,
    Overrides, Settings, UrlSource,
};
use tempfile::TempDir;

/// Write a config file into a fresh temp dir and return (dir, path).
fn config_file(body: &str) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, body).unwrap();
    (dir, path)
}

/// Overrides naming an explicit config file, so the user's real config is
/// never consulted.
fn overrides_for(path: &Path) -> Overrides {
    Overrides {
        config_path: Some(path.to_path_buf()),
        ..Overrides::default()
    }
}

/// Resolve a `Settings` without a config file (the type has no public
/// constructor).
fn settings_from_env(dir: &TempDir, env: &EnvLayer) -> Settings {
    let loaded = otl::config::load_from(&absent_default_source(dir)).unwrap();
    resolve_settings(&Overrides::default(), env, &loaded).unwrap()
}

/// Release a credential through the shared gate, as the binary does.
fn release(env: &EnvLayer, resolved: &Settings) -> Result<String, ConfigError> {
    release_token(&otl::config::EnvApiKey(env), resolved)
}

/// Resolve settings from explicit layers, with the config file loaded from
/// `overrides`/`env` exactly as the binary does.
fn settings(
    overrides: &Overrides,
    env: &EnvLayer,
) -> Result<otl::config::Settings, otl::config::ConfigError> {
    let loaded = otl::config::load_file(overrides, env)?;
    resolve_settings(overrides, env, &loaded)
}

const TWO_PROFILES: &str = r#"
default_profile = "personal"

[profiles.work]
url = "https://work.example.com"
auth = "api-key"

[profiles.personal]
url = "https://personal.example.com"
"#;

#[test]
fn profile_flag_selects_the_instance() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let resolved = settings(&overrides, &EnvLayer::default()).unwrap();
    assert_eq!(resolved.base_url(), "https://work.example.com");
    assert_eq!(resolved.profile(), Some("work"));
    assert_eq!(resolved.auth(), AuthMethod::ApiKey);
}

#[test]
fn profile_env_var_selects_the_instance() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let env = EnvLayer::default().with_profile("work");
    let resolved = settings(&overrides_for(&path), &env).unwrap();
    assert_eq!(resolved.base_url(), "https://work.example.com");
}

#[test]
fn default_profile_applies_when_nothing_selects_one() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let resolved = settings(&overrides_for(&path), &EnvLayer::default()).unwrap();
    assert_eq!(resolved.base_url(), "https://personal.example.com");
    assert_eq!(resolved.profile(), Some("personal"));
}

#[test]
fn profile_flag_beats_profile_env_var() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let env = EnvLayer::default().with_profile("personal");
    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.base_url(), "https://work.example.com");
}

#[test]
fn url_precedence_is_flag_then_env_then_file() {
    // With no profile in effect the file has no URL to contribute.
    let dir = tempfile::tempdir().unwrap();
    let loaded = otl::config::load_from(&absent_default_source(&dir)).unwrap();
    let env = EnvLayer::default().with_url("https://env.example.com");
    let env_wins = resolve_settings(&Overrides::default(), &env, &loaded).unwrap();
    assert_eq!(env_wins.base_url(), "https://env.example.com");

    let overrides = Overrides {
        url: Some("https://flag.example.com".to_string()),
        ..Overrides::default()
    };
    let flag_wins = resolve_settings(&overrides, &env, &loaded).unwrap();
    assert_eq!(flag_wins.base_url(), "https://flag.example.com");

    // With a profile in effect the file supplies the URL and the flag
    // outranks it.
    let (_dir, path) = config_file(TWO_PROFILES);
    let file_only = settings(&overrides_for(&path), &EnvLayer::default()).unwrap();
    assert_eq!(file_only.base_url(), "https://personal.example.com");
    let mut with_flag = overrides_for(&path);
    with_flag.url = Some("https://flag.example.com".to_string());
    let flag_over_file = settings(&with_flag, &EnvLayer::default()).unwrap();
    assert_eq!(flag_over_file.base_url(), "https://flag.example.com");
}

#[test]
fn precedence_is_applied_per_key_not_per_layer() {
    // Profile from env, URL from flag, auth from file, in one resolution.
    let (_dir, path) = config_file(
        r#"
        default_profile = "personal"

        [profiles.work]
        url = "https://work.example.com"
        auth = "oauth"

        [profiles.personal]
        url = "https://personal.example.com"
        "#,
    );
    let mut overrides = overrides_for(&path);
    overrides.url = Some("https://flag.example.com".to_string());
    let env = EnvLayer::default().with_profile("work");
    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.profile(), Some("work"), "env profile lost");
    assert_eq!(
        resolved.base_url(),
        "https://flag.example.com",
        "flag URL lost"
    );
    assert_eq!(resolved.auth(), AuthMethod::Oauth, "profile auth was lost");
}

#[test]
fn an_env_url_resolves_by_precedence_then_the_gate_refuses_the_credential() {
    // Resolution honours flag > env > file; whether that origin may receive
    // this profile's credential is decided separately at release.
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let env = EnvLayer::default()
        .with_url("https://elsewhere.example.com")
        .with_profile_api_key("work", "key-for-work");

    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.base_url(), "https://elsewhere.example.com");
    assert_eq!(resolved.url_source(), UrlSource::Env);
    assert_eq!(resolved.profile_url(), Some("https://work.example.com"));

    let error = release(&env, &resolved).unwrap_err();
    assert!(
        matches!(error, ConfigError::ConflictingUrl { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("OUTLINE_URL"), "{message}");
    assert!(message.contains("work"), "{message}");
    assert!(!message.contains("elsewhere.example.com"), "{message}");
    assert!(!message.contains("key-for-work"), "{message}");
}

#[test]
fn an_env_url_matching_the_profile_origin_releases_the_credential() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let env = EnvLayer::default()
        .with_url("https://work.example.com")
        .with_profile_api_key("work", "key-for-work");
    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.url_source(), UrlSource::Env);
    assert_eq!(release(&env, &resolved).unwrap(), "key-for-work");
}

#[test]
fn origin_equivalence_is_normalized_not_a_string_comparison() {
    // The request channel normalizes these, so the gate must too.
    for (declared, from_env, bound) in [
        ("http://127.0.0.1:9", "http://127.0.0.1:9/", true),
        ("http://127.0.0.1:9/", "http://127.0.0.1:9", true),
        ("https://Work.Example.COM", "https://work.example.com", true),
        (
            "https://work.example.com:443",
            "https://work.example.com",
            true,
        ),
        (
            "http://work.example.com:80",
            "http://work.example.com",
            true,
        ),
        // A different path is still the same server receiving the key.
        (
            "https://work.example.com",
            "https://work.example.com/sub",
            true,
        ),
        // Genuinely different instances.
        (
            "https://work.example.com",
            "https://other.example.com",
            false,
        ),
        ("https://work.example.com", "http://work.example.com", false),
        (
            "https://work.example.com",
            "https://work.example.com:8443",
            false,
        ),
    ] {
        let (_dir, path) = config_file(&format!("[profiles.work]\nurl = \"{declared}\"\n"));
        let mut overrides = overrides_for(&path);
        overrides.profile = Some("work".to_string());
        let env = EnvLayer::default()
            .with_url(from_env)
            .with_profile_api_key("work", "key-for-work");
        let resolved = settings(&overrides, &env).unwrap();
        assert_eq!(
            release(&env, &resolved).is_ok(),
            bound,
            "declared {declared:?} vs env {from_env:?}"
        );
    }
}

#[test]
fn a_profile_that_declares_no_url_cannot_bind_an_env_url() {
    let (_dir, path) = config_file("[profiles.work]\nauth = \"api-key\"\n");
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let env = EnvLayer::default()
        .with_url("https://ambient.example.com")
        .with_profile_api_key("work", "key-for-work");

    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.base_url(), "https://ambient.example.com");
    assert_eq!(resolved.url_source(), UrlSource::Env);
    assert_eq!(resolved.profile_url(), None);

    let error = release(&env, &resolved).unwrap_err();
    assert!(
        matches!(error, ConfigError::UnboundProfileCredential { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("work"), "{message}");
    assert!(!message.contains("key-for-work"), "{message}");

    // --url directs the run deliberately and does release the credential.
    overrides.url = Some("https://explicit.example.com".to_string());
    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.url_source(), UrlSource::Flag);
    assert_eq!(release(&env, &resolved).unwrap(), "key-for-work");
}

#[test]
fn the_url_flag_is_a_deliberate_redirect_and_binds() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    overrides.url = Some("https://elsewhere.example.com".to_string());
    let env = EnvLayer::default()
        .with_url("https://third.example.com")
        .with_profile_api_key("work", "key-for-work");
    let resolved = settings(&overrides, &env).unwrap();
    assert_eq!(resolved.base_url(), "https://elsewhere.example.com");
    assert_eq!(resolved.url_source(), UrlSource::Flag);
    assert_eq!(release(&env, &resolved).unwrap(), "key-for-work");
}

#[test]
fn the_env_url_is_still_the_source_when_no_profile_is_in_effect() {
    // The restriction is about profile scope only.
    let dir = tempfile::tempdir().unwrap();
    let env = EnvLayer::default()
        .with_url("https://env.example.com")
        .with_api_key("k");
    let loaded = otl::config::load_from(&absent_default_source(&dir)).unwrap();
    let resolved = resolve_settings(&Overrides::default(), &env, &loaded).unwrap();
    assert_eq!(resolved.base_url(), "https://env.example.com");
}

/// A default (non-explicit) config location pointing at a file that does
/// not exist, as on a fresh machine.
fn absent_default_source(dir: &TempDir) -> ConfigSource {
    ConfigSource {
        path: Some(dir.path().join("config.toml")),
        explicit: false,
    }
}

#[test]
fn pure_env_path_works_with_no_config_file_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let env = EnvLayer::default()
        .with_url("https://env.example.com")
        .with_api_key("secret-key");
    let loaded = otl::config::load_from(&absent_default_source(&dir)).unwrap();
    let resolved = resolve_settings(&Overrides::default(), &env, &loaded).unwrap();
    assert_eq!(resolved.base_url(), "https://env.example.com");
    assert_eq!(resolved.profile(), None);
    assert_eq!(resolved.auth(), AuthMethod::ApiKey);
}

#[test]
fn missing_config_file_at_the_default_location_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let loaded = otl::config::load_from(&absent_default_source(&dir)).unwrap();
    assert!(loaded.file.profiles.is_empty());
    assert_eq!(loaded.path, None, "an absent file must not be reported");
}

#[test]
fn a_platform_without_a_config_directory_still_resolves_from_env() {
    // `directories` can fail to find a home directory (some CI sandboxes,
    // service accounts).
    let loaded = otl::config::load_from(&ConfigSource {
        path: None,
        explicit: false,
    })
    .unwrap();
    assert!(loaded.file.profiles.is_empty());
}

#[test]
fn locate_prefers_the_flag_then_the_env_var_then_the_default() {
    let flag = PathBuf::from("/flag/config.toml");
    let from_env = PathBuf::from("/env/config.toml");
    let env = EnvLayer::default().with_config_path(from_env.clone());
    let overrides = Overrides {
        config_path: Some(flag.clone()),
        ..Overrides::default()
    };
    let located = otl::config::locate(&overrides, &env);
    assert_eq!(located.path, Some(flag));
    assert!(located.explicit);

    let located = otl::config::locate(&Overrides::default(), &env);
    assert_eq!(located.path, Some(from_env));
    assert!(located.explicit);

    let located = otl::config::locate(&Overrides::default(), &EnvLayer::default());
    assert_eq!(located.path, otl::config::default_config_path());
    assert!(!located.explicit, "the default location is never explicit");
}

#[test]
fn an_empty_config_override_disables_the_config_file() {
    let env = EnvLayer::default().with_config_path(PathBuf::new());
    let located = otl::config::locate(&Overrides::default(), &env);
    assert_eq!(located.path, None);
    assert!(located.explicit);
    let loaded = otl::config::load_from(&located).unwrap();
    assert!(loaded.file.profiles.is_empty());
    assert_eq!(loaded.path, None);
}

#[test]
fn explicitly_named_config_file_must_exist() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope.toml");
    let error = otl::config::load_file(&overrides_for(&missing), &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("nope.toml"), "{message}");
    assert!(matches!(error, ConfigError::ConfigFileUnreadable { .. }));
}

#[test]
fn unknown_profile_is_a_readable_error_listing_the_known_ones() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("nope".to_string());
    let error = settings(&overrides, &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, ConfigError::UnknownProfile { .. }));
    assert!(message.contains("nope"), "{message}");
    assert!(message.contains("work"), "{message}");
    assert!(message.contains("personal"), "{message}");
    assert!(message.contains("config.toml"), "{message}");
    // The typed name is echoed; the file's `default_profile` value is not.
    let (_dir2, path2) = config_file("default_profile = \"LEAK-DEFAULT\"\n");
    let error = settings(&overrides_for(&path2), &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(matches!(
        error,
        ConfigError::UnknownProfile { name: None, .. }
    ));
    assert!(!message.contains("LEAK-DEFAULT"), "{message}");
    assert!(message.contains("default_profile"), "{message}");
}

#[test]
fn unknown_profile_with_no_config_file_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let overrides = Overrides {
        profile: Some("work".to_string()),
        ..Overrides::default()
    };
    let env = EnvLayer::default();
    let loaded = otl::config::load_from(&absent_default_source(&dir)).unwrap();
    let error = resolve_settings(&overrides, &env, &loaded).unwrap_err();
    assert!(matches!(error, ConfigError::UnknownProfile { .. }));
    let message = error.to_string();
    assert!(message.contains("work"), "{message}");
    assert!(
        message.contains("no user config file"),
        "an absent file must be stated as such: {message}"
    );
}

#[test]
fn malformed_toml_is_a_readable_error_naming_the_file_and_line() {
    let (_dir, path) = config_file("[profiles.work\nurl = 1\n");
    let error = otl::config::load_file(&overrides_for(&path), &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, ConfigError::MalformedConfigFile { .. }));
    assert!(message.contains("config.toml"), "{message}");
    assert!(message.contains("line 1"), "{message}");
}

#[test]
fn unknown_config_key_is_rejected_rather_than_ignored() {
    let (_dir, path) = config_file("[profiles.work]\nurls = \"https://x.example.com\"\n");
    let error = otl::config::load_file(&overrides_for(&path), &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, ConfigError::MalformedConfigFile { .. }));
    // Located by line with the schema restated, never quoting the file.
    assert!(message.contains("line 2"), "{message}");
    assert!(message.contains("unknown key"), "{message}");
    assert!(message.contains("default_profile"), "{message}");
    assert!(message.contains("`url`"), "{message}");
}

#[test]
fn a_profile_without_a_url_and_no_override_is_a_readable_error() {
    let (_dir, path) = config_file("[profiles.work]\nauth = \"api-key\"\n");
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let error = settings(&overrides, &EnvLayer::default()).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, ConfigError::MissingUrl { .. }));
    assert!(message.contains("work"), "{message}");
    // OUTLINE_URL would resolve, then fail to bind at the credential gate.
    assert!(
        !message.contains("OUTLINE_URL"),
        "recommends a fix that cannot work: {message}"
    );
    assert!(message.contains("url ="), "{message}");
    assert!(message.contains("--url"), "{message}");
}

#[test]
fn missing_url_error_still_names_the_environment_variable() {
    let error = ConfigError::MissingUrl { profile: None };
    assert!(error.to_string().contains("OUTLINE_URL"));
}

#[test]
fn oauth_profile_reports_that_only_api_keys_are_wired_up() {
    let (_dir, path) =
        config_file("[profiles.work]\nurl = \"https://w.example.com\"\nauth = \"oauth\"\n");
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let resolved = settings(&overrides, &EnvLayer::default()).unwrap();
    let env = EnvLayer::default()
        .with_api_key("k")
        .with_profile_api_key("work", "work-key");
    let error = release(&env, &resolved).unwrap_err();
    assert!(matches!(error, ConfigError::UnsupportedAuthMethod { .. }));
    let message = error.to_string();
    assert!(message.contains("work"), "{message}");
    assert!(message.contains("api-key"), "{message}");
}

#[test]
fn api_key_comes_from_the_environment_not_the_config_file() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());
    let env = EnvLayer::default().with_profile_api_key("work", "work-key");
    let resolved = settings(&overrides, &env).unwrap();
    let config = Config::from_parts(&resolved, release(&env, &resolved).unwrap());
    assert_eq!(config.base_url, "https://work.example.com");
    assert_eq!(config.api_key, "work-key");
}

#[test]
fn missing_api_key_is_reported_before_any_request() {
    let dir = tempfile::tempdir().unwrap();
    let env = EnvLayer::default().with_url("https://x.example.com");
    let resolved = settings_from_env(&dir, &env);
    let error = release(&env, &resolved).unwrap_err();
    assert!(matches!(error, ConfigError::MissingApiKey));
    assert!(error.to_string().contains("OUTLINE_API_KEY"));
}

#[test]
fn default_config_path_is_absolute_and_platform_resolved() {
    // Only the shape is asserted, so it holds on every platform.
    let path = otl::config::default_config_path().expect("no config directory on this platform");
    assert!(path.is_absolute(), "{}", path.display());
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some("config.toml")
    );
    let dir = otl::config::config_dir().expect("no config directory");
    assert_eq!(path.parent(), Some(dir.as_path()));
    assert_ne!(otl::config::CREDENTIALS_FILE_NAME, "config.toml");
}

#[test]
fn an_oversized_config_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let filler = "# padding padding padding padding padding padding\n".repeat(30_000);
    std::fs::write(&path, filler).unwrap();
    let error = otl::config::load_file(&overrides_for(&path), &EnvLayer::default()).unwrap_err();
    assert!(matches!(error, ConfigError::ConfigFileUnreadable { .. }));
    assert!(error.to_string().contains("too large"), "{error}");
}

#[test]
fn empty_profile_name_is_rejected() {
    let (_dir, path) = config_file("[profiles.\"\"]\nurl = \"https://x.example.com\"\n");
    let error = otl::config::load_file(&overrides_for(&path), &EnvLayer::default()).unwrap_err();
    assert!(matches!(error, ConfigError::MalformedConfigFile { .. }));
}

#[test]
fn blank_env_values_are_treated_as_unset() {
    // An exported-but-empty variable must not shadow the config file.
    let (_dir, path) = config_file(TWO_PROFILES);
    let env = EnvLayer::from_values(Some("  "), Some(""), Some(""), None);
    let resolved = settings(&overrides_for(&path), &env).unwrap();
    assert_eq!(resolved.base_url(), "https://personal.example.com");
}

#[test]
fn an_empty_config_file_yields_no_profiles() {
    let (_dir, path) = config_file("");
    let loaded = otl::config::load_file(&overrides_for(&path), &EnvLayer::default()).unwrap();
    assert!(loaded.file.profiles.is_empty());
    assert_eq!(loaded.file.default_profile, None);
}

#[test]
fn the_url_key_itself_resolves_flag_over_env_over_file() {
    let (_dir, path) = config_file(TWO_PROFILES);
    let mut overrides = overrides_for(&path);
    overrides.profile = Some("work".to_string());

    // File only.
    let file_only = settings(&overrides, &EnvLayer::default()).unwrap();
    assert_eq!(file_only.base_url(), "https://work.example.com");
    assert_eq!(file_only.url_source(), UrlSource::Profile);

    // Env over file, with the source recorded for the credential gate.
    let env = EnvLayer::default().with_url("https://env.example.com");
    let env_over_file = settings(&overrides, &env).unwrap();
    assert_eq!(env_over_file.base_url(), "https://env.example.com");
    assert_eq!(env_over_file.url_source(), UrlSource::Env);

    // Flag over env over file.
    overrides.url = Some("https://flag.example.com".to_string());
    let flag_over_all = settings(&overrides, &env).unwrap();
    assert_eq!(flag_over_all.base_url(), "https://flag.example.com");
    assert_eq!(flag_over_all.url_source(), UrlSource::Flag);
}
