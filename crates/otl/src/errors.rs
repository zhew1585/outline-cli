//! Outline-flavoured mapping from engine errors to exit codes and
//! human-readable messages.
//!
//! Every message is composed only from engine error Displays and fields,
//! which are credential-free (see `engine::error`). Never interpolate raw
//! URLs, tokens, or unsanitized server text here.

use engine::fetch::FetchError;
use engine::{CredentialFault, EngineError};

use crate::config::ENV_API_KEY;
use crate::exit::{CliError, ExitCode};

/// Hint appended to server errors (HTTP 5xx).
const SERVER_RETRY_HINT: &str =
    "The server failed to process the request; it may help to retry later.";
/// Advice for a request that could not even be assembled locally. The
/// offending value is never echoed - it is the credential itself.
const INVALID_REQUEST_HINT: &str = "This usually means the API key contains characters that are \
     not allowed in an HTTP header (for example a trailing newline). \
     Re-copy the key without surrounding whitespace.";
/// Hint appended when rate-limit retries are exhausted.
const RATE_LIMIT_HINT: &str =
    "Wait for the rate limit to reset and retry, or fetch fewer items per run.";
/// Hint appended to network/transport failures.
const NETWORK_RETRY_HINT: &str =
    "Check your network connection and the OUTLINE_URL host, then retry.";
/// Advice for the ways an anonymous download can fail. None of it mentions
/// the API key or the instance URL: neither is involved.
struct FetchHints {
    network: &'static str,
    auth: &'static str,
    not_found: &'static str,
    server: &'static str,
    rate_limit: &'static str,
}

/// Hints for fetching an OpenAPI document.
const SPEC_HINTS: FetchHints = FetchHints {
    network:
        "Check your network connection and that the spec source above is reachable, then retry. \
     `otl` keeps working on the spec built into the binary meanwhile.",
    auth: "The spec source requires authentication. `otl spec sync` fetches the document \
     anonymously and never sends your API key to a spec host; point --url at a \
     publicly readable copy, or pass --spec with a local file.",
    not_found: "Check the --url value, or pass --spec with a local copy of the document.",
    server: "The spec source failed to serve the document; it may help to retry later.",
    rate_limit: "Wait for the spec source's rate limit to reset and run `otl spec sync` again.",
};

/// Hints for fetching a release of `otl`.
const RELEASE_HINTS: FetchHints = FetchHints {
    network: "Check your network connection, then run `otl update` again.",
    auth: "The release host refused an anonymous download; it may help to retry later.",
    not_found: "The release may still be publishing; retry later.",
    server: "The release host failed to serve the file; it may help to retry later.",
    rate_limit: "Wait for the release host's rate limit to reset and run `otl update` again.",
};

/// Map an engine error to a `CliError` with a documented exit code and a
/// polished stderr message.
pub fn map_engine_error(error: EngineError) -> CliError {
    map_engine_error_with_hint(error, None)
}

/// Same as [`map_engine_error`], plus a caller-supplied actionable hint.
/// The hint must be authored text, never server- or user-supplied.
pub fn map_engine_error_with_hint(error: EngineError, hint: Option<&str>) -> CliError {
    let (code, message) = classify(&error);
    let message = match hint {
        Some(hint) => format!("{message}; {hint}"),
        None => message,
    };
    CliError::new(code, anyhow::Error::new(error).context(message))
}

/// The exit code an engine error produces, without consuming it. Used by
/// `otl doctor`; it reads the same [`classify`] table as
/// [`map_engine_error`].
pub fn engine_exit_code(error: &EngineError) -> ExitCode {
    classify(error).0
}

/// Whether the request left this machine and a response came back.
///
/// `otl doctor` reports this as `reachable`. It cannot be read off the exit
/// code: `ExitCode::Failure` covers both `ClientBuild` (nothing sent) and
/// `InvalidResponse` (sent). The match is exhaustive so a new variant has to
/// answer the question.
pub fn server_answered(error: &EngineError) -> bool {
    match error {
        // These are all readings OF a response, so there was one.
        EngineError::Api { .. }
        | EngineError::RateLimited { .. }
        | EngineError::InvalidResponse { .. }
        | EngineError::UnexpectedResponse { .. }
        | EngineError::Pagination { .. }
        | EngineError::InvalidPaginationSpec { .. } => true,
        // The request may have arrived, but no reply came back.
        EngineError::Transport { .. } => false,
        // Never left this machine: refused by local validation, by the
        // credential source, or by the client builder.
        EngineError::Credential(_)
        | EngineError::InvalidBaseUrl { .. }
        | EngineError::InvalidRequest { .. }
        | EngineError::ClientBuild(_)
        | EngineError::UnknownParam { .. }
        | EngineError::MissingParam { .. }
        | EngineError::ComplexParam { .. }
        | EngineError::InvalidParamValue { .. }
        | EngineError::InexactNumber { .. }
        | EngineError::UnionBody { .. }
        | EngineError::UnsupportedBodyType { .. }
        | EngineError::InvalidRequestBody { .. } => false,
    }
}

