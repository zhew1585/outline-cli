//! What the first positional of `otl api` means.
//!
//! `otl api` takes an operation name, and two words in that namespace are
//! reserved: `list` and `describe`. They are words rather than clap
//! subcommands because a required positional plus subcommands needs extra
//! clap settings to parse, and a subcommand would collide the same way.
//!
//! A synced spec can still declare an operation by a reserved name. The
//! reserved word wins, and [`warn_if_shadowed`] says so on stderr.

use anyhow::anyhow;
use clap::Command;
use engine::OpSpec;

use super::{describe, list, ApiArgs, DESCRIBE_OPERATION, LIST_OPERATION};
use crate::exit::CliError;
use crate::ops;
use crate::render::OutputMode;
use crate::stdio;

/// Name of the `api` subcommand inside the root clap command.
const API_SUBCOMMAND: &str = "api";

/// What is left to do after the local paths have had their turn.
pub(super) enum Next {
    /// Handled here, locally; nothing was sent and nothing remains.
    Done,
    /// A real operation the caller wants called.
    Call(&'static OpSpec),
}

/// Resolve one invocation of `otl api` to either a local answer or an
/// operation to call.
///
/// Tests assert the order: `--help` is answered before the operation is
/// looked up, and every local path returns before [`crate::auth::client`]
/// would be built.
pub(super) fn dispatch(
    cmd: &ApiArgs,
    mode: OutputMode,
    root: fn() -> Command,
) -> Result<Next, CliError> {
    let Some(operation) = cmd.operation.as_deref() else {
        // Only possible with `--help`, per `required_unless_present`.
        return print_command_help(root).map(|()| Next::Done);
    };
    if cmd.help {
        return help_for(cmd, operation, mode, root).map(|()| Next::Done);
    }
    match operation {
        LIST_OPERATION => {
            warn_if_shadowed(operation);
            let invocation = format!("otl api {LIST_OPERATION}");
            reject_request_flags(cmd, &invocation)?;
            reject_extra_arguments(cmd, &invocation, 0)?;
            list::run(mode).map(|()| Next::Done)
        }
        DESCRIBE_OPERATION => {
            warn_if_shadowed(operation);
            let invocation = format!("otl api {DESCRIBE_OPERATION}");
            reject_request_flags(cmd, &invocation)?;
            reject_extra_arguments(cmd, &invocation, 1)?;
            describe::run(find(subject(cmd)?)?, mode).map(|()| Next::Done)
        }
        _ => find(operation).map(Next::Call),
    }
}

/// Answer `--help`.
///
/// A named operation gets the same output as `otl api describe <operation>`,
/// with the same argument checks; a reserved word gets the command's own
/// help. An unknown operation is an error, not the generic help.
fn help_for(
    cmd: &ApiArgs,
    operation: &str,
    mode: OutputMode,
    root: fn() -> Command,
) -> Result<(), CliError> {
    if operation == LIST_OPERATION || operation == DESCRIBE_OPERATION {
        return print_command_help(root);
    }
    // Name first, unlike `describe`: here the name is already fixed, so a
    // typo is the more useful error than a stray argument.
    let op = find(operation)?;
    let invocation = format!("otl api {} --help", crate::text::quote(operation));
    reject_request_flags(cmd, &invocation)?;
    reject_extra_arguments(cmd, &invocation, 0)?;
    describe::run(op, mode)
}

/// Render `otl api --help` from the real command tree.
///
/// [`Command::build`] propagates the global flags into the subcommand, so
/// the text matches clap's own help.
fn print_command_help(root: fn() -> Command) -> Result<(), CliError> {
    let mut command = root();
    command.build();
    let rendered = command
        .find_subcommand_mut(API_SUBCOMMAND)
        .map(Command::render_long_help)
        .ok_or_else(|| {
            CliError::failure(anyhow!(
                "internal error: no `{API_SUBCOMMAND}` subcommand to describe"
            ))
        })?;
    stdio::write_data(&rendered.to_string())
}

/// The operation `otl api describe <operation>` is about.
fn subject(cmd: &ApiArgs) -> Result<&str, CliError> {
    cmd.args.first().map(String::as_str).ok_or_else(|| {
        CliError::usage(anyhow!(
            "`otl api {DESCRIBE_OPERATION}` needs an operation to describe, \
             e.g. `otl api {DESCRIBE_OPERATION} documents.info` \
             (run `otl api {LIST_OPERATION}` to see all operations)"
        ))
    })
}

/// Look up an operation in the effective table.
///
/// The error never suggests the closest match, since a near-miss is a
/// request sent somewhere the caller did not intend.
fn find(operation: &str) -> Result<&'static OpSpec, CliError> {
    ops::find(operation).ok_or_else(|| {
        CliError::usage(anyhow!(
            "unknown API operation {operation:?}; operation names follow the \
             `resource.method` form, e.g. `documents.info` (run `otl api \
             {LIST_OPERATION}` to see all operations, or `otl api \
             {DESCRIBE_OPERATION} <operation>` for one operation's parameters)"
        ))
    })
}

/// Say so when the effective spec declares an operation by a reserved name.
fn warn_if_shadowed(word: &str) {
    if ops::find(word).is_none() {
        return;
    }
    stdio::write_diagnostic_line(&format!(
        "warning: the effective spec declares an operation named {word:?}, and \
         `otl api {word}` cannot call it: that word is reserved for this CLI's \
         own discovery command"
    ));
}

/// Refuse the request-shaping flags on a local path, which sends no
/// request.
///
/// `invocation` is what the user typed, including `--help` on that path.
fn reject_request_flags(cmd: &ApiArgs, invocation: &str) -> Result<(), CliError> {
    let named = cmd.body.is_some() || cmd.show_server_message || cmd.no_validate;
    if !named && cmd.limit.is_none() {
        return Ok(());
    }
    Err(CliError::usage(anyhow!(
        "`{invocation}` sends no request, so it takes no request flags \
         (--body, --show-server-message, --no-validate, --limit)"
    )))
}

/// Refuse more positionals than a local path can mean.
fn reject_extra_arguments(cmd: &ApiArgs, invocation: &str, allowed: usize) -> Result<(), CliError> {
    if cmd.args.len() <= allowed {
        return Ok(());
    }
    let expected = match allowed {
        0 => "no further arguments".to_string(),
        _ => format!("exactly {allowed} further argument"),
    };
    Err(CliError::usage(anyhow!(
        "`{invocation}` takes {expected}, and {} were given",
        cmd.args.len()
    )))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Neither reserved word can shadow a built-in operation, since every
    /// one is `resource.method`. A synced table relies on
    /// [`warn_if_shadowed`].
    #[test]
    fn api_reserved_words_name_no_built_in_operation() {
        for word in [LIST_OPERATION, DESCRIBE_OPERATION] {
            assert!(
                ops::find(word).is_none(),
                "the built-in table declares {word:?}, which `otl api {word}` cannot reach"
            );
        }
        let table = ops::table();
        assert!(!table.is_empty(), "an empty table would make this vacuous");
        for op in table {
            assert!(
                op.name.contains('.'),
                "{:?} is not in `resource.method` form, so a reserved word could \
                 collide with a name like it",
                op.name
            );
        }
    }
}
