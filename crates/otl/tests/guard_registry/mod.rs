//! What the startup guard has reviewed, as data: the patterns that may not
//! appear in runtime sources, and the call sites allowed to use them.
//! `startup_guard.rs` holds the checks.

#![allow(dead_code)]

/// File name of the vendored spec; a runtime read has to name it.
pub const SPEC_FILE_NAME: &str = "spec3.json";

/// Constructs a runtime spec read would need, with why each is forbidden.
/// Plain substring matches, comments included.
pub const FORBIDDEN_SOURCE_PATTERNS: &[(&str, &str)] = &[
    (
        "CARGO_MANIFEST_DIR",
        "compile-time crate path; it locates the vendored `spec/` directory at runtime",
    ),
    (
        "include_str!",
        "compile-time file embedding; the IR table is the only compiled-in spec artifact",
    ),
    (
        "include_bytes!",
        "compile-time file embedding; the IR table is the only compiled-in spec artifact",
    ),
    (
        "read_dir",
        "directory enumeration; the runtime has no data files to discover",
    ),
    (
        SPEC_FILE_NAME,
        "the vendored spec file name; only build.rs may name it",
    ),
    (
        "\"spec\"",
        "the vendored spec directory name; only build.rs may name it",
    ),
];

/// A reviewed exception: `pattern` is tolerated in `file` only on lines that
/// also contain `context`, and exactly `count` times.
pub struct Exception {
    pub file: &'static str,
    pub pattern: &'static str,
    pub context: &'static str,
    pub count: usize,
}

/// Reviewed exceptions. Add one only with a comment saying why, and keep
/// the context as specific as the reviewed line allows.
pub const SOURCE_SCAN_ALLOWLIST: &[Exception] = &[
    // The upstream spec URL for `otl spec sync`, which ends in the same file name.
    Exception {
        file: "crates/otl/src/spec/mod.rs",
        pattern: SPEC_FILE_NAME,
        context: "https://raw.githubusercontent.com/outline/openapi",
        count: 1,
    },
    // The `--spec <PATH>` flag name of `otl spec sync`, not a directory.
    Exception {
        file: "crates/otl/src/commands/spec.rs",
        pattern: "\"spec\"",
        context: "#[arg(long = ",
        count: 1,
    },
    // `otl docs export` lists the user's output directory to refuse a
    // non-empty one and to tell its own leftovers from the user's content.
    Exception {
        file: "commands/docs/outdir.rs",
        pattern: "read_dir",
        context: "let entries = std::fs::read_dir(dir)",
        count: 1,
    },
    // A `#[cfg(test)]` helper that lists a test's temp dir to check that no
    // temporary file survived a write.
    Exception {
        file: "commands/docs/target.rs",
        pattern: "read_dir",
        context: "let mut found: Vec<String> = std::fs::read_dir(dir)",
        count: 1,
    },
    // Golden-file assertions inside `#[cfg(test)]` modules.
    Exception {
        file: "commands/collections.rs",
        pattern: "include_str!",
        context: "tests/golden/collections_list_table.txt",
        count: 1,
    },
    Exception {
        file: "commands/docs/detail.rs",
        pattern: "include_str!",
        context: "tests/golden/docs_detail_pairs.txt",
        count: 1,
    },
    Exception {
        file: "commands/docs/search.rs",
        pattern: "include_str!",
        context: "tests/golden/docs_search_table.txt",
        count: 1,
    },
];

/// Ways to get at a file's contents. Each may appear only at a registered
/// call site ([`FILE_READ_ALLOWLIST`]).
///
/// A path can be assembled from pieces, so path literals prove little, but a
/// read still goes through one of these. `.open(` covers aliases such as a
/// renamed `OpenOptions`. Reads by subprocesses or dependencies are not seen.
pub const FORBIDDEN_FILE_READS: &[(&str, &str)] = &[
    ("read_to_string", "reading a file by name"),
    ("File::open", "opening a file by name"),
    ("File::options", "opening a file by name"),
    ("OpenOptions", "opening a file by name"),
    (".open(", "opening a file, whatever the type is called"),
    ("fs::read", "reading a file by name"),
    // `read_to_end`/`read` on an open handle are not listed: getting a file
    // handle already requires one of the patterns above.
];

