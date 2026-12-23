//! Startup guards: `build.rs` compiles the vendored OpenAPI spec to a static
//! IR table, so the runtime never reads or parses it.
//!
//! 1. Source scan (`runtime_sources_never_reach_for_the_spec`): no runtime
//!    source names what a spec read needs, and every call site that opens a
//!    file is registered in `guard_registry`. A text scan is a regression
//!    guard, not a proof. `build.rs` is out of scope.
//! 2. Binary content: the binary carries neither the spec path nor its
//!    content, and the release binary does not embed the manifest directory.
//! 3. Runtime isolation (`*_with_no_spec_file_reachable`): the binary runs
//!    from a fresh temp dir, so no relative lookup reaches the checkout.
//!
//! `otl spec sync` parses a fetched document at run time, never the vendored file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

mod common;
use common::{no_cache_dir, CACHE_DIR_ENV};

/// Repository root: `crates/otl` -> `crates` -> workspace root.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

/// Place the built `otl` binary in a fresh empty temp dir outside the repo;
/// returns (dir, binary path).
///
/// Hard-linked, not copied: a copy holds a write descriptor that a parallel
/// test's forked child can inherit, and Linux then refuses to exec the file
/// (`ETXTBSY`). A link cannot cross filesystems, so a retried copy is the
/// fallback.
fn isolated_otl(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("otl-startup-guard-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let built = assert_cmd::cargo::cargo_bin("otl");
    let placed = dir.join(built.file_name().unwrap());
    let _ = std::fs::remove_file(&placed);

    if std::fs::hard_link(&built, &placed).is_ok() {
        return (dir, placed);
    }

    for attempt in 0..10 {
        match std::fs::copy(&built, &placed) {
            Ok(_) => {
                flush_to_disk(&placed);
                return (dir, placed);
            }
            Err(_) if attempt < 9 => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(error) => panic!("could not place otl in {}: {error}", dir.display()),
        }
    }
    unreachable!("the loop returns or panics")
}

/// Wait for a just-copied binary to be on disk before it is exec'd.
///
/// On a virtiofs bind mount (the `scripts/check-all.sh --linux` layout),
/// `fs::copy` can return before writeback ends and exec fails with
/// `ETXTBSY`. The descriptor is read-only so a sibling's forked child cannot
/// inherit a write handle.
#[cfg(unix)]
fn flush_to_disk(path: &Path) {
    let file = std::fs::File::open(path)
        .unwrap_or_else(|error| panic!("could not reopen {} to flush: {error}", path.display()));
    file.sync_all()
        .unwrap_or_else(|error| panic!("could not flush {}: {error}", path.display()));
}

/// No-op: `ETXTBSY` is POSIX, and `sync_all` on a read-only handle fails on
/// Windows with "Access is denied".
#[cfg(not(unix))]
fn flush_to_disk(_path: &Path) {}

/// A config directory that does not exist, so these tests never touch the
/// developer's credential file and credentials come from the environment.
const NO_CREDENTIALS_DIR: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/no-credentials");

/// Point a command at an empty credential store and silence the one-time
/// plaintext-key notice, which is not what these tests are about.
fn isolate(cmd: &mut Command) -> &mut Command {
    cmd.env("OUTLINE_CONFIG_DIR", NO_CREDENTIALS_DIR)
        .env("OUTLINE_NO_KEY_WARNING", "1")
        .env_remove("OUTLINE_PROFILE")
}

/// Command for the isolated binary, running from its temp dir with Outline
/// env scrubbed.
fn otl_cmd(dir: &Path, bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    isolate(&mut cmd)
        .current_dir(dir)
        .env_remove("OUTLINE_URL")
        .env_remove("OUTLINE_API_KEY")
        // The guard is about the spec inside the binary; a synced cache on
        // the developer's machine must not stand in for it.
        .env(CACHE_DIR_ENV, no_cache_dir())
        .env_remove("OUTLINE_PROFILE")
        // Empty value = read no user config file.
        .env("OUTLINE_CONFIG", "");
    cmd
}

/// The vendored spec as a path. The file name alone is not evidence: the
/// upstream URL that `spec sync` carries ends in the same name.
const SPEC_PATH_MARKER: &str = "spec/spec3.json";
/// Distinctive text from the vendored spec's `info.description`: present if
/// the spec were embedded in the binary, absent from the compiled IR table
/// (which only carries operation names, paths and parameter names).
const SPEC_CONTENT_MARKER: &str = "structured in an RPC style";

/// Byte-level search, so this works on any platform without decoding the
/// binary as UTF-8.
fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn spec_path_and_content_absent_from_binary() {
    let bin = assert_cmd::cargo::cargo_bin("otl");
    let bytes = std::fs::read(&bin).unwrap();

    // Sanity check: the markers really are in the vendored spec, so a
    // negative result below means something.
    let spec = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("spec")
            .join(SPEC_FILE_NAME),
    )
    .unwrap();
    assert!(
        contains_bytes(&spec, SPEC_CONTENT_MARKER),
        "test marker is stale: {SPEC_CONTENT_MARKER:?} no longer appears in {SPEC_FILE_NAME}"
    );

    assert!(
        !contains_bytes(&bytes, SPEC_PATH_MARKER),
        "{} references {SPEC_PATH_MARKER}: the runtime must not open the \
         vendored spec (build.rs compiles it to a static IR table)",
        bin.display()
    );
    assert!(
        !contains_bytes(&bytes, SPEC_CONTENT_MARKER),
        "{} embeds the vendored spec's content: the runtime must not carry \
         or parse the OpenAPI document",
        bin.display()
    );
}

