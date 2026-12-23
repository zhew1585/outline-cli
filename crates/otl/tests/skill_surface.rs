//! Guard: every command line the shipped skill shows must be real.
//!
//! `crates/otl/skill/SKILL.md` is what an agent reads instead of
//! experimenting, so a stale command reads as instruction. Every `otl ...`
//! line in its fenced code blocks is held to the command tree: the
//! subcommand path exists, every `--flag` exists on it, and every value given
//! to a positional value-enum is accepted. Other argument values are
//! placeholders and are not checked.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use clap::{Command, CommandFactory};

use otl::cli::Cli;

/// Words that follow `otl` in a shell line without being part of the
/// invocation: a shell operator, or a placeholder the prose explains.
const NOT_ARGUMENTS: &[&str] = &["#", "|", "<", ">", ">>", "&&", "||", ";", "..."];

/// Repository root, from `<repo>/crates/otl`.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate manifest dir has a grandparent")
        .to_path_buf()
}

fn skill_path() -> PathBuf {
    repo_root().join("crates/otl/skill/SKILL.md")
}

/// One `otl ...` invocation lifted out of the document, with the line it
/// came from for the failure message.
#[derive(Debug)]
struct Invocation {
    line_number: usize,
    line: String,
    words: Vec<String>,
}

/// Every `otl` invocation inside a fenced code block. Prose mentions are
/// often partial on purpose, so they are skipped.
fn invocations(document: &str) -> Vec<Invocation> {
    let mut found = Vec::new();
    let mut fenced = false;
    for (index, raw) in document.lines().enumerate() {
        if raw.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            continue;
        }
        let Some(words) = invocation_words(raw) else {
            continue;
        };
        found.push(Invocation {
            line_number: index + 1,
            line: raw.trim().to_string(),
            words,
        });
    }
    found
}

/// The words of an `otl` invocation on one line, or None if there is none.
///
/// A leading pipeline stage is followed (`printf %s "$KEY" | otl auth
/// set-key`). Everything from a `#` comment, a redirection or a further pipe
/// onwards is dropped.
fn invocation_words(line: &str) -> Option<Vec<String>> {
    let mut words = line.split_whitespace().skip_while(|word| *word != "otl");
    words.next()?;
    let mut kept = Vec::new();
    for word in words {
        if NOT_ARGUMENTS.contains(&word) || word.starts_with('>') || word.starts_with('#') {
            break;
        }
        kept.push(word.to_string());
    }
    Some(kept)
}

/// The command tree after `build()`, which propagates `global = true` flags
/// down and adds `--help` / `--version`: the tree a user types against.
fn command_tree() -> Command {
    let mut root = Cli::command();
    root.build();
    root
}

