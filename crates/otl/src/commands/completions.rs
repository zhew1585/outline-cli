//! `otl completions <shell>` - print a shell completion script.
//!
//! The script is generated from the clap command tree the binary parses with,
//! plus the operation names from the compiled IR table. Those are added to a
//! clone of the command, so the real parser still accepts any name and
//! reports an unknown one with `otl`'s own error and `otl api list` hint.
//!
//! Subcommands and flag names complete in every supported shell. `otl api`
//! operation names complete in bash, zsh, fish only, as
//! [`completes_operation_names`] says; each script states its own coverage
//! in a header comment.
//!
//! The script is executable shell code, so every operation name must pass
//! [`is_safe_operation_name`] and descriptions are stripped of terminal
//! hazards. `build.rs` validates the vendored spec, but a name from a
//! `spec sync` cache would reach the IR unchecked.
//!
//! - bash, zsh: candidates for positional arguments are emitted natively.
//! - fish: the generator only supports named options, so the operation
//!   candidates are appended as plain `complete` rules.
//! - powershell, elvish: those generators emit flags and subcommands only,
//!   and operation names are not completed.

use std::fmt::Write as _;

use anyhow::anyhow;
use clap::{builder::PossibleValuesParser, Args, Command};
use clap_complete::Shell;

use crate::exit::CliError;
use crate::ops;
use crate::stdio;

/// Name of the `api` subcommand whose operation positional is completed
/// from the IR.
const API_SUBCOMMAND: &str = "api";
/// Id of that subcommand's operation positional.
const OPERATION_ARG: &str = "operation";
/// The reserved operation names and their summaries, completed alongside the
/// real names. The names come from `commands::api` so the two cannot drift.
const RESERVED_OPERATIONS: &[(&str, &str)] = &[
    (super::api::LIST_OPERATION, "List every callable operation"),
    (
        super::api::DESCRIBE_OPERATION,
        "Describe one operation's parameters and response",
    ),
];
/// Maximum length of a candidate description written into a script.
const MAX_DESCRIPTION_CHARS: usize = 120;
/// Comment marker for the coverage notice. `#` starts a line comment in
/// bash, zsh, fish, elvish and powershell alike.
const COMMENT: &str = "#";
/// The tag zsh's `compinit` looks for, on the first line and nowhere else.
const ZSH_COMPDEF_TAG: &str = "#compdef";

/// Arguments for `otl completions`.
#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Shell to generate a completion script for.
    ///
    /// All five shells complete subcommands and flag names. `api` operation
    /// names are completed for bash, zsh and fish only: the upstream
    /// generators for powershell and elvish emit no candidates for
    /// positional arguments. Each generated script repeats its own coverage
    /// in a header comment.
    #[arg(value_enum)]
    pub shell: Shell,
}

/// Print the completion script for the requested shell.
///
/// Purely local: needs no configuration, touches no network.
pub fn run(cmd: &CompletionsArgs, root: Command) -> Result<(), CliError> {
    let mut root = with_ir_operations(root);
    let name = root.get_name().to_string();
    let mut buffer: Vec<u8> = Vec::new();
    clap_complete::generate(cmd.shell, &mut root, &name, &mut buffer);
    let generated = String::from_utf8(buffer).map_err(|_| {
        CliError::failure(anyhow!(
            "the generated completion script is not valid UTF-8"
        ))
    })?;
    let mut script = with_coverage_notice(cmd.shell, &name, &generated);
    if cmd.shell == Shell::Fish {
        let rules = fish_operation_rules(&generated, &name);
        script.push_str(&rules);
    }
    stdio::write_data(&script)
}

/// Add the coverage notice without displacing a line the shell requires
/// first.
///
/// zsh's `compinit` reads only the first line of each `_*` file for the
/// `#compdef` tag, so the notice goes after it there
/// (`the_zsh_script_starts_with_the_compdef_tag`). Other shells get it at the
/// top.
fn with_coverage_notice(shell: Shell, name: &str, generated: &str) -> String {
    let notice = coverage_notice(shell, name);
    let Some(reserved) = reserved_first_line(shell, generated) else {
        return format!("{notice}{generated}");
    };
    let rest = &generated[reserved.len()..];
    format!(
        "{reserved}\n{notice}{}",
        rest.strip_prefix('\n').unwrap_or(rest)
    )
}