mod guard_registry;

use guard_registry::{
    Exception, FILE_READ_ALLOWLIST, FORBIDDEN_FILE_READS, FORBIDDEN_SOURCE_PATTERNS,
    SOURCE_SCAN_ALLOWLIST, SPEC_FILE_NAME,
};

/// Collect `crates/*/src/**/*.rs`, which leaves out `build.rs`.
fn runtime_source_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let crates_dir = workspace_root().join("crates");
    for entry in std::fs::read_dir(&crates_dir).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            collect_rs_files(&src, &mut files);
        }
    }
    assert!(
        !files.is_empty(),
        "found no runtime sources under {}: the guard would pass vacuously",
        crates_dir.display()
    );
    files
}

/// Recursively push every `.rs` file under `dir` into `out`.
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The source with every `#[cfg(test)]` module removed.
///
/// Brace-counted from the module's opening `{`. A module it fails to
/// recognise stays in and is scanned, which is the safe direction.
fn strip_test_modules(source: &str) -> String {
    let mut kept = String::with_capacity(source.len());
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim() != "#[cfg(test)]" {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        match lines.peek() {
            Some(next) if next.trim_start().starts_with("mod ") => {}
            _ => {
                kept.push_str(line);
                kept.push('\n');
                continue;
            }
        }
        let mut depth = 0usize;
        let mut opened = false;
        for body in lines.by_ref() {
            depth += body.matches('{').count();
            depth -= body.matches('}').count().min(depth);
            if body.contains('{') {
                opened = true;
            }
            if opened && depth == 0 {
                break;
            }
        }
    }
    kept
}

/// Normalized, workspace-relative form of a source path.
fn relative(file: &Path) -> String {
    file.to_string_lossy().replace('\\', "/")
}

/// The exceptions registered for one (file, pattern).
fn exceptions_for<'a>(
    allowlist: &'a [Exception],
    file: &Path,
    pattern: &str,
) -> Vec<&'a Exception> {
    let path = relative(file);
    allowlist
        .iter()
        .filter(|entry| entry.pattern == pattern && path.ends_with(entry.file))
        .collect()
}

/// Judge one file against one forbidden pattern: each occurrence must sit on
/// a reviewed line, and the count must equal the reviewed count.
///
/// `skip_comments` is true for the file-reading family, which asks what the
/// runtime can open, so it skips comments and `#[cfg(test)]` modules. The
/// spec-path family scans both, since any mention of the spec is worth review.
fn scan(
    allowlist: &[Exception],
    file: &Path,
    source: &str,
    pattern: &str,
    reason: &str,
    skip_comments: bool,
) -> Vec<String> {
    let production = if skip_comments {
        strip_test_modules(source)
    } else {
        source.to_string()
    };
    let lines: Vec<&str> = production
        .lines()
        .filter(|line| !(skip_comments && line.trim_start().starts_with("//")))
        .filter(|line| line.contains(pattern))
        .collect();
    let registered = exceptions_for(allowlist, file, pattern);
    let mut violations = Vec::new();
    for line in &lines {
        if !registered.iter().any(|entry| line.contains(entry.context)) {
            violations.push(format!(
                "  {}: {pattern} - {reason}\n    at: {}",
                file.display(),
                line.trim()
            ));
        }
    }
    let found: usize = lines.iter().map(|line| line.matches(pattern).count()).sum();
    let allowed: usize = registered.iter().map(|entry| entry.count).sum();
    if violations.is_empty() && found != allowed {
        violations.push(format!(
            "  {}: {pattern} appears {found} time(s), but {allowed} reviewed \
             occurrence(s) are allowlisted - review the new one and update \
             its count in the allowlist",
            file.display()
        ));
    }
    violations
}

#[test]
fn runtime_sources_never_reach_for_the_spec() {
    let mut violations = Vec::new();
    for file in runtime_source_files() {
        let source = std::fs::read_to_string(&file).unwrap();
        for (pattern, reason) in FORBIDDEN_SOURCE_PATTERNS {
            violations.extend(scan(
                SOURCE_SCAN_ALLOWLIST,
                &file,
                &source,
                pattern,
                reason,
                false,
            ));
        }
        for (pattern, reason) in FORBIDDEN_FILE_READS {
            violations.extend(scan(
                FILE_READ_ALLOWLIST,
                &file,
                &source,
                pattern,
                reason,
                true,
            ));
        }
    }
    assert!(
        violations.is_empty(),
        "runtime sources must never read the OpenAPI spec: build.rs compiles \
         it into the static IR table at build time, and the runtime does zero \
         spec/OpenAPI/YAML parsing (SPEC.md Constraints).\n{}\n\
         If one of these is genuinely needed, add it to SOURCE_SCAN_ALLOWLIST \
         with a justifying comment.",
        violations.join("\n")
    );
}