#[test]
fn every_command_the_skill_shows_exists() {
    let document = std::fs::read_to_string(skill_path()).expect("read SKILL.md");
    let root = command_tree();
    let found = invocations(&document);
    assert!(
        found.len() > 40,
        "only {} `otl` invocations were found in SKILL.md; the extraction \
         must have broken, and a vacuous guard is worse than none",
        found.len()
    );
    let mut problems = Vec::new();
    for invocation in &found {
        if let Err(problem) = check(&root, &invocation.words) {
            problems.push(format!(
                "  SKILL.md:{}  {}\n    {problem}",
                invocation.line_number, invocation.line
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "the shipped skill shows command lines this binary does not accept. An \
         agent reads that document INSTEAD OF experimenting, so a stale line \
         is an instruction, not a typo:\n{}",
        problems.join("\n")
    );
}

/// Hold one invocation's words to the command tree.
fn check(root: &Command, words: &[String]) -> Result<(), String> {
    let mut node = root;
    let mut path = "otl".to_string();
    let mut in_arguments = false;
    for word in words {
        // Past `api` the words are an operation name and its arguments,
        // which `tests/curated_index.rs` and the spec parity tests cover.
        if path == "otl api" {
            return Ok(());
        }
        if let Some(flag) = word.strip_prefix("--") {
            let name = flag.split('=').next().unwrap_or(flag);
            let known = node
                .get_arguments()
                .any(|arg| arg.get_long() == Some(name) || arg.get_id() == name);
            if !known {
                return Err(format!("`{path}` has no --{name}"));
            }
            in_arguments = true;
            continue;
        }
        if in_arguments {
            // A flag's value, or a positional the flags already started.
            continue;
        }
        if let Some(sub) = node.get_subcommands().find(|sub| sub.get_name() == *word) {
            node = sub;
            path = format!("{path} {word}");
            continue;
        }
        // Not a subcommand: a positional must accept it. Only value-enums
        // are checked; other positionals take placeholders like <ID>.
        let positionals: Vec<_> = node.get_positionals().collect();
        if positionals.is_empty() {
            return Err(format!("`{path}` takes no positional argument `{word}`"));
        }
        let enumerated: Vec<String> = positionals
            .iter()
            .flat_map(|arg| arg.get_possible_values())
            .map(|value| value.get_name().to_string())
            .collect();
        if !enumerated.is_empty() && !enumerated.contains(word) {
            return Err(format!(
                "`{path}` does not accept `{word}`; it takes one of {enumerated:?}"
            ));
        }
        in_arguments = true;
    }
    Ok(())
}

/// The document must not name an environment variable the CLI does not read.
#[test]
fn every_environment_variable_the_skill_names_is_read_by_the_binary() {
    let document = std::fs::read_to_string(skill_path()).expect("read SKILL.md");
    let sources = std::fs::read_to_string(repo_root().join("crates/otl/src/config/mod.rs"))
        .unwrap_or_default()
        + &read_all_sources();
    let mut unknown = Vec::new();
    for word in document.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        let looks_like_a_variable = word.starts_with("OUTLINE_") && word.len() > "OUTLINE_".len();
        if !looks_like_a_variable {
            continue;
        }
        // A profile-scoped key is built at run time from the profile name,
        // so only its prefix exists in the source.
        let stem = match word.starts_with("OUTLINE_API_KEY") {
            true => "OUTLINE_API_KEY",
            false => word,
        };
        if !sources.contains(stem) && !unknown.contains(&word.to_string()) {
            unknown.push(word.to_string());
        }
    }
    assert!(
        unknown.is_empty(),
        "SKILL.md names environment variable(s) {unknown:?} that appear nowhere \
         in crates/otl/src. A variable that does nothing reads exactly like one \
         that works."
    );
}

/// Every `.rs` file under `crates/otl/src`, concatenated.
fn read_all_sources() -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    let mut out = String::new();
    walk(&repo_root().join("crates/otl/src"), &mut out);
    out
}

#[test]
fn the_extractor_reads_a_fenced_line_and_ignores_prose() {
    let document = "text `otl not-a-command` more\n\n```sh\notl docs view <ID> --raw   # comment\nprintf x | otl auth set-key\n```\n";
    let found = invocations(document);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[0].words, ["docs", "view", "<ID>", "--raw"]);
    assert_eq!(found[1].words, ["auth", "set-key"]);
}

#[test]
fn the_checker_rejects_a_renamed_flag_and_an_invented_subcommand() {
    let root = command_tree();
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_string).collect() };
    assert!(check(&root, &words("docs view <ID> --raw")).is_ok());
    // A global flag reaches every subcommand, which is only true of a tree
    // clap has built.
    assert!(check(&root, &words("docs view <ID> --json")).is_ok());
    assert!(check(&root, &words("docs view <ID> --rawr")).is_err());
    assert!(check(&root, &words("docs vieww <ID>")).is_err());
    assert!(check(&root, &words("fetch collection <ID>")).is_ok());
    assert!(check(&root, &words("fetch nonsense <ID>")).is_err());
}
