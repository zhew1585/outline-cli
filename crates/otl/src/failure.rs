//! How a terminating error reaches the caller, on stderr.
//!
//! The table state prints a prose line. `--json` prints an object instead:
//!
//! ```json
//! { "error": { "exit_code": 2, "code": "usage", "message": "..." } }
//! ```
//!
//! `code` is `ExitCode::name`. clap's own usage errors exit before this
//! runs, so they stay prose in both states.

use serde_json::json;

use crate::exit::CliError;
use crate::render::{self, OutputMode};
use crate::stdio;

/// Write a terminating error to stderr in the resolved output state.
pub fn report(error: &CliError, mode: OutputMode) {
    stdio::write_diagnostic_line(&rendered(error, mode));
}

/// The exact bytes [`report`] writes.
///
/// The JSON form is scrubbed, since `message` carries text from servers,
/// files and config. Scrubbing in the JSON renderer, before escaping, keeps
/// a hazard from riding out inside a `\u` escape.
pub fn rendered(error: &CliError, mode: OutputMode) -> String {
    match mode {
        OutputMode::Table => format!("error: {error}"),
        OutputMode::Json => {
            let payload = json!({
                "error": {
                    "exit_code": error.code as u8,
                    "code": error.code.name(),
                    "message": error.to_string(),
                }
            });
            // A failure to render the report must not replace the real exit
            // code with a panic, so the prose form is the fallback.
            render::render_json_scrubbed(&payload).unwrap_or_else(|_| format!("error: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::exit::ExitCode;
    use serde_json::Value;

    fn usage() -> CliError {
        CliError::usage(anyhow::anyhow!("OUTLINE_URL is not set."))
    }

    #[test]
    fn the_human_state_is_the_prose_line_it_has_always_been() {
        assert_eq!(
            rendered(&usage(), OutputMode::Table),
            "error: OUTLINE_URL is not set."
        );
    }

    #[test]
    fn the_json_state_carries_the_code_by_number_and_by_name() {
        let value: Value =
            serde_json::from_str(&rendered(&usage(), OutputMode::Json)).expect("json");
        assert_eq!(value["error"]["exit_code"], 2);
        assert_eq!(value["error"]["code"], "usage");
        assert_eq!(value["error"]["message"], "OUTLINE_URL is not set.");
    }

    #[test]
    fn a_partial_failure_says_so_rather_than_reading_as_a_failure() {
        let error = CliError::partial(anyhow::anyhow!("3 of 40 documents were not written"));
        let value: Value = serde_json::from_str(&rendered(&error, OutputMode::Json)).expect("json");
        assert_eq!(value["error"]["exit_code"], 9);
        assert_eq!(value["error"]["code"], "partial");
    }

    #[test]
    fn every_code_has_a_name_and_no_two_share_one() {
        let codes = [
            ExitCode::Success,
            ExitCode::Failure,
            ExitCode::Usage,
            ExitCode::ApiRequest,
            ExitCode::Auth,
            ExitCode::NotFound,
            ExitCode::Server,
            ExitCode::RateLimited,
            ExitCode::Network,
            ExitCode::Partial,
        ];
        let mut names: Vec<&str> = codes.iter().map(|code| code.name()).collect();
        assert!(names.iter().all(|name| !name.is_empty()));
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len(), "two exit codes share a name");
    }

    /// The scrub happens before JSON escaping, so no `\u` escape survives.
    #[test]
    fn a_hostile_message_is_scrubbed_rather_than_escaped_into_the_output() {
        let error = CliError::failure(anyhow::anyhow!("bad \u{1b}]52;c;cGF5bG9hZA==\u{7} value"));
        let text = rendered(&error, OutputMode::Json);
        assert!(!text.contains("\\u001b"), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
        let value: Value = serde_json::from_str(&text).expect("json");
        let message = value["error"]["message"].as_str().expect("message");
        assert!(message.contains("bad"), "{message}");
        assert!(message.contains("value"), "{message}");
    }
}
