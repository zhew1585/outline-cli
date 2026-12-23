//! Guard: `--help` is the contract, so no part of it may be blank.
//!
//! Two rules, both walked over the real command tree from `otl::cli::Cli`:
//!
//! 1. Every argument, positional or flag, carries help text. A `#[arg]` with
//!    no doc comment shows up in `--help` as a bare name.
//! 2. Every command that prints data declares the JSON shape it prints,
//!    since the shape is what a script binds to.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use clap::{Command, CommandFactory};

use otl::cli::Cli;

/// The marker a data-printing command's `after_long_help` must carry.
const JSON_SHAPE_MARKER: &str = "JSON shape";

/// Commands that print no data, so rule 2 does not apply.
///
/// Each entry is a full command path whose stdout is empty, or not JSON in
/// any state.
const NO_DATA_OUTPUT: &[&[&str]] = &[
    // The root, and the group nodes: dispatch only, they print their own
    // help.
    &["otl"],
    &["otl", "api"],
    &["otl", "attachments"],
    &["otl", "auth"],
    &["otl", "collections"],
    &["otl", "comments"],
    &["otl", "docs"],
    &["otl", "skill"],
    &["otl", "spec"],
    &["otl", "users"],
    // A shell script on stdout, never JSON.
    &["otl", "completions"],
    // The skill document itself on stdout, never JSON.
    &["otl", "skill", "show"],
    // `help` is clap's own, and its output is clap's.
    &["otl", "help"],
];

/// Commands whose JSON is documented somewhere other than
/// `after_long_help`, with the reason.
///
/// `doctor`'s report is documented in the shipped skill and in `README.md`
/// (`tests/skill_surface.rs` checks that copy). The `auth`, `spec` and
/// `skill` commands report on an action and name their fields in the prose
/// of their help.
const DOCUMENTED_ELSEWHERE: &[&[&str]] = &[
    &["otl", "doctor"],
    &["otl", "auth", "login"],
    &["otl", "auth", "logout"],
    &["otl", "auth", "set-key"],
    &["otl", "skill", "install"],
    &["otl", "spec", "sync"],
    &["otl", "spec", "reset"],
];

#[test]
fn every_argument_carries_help_text() {
    let root = Cli::command();
    let mut missing = Vec::new();
    walk(&root, &mut vec!["otl".to_string()], &mut |command, path| {
        for arg in command.get_arguments() {
            let documented = arg.get_help().is_some() || arg.get_long_help().is_some();
            if !documented {
                missing.push(format!("{} :: {}", path.join(" "), arg.get_id()));
            }
        }
    });
    assert!(
        missing.is_empty(),
        "these arguments show up in `--help` with nothing beside them, which reads \
         as documented while saying nothing. Give each a doc comment:\n  {}",
        missing.join("\n  ")
    );
}

#[test]
fn every_data_printing_command_declares_its_json_shape() {
    let root = Cli::command();
    let mut missing = Vec::new();
    walk(&root, &mut vec!["otl".to_string()], &mut |command, path| {
        if exempt(path) {
            return;
        }
        let declared = command
            .get_after_long_help()
            .map(|help| help.to_string())
            .is_some_and(|help| help.contains(JSON_SHAPE_MARKER));
        if !declared {
            missing.push(path.join(" "));
        }
    });
    assert!(
        missing.is_empty(),
        "these commands write JSON to stdout without saying what shape it has. \
         The shape is what a script binds to, so add a `{JSON_SHAPE_MARKER}:` \
         section to the command's `after_long_help`:\n  {}",
        missing.join("\n  ")
    );
}

/// Whether rule 2 skips this command.
fn exempt(path: &[String]) -> bool {
    let matches = |entry: &&[&str]| entry.len() == path.len() && entry.iter().eq(path.iter());
    NO_DATA_OUTPUT.iter().any(matches) || DOCUMENTED_ELSEWHERE.iter().any(matches)
}

/// Visit `command` and every subcommand beneath it, depth first, handing
/// each one its full path (`["otl", "docs", "list"]`).
fn walk(command: &Command, path: &mut Vec<String>, visit: &mut impl FnMut(&Command, &[String])) {
    visit(command, path);
    for sub in command.get_subcommands() {
        path.push(sub.get_name().to_string());
        walk(sub, path, visit);
        path.pop();
    }
}

/// The walk has to reach the root for rule 1 to cover the global flags, and
/// the leaves for both rules to cover anything.
#[test]
fn the_walk_reaches_the_root_and_the_leaves() {
    let root = Cli::command();
    let mut seen = Vec::new();
    walk(&root, &mut vec!["otl".to_string()], &mut |_, path| {
        seen.push(path.join(" "));
    });
    for expected in [
        "otl",
        "otl docs",
        "otl docs list",
        "otl comments create",
        "otl api",
    ] {
        assert!(
            seen.iter().any(|path| path == expected),
            "the walk never reached `{expected}`; it saw {seen:?}"
        );
    }
}