/// Pick the exit code and compose the top-level message for an engine error.
fn classify(error: &EngineError) -> (ExitCode, String) {
    match error {
        // The credential source composed its own actionable message; only
        // the exit class is decided here.
        EngineError::Credential(inner) => (
            match inner.fault {
                CredentialFault::Unavailable => ExitCode::Usage,
                CredentialFault::ReauthRequired => ExitCode::Auth,
            },
            inner.message.clone(),
        ),
        EngineError::InvalidBaseUrl { .. } => (ExitCode::Usage, error.to_string()),
        // Nothing was sent, so this is a configuration problem, not a
        // network one: no retry hint, and exit code 2.
        EngineError::InvalidRequest { .. } => {
            (ExitCode::Usage, format!("{error}.\n{INVALID_REQUEST_HINT}"))
        }
        EngineError::Transport { .. } => (
            ExitCode::Network,
            format!("network error: {error}.\n{NETWORK_RETRY_HINT}"),
        ),
        EngineError::Api {
            status,
            code,
            message,
        } => classify_api(*status, code.as_deref(), message),
        other => classify_local(other),
    }
}

/// Classify the errors whose class does not depend on a server response.
///
/// The arms are listed one by one so a new engine variant fails to compile
/// here rather than inherit a class.
fn classify_local(error: &EngineError) -> (ExitCode, String) {
    match error {
        // Rejected by local validation before anything was sent.
        EngineError::UnknownParam { .. }
        | EngineError::MissingParam { .. }
        | EngineError::ComplexParam { .. }
        | EngineError::InvalidParamValue { .. }
        | EngineError::InexactNumber { .. }
        | EngineError::UnionBody { .. }
        | EngineError::UnsupportedBodyType { .. }
        | EngineError::InvalidRequestBody { .. } => (ExitCode::Usage, error.to_string()),
        EngineError::RateLimited { .. } => (
            ExitCode::RateLimited,
            format!("{error}.\n{RATE_LIMIT_HINT}"),
        ),
        // A broken pagination contract is an untrustworthy result, never a
        // partial success.
        EngineError::Pagination { .. }
        | EngineError::InvalidPaginationSpec { .. }
        | EngineError::ClientBuild(_)
        | EngineError::InvalidResponse { .. }
        | EngineError::UnexpectedResponse { .. } => (ExitCode::Failure, error.to_string()),
        // Handled by `classify`.
        EngineError::Credential(_)
        | EngineError::InvalidBaseUrl { .. }
        | EngineError::InvalidRequest { .. }
        | EngineError::Transport { .. }
        | EngineError::Api { .. } => (ExitCode::Failure, error.to_string()),
    }
}

/// Map a document-fetch error to a `CliError`.
///
/// Exit codes match [`map_engine_error`]; the hints differ because a spec
/// host is reached anonymously and has nothing to do with the API key or
/// `OUTLINE_URL`.
pub fn map_fetch_error(error: FetchError) -> CliError {
    map_anonymous_fetch(error, &SPEC_HINTS)
}

/// [`map_fetch_error`] for a release download: the same exit codes, with
/// advice about `otl update`.
pub fn map_release_error(error: FetchError) -> CliError {
    map_anonymous_fetch(error, &RELEASE_HINTS)
}

fn map_anonymous_fetch(error: FetchError, hints: &FetchHints) -> CliError {
    let (code, message) = classify_fetch(&error, hints);
    CliError::new(code, anyhow::Error::new(error).context(message))
}

/// Pick the exit code and message for a document-fetch error.
fn classify_fetch(error: &FetchError, hints: &FetchHints) -> (ExitCode, String) {
    match error {
        // Nothing was sent: the URL never passed local checks.
        FetchError::InvalidUrl { .. } => (ExitCode::Usage, error.to_string()),
        FetchError::ClientBuild(_) => (ExitCode::Failure, error.to_string()),
        FetchError::Transport { .. } => (ExitCode::Network, format!("{error}.\n{}", hints.network)),
        FetchError::Status { status, .. } => classify_fetch_status(*status, error, hints),
        FetchError::RateLimited { .. } => (
            ExitCode::RateLimited,
            format!("{error}.\n{}", hints.rate_limit),
        ),
        FetchError::Unusable { .. } => (ExitCode::Failure, error.to_string()),
    }
}

/// Class of a non-success status from a document host.
fn classify_fetch_status(
    status: u16,
    error: &FetchError,
    hints: &FetchHints,
) -> (ExitCode, String) {
    let (exit, hint) = match status {
        401 | 403 => (ExitCode::Auth, Some(hints.auth)),
        404 => (ExitCode::NotFound, Some(hints.not_found)),
        400..=499 => (ExitCode::ApiRequest, None),
        500..=599 => (ExitCode::Server, Some(hints.server)),
        _ => (ExitCode::Failure, None),
    };
    let suffix = hint.map(|hint| format!("\n{hint}")).unwrap_or_default();
    (exit, format!("{error}{suffix}"))
}

