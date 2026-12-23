//! Non-panicking stdout/stderr writes.
//!
//! `println!`/`eprintln!` panic when a write fails, so a closed pipe
//! (`otl ... | head -1`) would exit 101. Every user-visible write goes
//! through this module, and a broken pipe is normal completion: quiet,
//! exit code 0.

use std::io::{self, ErrorKind, Write};

use anyhow::anyhow;

use crate::exit::CliError;

/// Write one line of DATA to stdout.
///
/// - broken pipe: `Ok(())` - the consumer stopped reading; exit quietly.
/// - any other write failure: a generic failure (exit code 1).
pub fn write_data_line(text: &str) -> Result<(), CliError> {
    write_stdout(|handle| writeln!(handle, "{text}"))
}

/// Write DATA to stdout verbatim (no trailing newline added).
///
/// Same failure contract as [`write_data_line`]: for multi-line payloads
/// that already carry their own line endings, such as `otl api list`.
pub fn write_data(text: &str) -> Result<(), CliError> {
    write_stdout(|handle| handle.write_all(text.as_bytes()))
}

/// Run one write against a locked stdout and classify its outcome.
fn write_stdout(
    write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) -> Result<(), CliError> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match write(&mut handle).and_then(|()| handle.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(CliError::failure(anyhow!(
            "failed writing to stdout: {}",
            error.kind()
        ))),
    }
}

/// Write one line of DIAGNOSTICS to stderr, ignoring any write failure.
///
/// If stderr is closed there is nowhere left to report that. Every
/// diagnostic passes through [`scrub_terminal_controls`].
pub fn write_diagnostic_line(text: &str) {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    let _ = writeln!(handle, "{}", scrub_terminal_controls(text));
    let _ = handle.flush();
}

/// Remove everything a terminal would execute, keeping newlines.
///
/// Diagnostics interpolate values from servers, files and config, and bytes
/// such as `ESC ] 52` (set clipboard) are commands to a terminal. Scrubbing
/// at the sink covers every message.
///
/// Newlines survive because a diagnostic may span lines; a value that must
/// stay on one line also goes through [`crate::text::quote`] at its call
/// site. Every other [`crate::text::hazard`] is removed, without a marker
/// since diagnostics are prose. `Joiner` is dropped too: a diagnostic quotes
/// names, and two names that render alike must not differ underneath.
pub fn scrub_terminal_controls(text: &str) -> String {
    use crate::text::Hazard;

    text.chars()
        .filter_map(|c| match crate::text::hazard(c) {
            None => Some(c),
            Some(Hazard::Control) if c == '\n' => Some(c),
            Some(Hazard::Control) => Some(' '),
            Some(Hazard::BidiFormat | Hazard::Invisible | Hazard::Joiner) => None,
        })
        .collect()
}

/// [`scrub_terminal_controls`], and then force the result onto one line.
///
/// For renderings built as a list of lines, such as `otl doctor` and
/// `otl auth`: a value carrying a newline must not pose as another entry.
pub fn scrub_to_one_line(text: &str) -> String {
    scrub_terminal_controls(text).replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_scrubbing_folds_a_forged_entry_back_into_its_line() {
        // A profile name carrying a newline would otherwise read as a second
        // entry in whatever list it was interpolated into.
        let folded = scrub_to_one_line("profile: real\nmethod: forged");
        assert!(!folded.contains('\n'), "{folded:?}");
        assert!(folded.starts_with("profile: real"), "{folded:?}");
        // A bidi override is dropped and a control becomes a space.
        assert_eq!(scrub_to_one_line("a\u{202e}b\u{1b}c"), "ab c");
    }

    #[test]
    fn scrubbing_removes_terminal_control_sequences() {
        // OSC 52 sets the system clipboard; a diagnostic must not be able to.
        let scrubbed = scrub_terminal_controls("a\u{1b}]52;c;cGF5bG9hZA==\u{7}b");
        assert!(!scrubbed.contains('\u{1b}'), "{scrubbed:?}");
        assert!(!scrubbed.contains('\u{7}'), "{scrubbed:?}");
        assert!(scrubbed.starts_with('a') && scrubbed.ends_with('b'));
    }

    #[test]
    fn scrubbing_keeps_newlines_so_multi_line_diagnostics_survive() {
        assert_eq!(
            scrub_terminal_controls("summary:\n  a: reason\n  b: reason"),
            "summary:\n  a: reason\n  b: reason"
        );
    }

    #[test]
    fn scrubbing_removes_carriage_returns_and_other_controls() {
        // `\r` alone would let a message overwrite the line before it.
        assert_eq!(scrub_terminal_controls("a\rb\tc\u{0}d"), "a b c d");
    }

    #[test]
    fn scrubbing_removes_reordering_format_characters() {
        assert_eq!(scrub_terminal_controls("report-\u{202e}fdp"), "report-fdp");
    }

    #[test]
    fn scrubbing_leaves_ordinary_text_alone() {
        for text in [
            "warning: something happened",
            "\u{4e2d}\u{6587}\u{8bca}\u{65ad}",
            "path/to/file.md",
            "",
        ] {
            assert_eq!(scrub_terminal_controls(text), text);
        }
    }
}