/// The release artifact must not embed this crate's manifest directory: any
/// compile-time absolute path (`env!("CARGO_MANIFEST_DIR")`, `file!()` based
/// tricks) would leave that string behind. Debug builds embed paths for
/// legitimate reasons, so this is checked against the release binary only.
#[test]
fn manifest_dir_absent_from_release_binary() {
    let release_bin = target_dir()
        .join("release")
        .join(format!("otl{}", std::env::consts::EXE_SUFFIX));
    let Ok(bytes) = std::fs::read(&release_bin) else {
        eprintln!(
            "skipping: no release binary at {} (run `cargo build --release -p outline-cli`; \
             CI's startup-bench job builds it and runs this test)",
            release_bin.display()
        );
        return;
    };

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    assert!(
        !contains_bytes(&bytes, manifest_dir),
        "{} embeds the crate manifest directory {manifest_dir:?}: a \
         compile-time absolute path can reach the vendored spec at runtime",
        release_bin.display()
    );
}

/// Cargo target directory, honouring `CARGO_TARGET_DIR`.
fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"))
}

#[test]
fn help_works_with_no_spec_file_reachable() {
    let (dir, bin) = isolated_otl("help");
    otl_cmd(&dir, &bin)
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("otl"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn version_works_with_no_spec_file_reachable() {
    let (dir, bin) = isolated_otl("version");
    otl_cmd(&dir, &bin)
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("otl"));
    std::fs::remove_dir_all(&dir).ok();
}

/// A known operation resolves in the compiled-in IR table (lookup succeeds,
/// then the run fails on missing config, exit code 2) - proving `api`
/// dispatch works with no spec file anywhere near the process.
#[test]
fn api_known_op_resolves_in_ir_with_no_spec_file_reachable() {
    let (dir, bin) = isolated_otl("known-op");
    otl_cmd(&dir, &bin)
        .args(["api", "documents.info", "id=doc-123"])
        .assert()
        .failure()
        .code(2)
        // Config error, not an unknown-operation error: the IR lookup passed.
        .stderr(predicate::str::contains("OUTLINE_URL"))
        .stderr(predicate::str::contains("unknown API operation").not());
    std::fs::remove_dir_all(&dir).ok();
}

/// An unknown operation is rejected by the IR lookup itself (before any
/// config or network work), again with no spec file reachable.
#[test]
fn api_unknown_op_rejected_by_ir_with_no_spec_file_reachable() {
    let (dir, bin) = isolated_otl("unknown-op");
    otl_cmd(&dir, &bin)
        .args(["api", "nonexistent.op"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("unknown API operation"))
        .stderr(predicate::str::contains("nonexistent.op"));
    std::fs::remove_dir_all(&dir).ok();
}

/// An allowlist entry exempts reviewed call sites, not a whole file: both
/// the count and the line context are checked.
#[test]
fn the_allowlist_does_not_exempt_a_whole_file() {
    let allowlisted = Path::new("crates/otl/src/commands/docs/outdir.rs");
    let pattern = "read_dir";
    let reason = "test reason";
    let scan_file = |source: &str| {
        scan(
            SOURCE_SCAN_ALLOWLIST,
            allowlisted,
            source,
            pattern,
            reason,
            false,
        )
    };
    assert_eq!(
        exceptions_for(SOURCE_SCAN_ALLOWLIST, allowlisted, pattern).len(),
        1,
        "the fixture no longer matches the allowlist"
    );

    // Exactly the reviewed occurrence, on the reviewed line: clean.
    assert!(scan_file("    let entries = std::fs::read_dir(dir).map_err(|e| e)?;").is_empty());

    // One more occurrence than was reviewed: a violation naming both counts.
    let extra = "let entries = std::fs::read_dir(dir);\nlet x = std::fs::read_dir(spec_dir);";
    let violations = scan_file(extra);
    assert!(
        !violations.is_empty(),
        "an unreviewed occurrence must be reported"
    );
    let joined = violations.join("\n");
    assert!(joined.contains("read_dir"), "{joined}");

    // Fewer than reviewed: also a violation, so a stale exception cannot
    // linger after the code it covered is gone.
    assert!(!scan_file("nothing here").is_empty());

    // The reviewed count but a different line: the context catches it.
    let wrong_line = "let sneaky = std::fs::read_dir(spec_dir);";
    let violations = scan_file(wrong_line);
    assert!(
        violations.iter().any(|text| text.contains("sneaky")),
        "an occurrence on an unreviewed line must be reported: {violations:?}"
    );

    // A file with no exception at all is reported on the first occurrence.
    let other = Path::new("crates/otl/src/session.rs");
    assert!(exceptions_for(SOURCE_SCAN_ALLOWLIST, other, pattern).is_empty());
    assert!(!scan(
        SOURCE_SCAN_ALLOWLIST,
        other,
        "std::fs::read_dir(x)",
        pattern,
        reason,
        false
    )
    .is_empty());
}