/// Map an API error envelope (status + code + message) to its class.
fn classify_api(status: u16, code: Option<&str>, message: &str) -> (ExitCode, String) {
    let auth_hint = || format!("Check that {ENV_API_KEY} holds a valid API key for this instance.");
    let (exit, label, hint) = match status {
        401 => (ExitCode::Auth, "authentication failed", Some(auth_hint())),
        403 => (ExitCode::Auth, "permission denied", None),
        404 => (ExitCode::NotFound, "not found", None),
        400..=499 => (ExitCode::ApiRequest, "request rejected", None),
        500..=599 => (
            ExitCode::Server,
            "server error",
            Some(SERVER_RETRY_HINT.to_string()),
        ),
        _ => (ExitCode::Failure, "unexpected HTTP status", None),
    };
    let code_suffix = match code {
        // Skip the suffix when it would only repeat the message.
        Some(code) if code != message => format!(" [{code}]"),
        _ => String::new(),
    };
    let hint_suffix = hint.map(|hint| format!("\n{hint}")).unwrap_or_default();
    let text = format!("{label} (HTTP {status}): {message}{code_suffix}{hint_suffix}");
    (exit, text)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn api(status: u16, code: Option<&str>, message: &str) -> EngineError {
        EngineError::Api {
            status,
            code: code.map(str::to_string),
            message: message.to_string(),
        }
    }

    #[test]
    fn a_request_that_never_left_is_not_an_answer() {
        // Sent, and answered.
        assert!(server_answered(&api(401, None, "nope")));
        assert!(server_answered(&EngineError::RateLimited {
            origin: "https://docs.example.com".to_string(),
            retries: 3,
        }));
        // Never sent.
        assert!(!server_answered(&EngineError::InvalidRequest {
            reason: "a header value contains characters that are not valid in HTTP".to_string(),
        }));
        assert!(!server_answered(&EngineError::InvalidBaseUrl {
            reason: "no host".to_string(),
        }));
        assert!(!server_answered(&EngineError::MissingParam {
            operation: "auth.info".to_string(),
            name: "id".to_string(),
            ty: engine::ir::ParamType::String,
        }));
        let unsent = EngineError::InvalidRequest {
            reason: "bad header".to_string(),
        };
        assert_eq!(engine_exit_code(&unsent), ExitCode::Usage);
        assert_eq!(
            engine_exit_code(&EngineError::UnknownParam {
                operation: "auth.info".to_string(),
                name: "x".to_string(),
                valid: "none".to_string(),
            }),
            ExitCode::Usage
        );
    }

    #[test]
    fn maps_401_to_auth_with_key_hint() {
        let mapped = map_engine_error(api(401, Some("authentication_required"), "bad token"));
        assert_eq!(mapped.code, ExitCode::Auth);
        let text = mapped.to_string();
        assert!(text.contains("authentication failed (HTTP 401): bad token"));
        assert!(text.contains(ENV_API_KEY), "hint missing: {text}");
    }

    #[test]
    fn maps_403_to_auth_without_key_hint() {
        let mapped = map_engine_error(api(403, None, "forbidden"));
        assert_eq!(mapped.code, ExitCode::Auth);
        assert!(mapped.to_string().contains("permission denied (HTTP 403)"));
    }

    #[test]
    fn maps_404_to_not_found() {
        let mapped = map_engine_error(api(404, Some("not_found"), "document not found"));
        assert_eq!(mapped.code, ExitCode::NotFound);
        let text = mapped.to_string();
        assert!(text.contains("not found (HTTP 404): document not found [not_found]"));
    }

    #[test]
    fn maps_other_4xx_to_api_request() {
        let mapped = map_engine_error(api(400, Some("validation_error"), "id: Invalid uuid"));
        assert_eq!(mapped.code, ExitCode::ApiRequest);
        assert!(mapped.to_string().contains("[validation_error]"));
    }

    #[test]
    fn maps_5xx_to_server_with_retry_hint() {
        let mapped = map_engine_error(api(503, None, "unavailable"));
        assert_eq!(mapped.code, ExitCode::Server);
        let text = mapped.to_string();
        assert!(text.contains("server error (HTTP 503)"));
        assert!(text.contains("retry"), "retry hint missing: {text}");
    }

    #[test]
    fn skips_code_suffix_when_it_repeats_the_message() {
        // When the envelope has `error` but no `message`, the engine uses
        // the code as the message; do not print it twice.
        let mapped = map_engine_error(api(404, Some("not_found"), "not_found"));
        assert!(!mapped.to_string().contains("[not_found]"));
    }

    #[test]
    fn maps_invalid_request_to_usage_without_retry_hint() {
        let mapped = map_engine_error(EngineError::InvalidRequest {
            reason: "a header value contains characters that are not valid in HTTP".to_string(),
        });
        assert_eq!(mapped.code, ExitCode::Usage);
        let text = mapped.to_string();
        assert!(
            !text.contains("retry"),
            "retry hint on a local error: {text}"
        );
        assert!(text.contains("HTTP header"), "hint missing: {text}");
    }

    #[test]
    fn maps_invalid_base_url_to_usage() {
        let mapped = map_engine_error(EngineError::InvalidBaseUrl {
            reason: "no host".to_string(),
        });
        assert_eq!(mapped.code, ExitCode::Usage);
    }
}
