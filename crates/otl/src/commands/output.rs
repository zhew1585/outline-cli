//! Output helpers for the stable commands.
//!
//! A server payload is printed verbatim so it round-trips byte for byte. An
//! object `otl` built is scrubbed, because it interpolates foreign text such
//! as an id from the command line. Each call site names which kind it has,
//! and `tests/authored_json.rs` registers the two `render` calls here.

use anyhow::anyhow;
use serde_json::Value;

use crate::exit::CliError;
use crate::render::{self, OutputMode};
use crate::stdio;

/// Emit a payload that came from the server, verbatim.
pub fn emit_server(value: &Value, mode: OutputMode) -> Result<(), CliError> {
    let rendered = render::render(value, mode, &[])
        .map_err(|error| CliError::failure(anyhow!("failed to render response: {error}")))?;
    stdio::write_data_line(&rendered)
}

/// Emit an object this CLI built, as JSON with every string scrubbed, in
/// every output mode.
pub fn emit_authored(value: &Value, mode: OutputMode) -> Result<(), CliError> {
    let _ = mode;
    stdio::write_data_line(&authored(value)?)
}

/// The exact bytes [`emit_authored`] writes, so a test can ask about them.
fn authored(value: &Value) -> Result<String, CliError> {
    render::render_json_scrubbed(value)
        .map_err(|error| CliError::failure(anyhow!("failed to render response: {error}")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Whatever a caller interpolates into an authored object reaches the
    /// terminal inert.
    #[test]
    fn an_authored_object_reaches_the_terminal_inert() {
        let hostile = "id\u{1b}]52;c;x\u{7}\u{202e}\u{200f}\u{00ad}";
        let rendered = authored(&serde_json::json!({
            "id": hostile,
            "signedUrl": "https://storage.example/private/file?signature=secret",
        }))
        .expect("renders");
        for hazard in ['\u{1b}', '\u{7}', '\u{202e}', '\u{200f}', '\u{00ad}'] {
            assert!(
                !rendered.contains(hazard),
                "{hazard:?} survived: {rendered}"
            );
        }
        // Still a usable document, and the safe parts are untouched.
        assert!(rendered.contains("signature=secret"), "{rendered}");
        assert!(rendered.contains("\"id\""), "{rendered}");
    }

    /// A server payload is printed verbatim, so it round-trips.
    #[test]
    fn a_server_payload_is_not_rewritten() {
        let value = serde_json::json!({ "text": "a\u{202e}b" });
        let rendered = render::render(&value, OutputMode::Json, &[]).expect("renders");
        assert!(
            rendered.contains('\u{202e}'),
            "the verbatim emitter rewrote a server payload: {rendered}"
        );
    }
}