/// The registered file-opening call sites, per call site rather than per file.
pub const FILE_READ_ALLOWLIST: &[Exception] = &[
    // User-selected command input files (`--body @file.json` and comment
    // ProseMirror data), read by one bounded reader.
    Exception {
        file: "crates/otl/src/commands/input.rs",
        pattern: "File::open",
        context: "let file = File::open(path)",
        count: 1,
    },
    // The `--spec <PATH>` document, likewise named by the user.
    Exception {
        file: "crates/otl/src/commands/spec.rs",
        pattern: "read_to_string",
        context: ".read_to_string(&mut raw)",
        count: 1,
    },
    // The one place the runtime opens a path: a watchdogged open used by
    // both the `--spec` path and the cache.
    Exception {
        file: "crates/otl/src/spec/openfile.rs",
        pattern: "File::open",
        context: "sender.send(File::open(owned))",
        count: 1,
    },
    // `otl docs export`'s output directory: `flush_directory` opens it to
    // fsync it, and `open_directory` holds it open so its `(dev, ino)` pin
    // cannot be reused. `read_dir` lists it.
    Exception {
        file: "crates/otl/src/commands/docs/dir.rs",
        pattern: "File::open",
        context: "std::fs::File::open(path)",
        count: 2,
    },
    Exception {
        file: "crates/otl/src/commands/docs/outdir.rs",
        pattern: "fs::read",
        context: "let entries = std::fs::read_dir(dir)",
        count: 1,
    },
    // The exported file itself, created in the user's output directory.
    Exception {
        file: "crates/otl/src/commands/docs/target.rs",
        pattern: "OpenOptions",
        context: "let file = std::fs::OpenOptions::new()",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/commands/docs/target.rs",
        pattern: ".open(",
        context: ".open(&path)?",
        count: 1,
    },
    // The credential file, opened only by `auth::secret_file`: a no-follow
    // read, a `create_new` 0600 write, and a directory open to fsync it.
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "read_to_string",
        context: ".read_to_string(&mut text)",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "File::open",
        context: "match File::open(path) {",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "File::open",
        context: "let handle = File::open(dir)",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "OpenOptions",
        context: "use std::fs::{self, File, OpenOptions};",
        count: 1,
    },
    Exception {
        // The `OpenOptionsExt` import, by trait name: spelling the platform
        // module path here would trip `portability.rs`.
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "OpenOptions",
        context: "OpenOptionsExt",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "OpenOptions",
        context: "let mut options = OpenOptions::new();",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: "OpenOptions",
        context: "OpenOptions::new()",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: ".open(",
        context: "options.open(path)",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/auth/secret_file.rs",
        pattern: ".open(",
        context: ".open(path)",
        count: 1,
    },
    // The credential directory, opened to fsync it after a rename.
    Exception {
        file: "crates/otl/src/auth/file_guard.rs",
        pattern: "File::open",
        context: "let handle = File::open(dir)",
        count: 1,
    },
    // `otl auth set-key` reads the key from piped stdin, a handle, not a path.
    Exception {
        file: "crates/otl/src/commands/auth/mod.rs",
        pattern: "read_to_string",
        context: ".read_to_string(&mut raw)",
        count: 1,
    },
    // `otl docs create --file <PATH>`, the document body.
    Exception {
        file: "crates/otl/src/commands/docs/content.rs",
        pattern: "File::open",
        context: "let file = File::open(path).map_err(io_error)?",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/commands/docs/content.rs",
        pattern: "read_to_string",
        context: ".read_to_string(&mut text)",
        count: 1,
    },
    // The user config file, from `OUTLINE_CONFIG` or `directories`.
    Exception {
        file: "crates/otl/src/config/file.rs",
        pattern: "File::open",
        context: "let file = File::open(path)",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/config/file.rs",
        pattern: "read_to_string",
        context: ".read_to_string(&mut raw)",
        count: 1,
    },
    // The installed agent skill's `SKILL.md`, so `otl skill install` and
    // `otl doctor` can say whether it is current. One read that both
    // "read_to_string" and "fs::read" match.
    Exception {
        file: "crates/otl/src/commands/skill/targets.rs",
        pattern: "read_to_string",
        context: "match std::fs::read_to_string(path)",
        count: 1,
    },
    Exception {
        file: "crates/otl/src/commands/skill/targets.rs",
        pattern: "fs::read",
        context: "match std::fs::read_to_string(path)",
        count: 1,
    },
];