/// The line this shell requires to come first, if it has one and the
/// generator actually emitted it.
///
/// `None` when the generator did not emit it, so the notice goes on top
/// rather than splitting the script at the wrong place.
fn reserved_first_line(shell: Shell, generated: &str) -> Option<&str> {
    if shell != Shell::Zsh {
        return None;
    }
    let first = generated.lines().next()?;
    first.starts_with(ZSH_COMPDEF_TAG).then_some(first)
}

/// Header comment stating what this shell's script does and does not
/// complete, so an installed file never over-claims.
fn coverage_notice(shell: Shell, name: &str) -> String {
    let operations = completes_operation_names(shell);
    let detail = if operations {
        "subcommands, flags and `api` operation names (from the compiled \
         operation table)"
    } else {
        "subcommands and flags only: the upstream clap_complete generator for \
         this shell emits no candidates for positional arguments, so `api` \
         operation names are NOT completed here (use bash, zsh or fish for \
         those, or `otl api list`)"
    };
    format!("{COMMENT} {name} completion script for {shell}.\n{COMMENT} Completes {detail}.\n")
}

/// Whether this shell's generated script carries the operation names.
pub fn completes_operation_names(shell: Shell) -> bool {
    matches!(shell, Shell::Bash | Shell::Zsh | Shell::Fish)
}

/// Operation names offered as completion candidates, with their summaries.
///
/// Names that are not [`is_safe_operation_name`] are dropped.
fn operation_candidates() -> impl Iterator<Item = (&'static str, &'static str)> {
    RESERVED_OPERATIONS
        .iter()
        .copied()
        .chain(
            ops::OPS
                .iter()
                .map(|op| (op.name.as_ref(), op.summary.as_ref())),
        )
        .filter(|(name, _)| is_safe_operation_name(name))
}

/// Whether an operation name is safe to write into generated shell code.
///
/// An allow-list of ASCII alphanumerics, `.`, `_` and `-`: enough for
/// `resource.method`, and nothing any of the five shells treats specially.
pub fn is_safe_operation_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_DESCRIPTION_CHARS
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `complete` rules adding the IR operation names to fish's `otl api`
/// candidates.
///
/// The rules reuse the condition helper the fish generator defined. If that
/// helper is renamed upstream, nothing is appended, and the completion tests
/// fail because the rules are missing.
fn fish_operation_rules(script: &str, name: &str) -> String {
    // Same escaping rule the fish generator applies to command names.
    let condition = format!(
        "__fish_{}_using_subcommand {API_SUBCOMMAND}",
        name.replace('-', "_")
    );
    if !script.contains(&condition) {
        return String::new();
    }
    let mut out = String::from(
        "\n# Operation candidates from the compiled IR table (the fish\n\
         # generator does not emit candidates for positional arguments).\n",
    );
    for (operation, summary) in operation_candidates() {
        let _ = writeln!(
            out,
            "complete -c {name} -n \"{condition}\" -f -a \"{operation}\" -d '{}'",
            fish_escape(summary)
        );
    }
    out
}

/// Escape a description for a fish single-quoted string.
///
/// Backslash and quote are escaped as fish requires, every character
/// [`crate::text::hazard`] flags is dropped, and the length is capped.
fn fish_escape(text: &str) -> String {
    text.chars()
        .filter(|c| crate::text::hazard(*c).is_none())
        .take(MAX_DESCRIPTION_CHARS)
        .flat_map(|c| match c {
            '\\' => vec!['\\', '\\'],
            '\'' => vec!['\\', '\''],
            other => vec![other],
        })
        .collect()
}

/// Attach the IR's operation names to `api`'s operation positional, so the
/// generated script offers them as completion candidates.
///
/// Returns the command unchanged when the expected argument is absent.
fn with_ir_operations(root: Command) -> Command {
    if root
        .find_subcommand(API_SUBCOMMAND)
        .and_then(|api| {
            api.get_arguments()
                .find(|arg| arg.get_id() == OPERATION_ARG)
        })
        .is_none()
    {
        return root;
    }
    let candidates: Vec<&'static str> = operation_candidates()
        .map(|(operation, _)| operation)
        .collect();
    // `mut_args`, not `mut_arg`: the latter re-appends the argument and so
    // renumbers the positionals, which trips clap's own debug assertions.
    root.mut_subcommand(API_SUBCOMMAND, |api| {
        api.mut_args(|arg| {
            if arg.get_id() != OPERATION_ARG {
                return arg;
            }
            // Not `hide_possible_values`, which also drops the values from
            // the generated script. The real tree keeps `--help` clean.
            arg.value_parser(PossibleValuesParser::new(candidates.clone()))
        })
    })
}
