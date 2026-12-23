//! Preparing the directory `otl docs export` writes into, before any
//! network request: decide whether it may be used, create what is missing,
//! and remember what was created so the parents of new directories can be
//! flushed too.

use std::path::{Path, PathBuf};

use anyhow::anyhow;

use crate::exit::CliError;
use crate::text;

use super::target;

/// Hex digits in a temporary file name (see [`super::target::TempNames`]).
const TEMP_HEX_DIGITS: usize = 16;

/// Validate and create the output directory, before any network request,
/// and return its CANONICAL path.
///
/// A directory that already holds something is refused unless `--overwrite`
/// was given.
///
/// `--out` itself may not be a symlink, but an ancestor may (`/tmp` on
/// macOS); it is resolved once here. Inside the tree, directories are
/// re-checked by [`super::dir::Dir::child`] and files are placed by
/// [`target::write_atomically`], so no link can redirect a write out of it.
pub(super) fn prepare_out_dir(out: &Path, overwrite: bool) -> Result<Prepared, CliError> {
    let usage = |message: String| CliError::usage(anyhow!(message));
    let mut created = Vec::new();
    match std::fs::symlink_metadata(out) {
        Ok(metadata) if metadata.is_dir() => {
            let contents = inspect_dir(out)?;
            if !overwrite && !contents.is_empty() {
                return Err(not_empty_error(out, &contents));
            }
        }
        // `symlink_metadata` does not follow links, so a symlink lands here.
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(usage(format!(
                "{} is a symlink; point --out at a real directory",
                out.display()
            )))
        }
        Ok(_) => return Err(usage(format!("{} is not a directory", out.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            created = create_dir_recording(out)?
        }
        Err(error) => {
            return Err(usage(format!(
                "cannot use {}: {}",
                out.display(),
                error.kind()
            )))
        }
    }
    let root = std::fs::canonicalize(out).map_err(|error| {
        usage(format!(
            "cannot resolve {}: {}",
            out.display(),
            error.kind()
        ))
    })?;
    Ok(Prepared {
        root,
        new_entries: parents_of(created),
    })
}

/// A validated output directory, plus the directories whose ENTRIES this
/// run created.
pub(super) struct Prepared {
    /// Canonical output directory.
    pub(super) root: PathBuf,
    /// Directories that gained an entry when the output path was created,
    /// deepest first. Each must be flushed for the new names to survive a
    /// crash.
    pub(super) new_entries: Vec<PathBuf>,
}

/// Create every missing component of `out`, returning the ones created.
///
/// Unlike `create_dir_all`, this reports what it made. Existing components,
/// including ancestor symlinks, are traversed as they are.
pub(super) fn create_dir_recording(out: &Path) -> Result<Vec<PathBuf>, CliError> {
    let usage = |message: String| CliError::usage(anyhow!(message));
    reject_pointless_parent_segment(out)?;
    let mut created = Vec::new();
    let mut path = PathBuf::new();
    for component in out.components() {
        path.push(component);
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => continue,
            Ok(_) => return Err(usage(format!("{} is not a directory", path.display()))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&path).map_err(|error| {
                    usage(format!(
                        "cannot create {}: {}",
                        path.display(),
                        error.kind()
                    ))
                })?;
                created.push(path.clone());
            }
            Err(error) => {
                return Err(usage(format!(
                    "cannot use {}: {}",
                    path.display(),
                    error.kind()
                )))
            }
        }
    }
    Ok(created)
}

/// Refuse a `..` that steps back out of a directory this run would create.
///
/// Components are created literally, so `--out a/../b` with no `a` would
/// leave an empty `a` behind. `..` cannot be collapsed lexically, because
/// `link/..` is the parent of the link's target.
fn reject_pointless_parent_segment(out: &Path) -> Result<(), CliError> {
    let mut path = PathBuf::new();
    let mut creating = false;
    for component in out.components() {
        if creating && component == std::path::Component::ParentDir {
            return Err(CliError::usage(anyhow!(
                "{} steps back out of a directory that does not exist yet, \
                 so creating it would leave an empty directory behind. Give \
                 --out a path whose `..` segments only follow directories \
                 that already exist, or write the destination out in full.",
                out.display()
            )));
        }
        path.push(component);
        if !creating && !path.exists() {
            creating = true;
        }
    }
    Ok(())
}

/// The parent directories of newly created ones, deepest first, deduplicated.
///
/// A directory's name lives in its parent, so these are the directories
/// whose entries changed. `Path::new("backup").parent()` is `Some("")`,
/// which cannot be opened, so it is mapped to `.`.
pub(super) fn parents_of(created: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut parents: Vec<PathBuf> = created
        .iter()
        .filter_map(|path| path.parent())
        .map(|parent| {
            if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            }
        })
        .collect();
    parents.reverse();
    parents.dedup();
    parents
}

/// What an existing output directory contains, as far as this command cares.
#[derive(Debug, Default, PartialEq, Eq)]
struct Contents {
    /// Entries that are not this command's leftovers.
    others: usize,
    /// Leftover temporary files from an interrupted or unlucky earlier run.
    leftovers: Vec<String>,
}

impl Contents {
    /// Whether the directory holds nothing at all.
    fn is_empty(&self) -> bool {
        self.others == 0 && self.leftovers.is_empty()
    }
}

/// Classify the entries of an existing output directory.
///
/// Leftover temporary files are counted separately because they are hidden,
/// so the directory looks empty to the user.
fn inspect_dir(dir: &Path) -> Result<Contents, CliError> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        CliError::usage(anyhow!("cannot read {}: {}", dir.display(), error.kind()))
    })?;
    let mut contents = Contents::default();
    for entry in entries {
        let entry = entry.map_err(|error| {
            CliError::usage(anyhow!("cannot read {}: {}", dir.display(), error.kind()))
        })?;
        let name = entry.file_name().to_string_lossy().to_string();
        if is_our_leftover(&name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            contents.leftovers.push(name);
        } else {
            contents.others += 1;
        }
    }
    Ok(contents)
}

/// Whether a name is one of THIS command's temporary files.
///
/// Matched exactly (prefix, sixteen hex digits, `.md`), so a user's own
/// `.otl-export-notes.md` is not blamed on an earlier export. The caller
/// also requires a regular file.
fn is_our_leftover(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(target::TEMP_PREFIX) else {
        return false;
    };
    let Some(hex) = rest.strip_suffix(".md") else {
        return false;
    };
    hex.len() == TEMP_HEX_DIGITS && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The error for an output directory that already holds something.
///
/// User content and this command's own leftovers get different advice.
fn not_empty_error(dir: &Path, contents: &Contents) -> CliError {
    if contents.others > 0 {
        return CliError::usage(anyhow!(
            "{} is not empty; pass --overwrite to export into it anyway",
            dir.display()
        ));
    }
    // A file name may hold any byte but NUL and `/`; quoting keeps each one
    // on one line.
    let named: Vec<String> = contents
        .leftovers
        .iter()
        .map(|name| text::quote(name))
        .collect();
    CliError::usage(anyhow!(
        "{} holds {} leftover temporary file(s) from an earlier export that \
         did not finish cleaning up: {}. They are hidden files, so the \
         directory looks empty. Delete them and run again; --overwrite \
         would leave them in place rather than replace them.",
        dir.display(),
        named.len(),
        named.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The directories `--out <path>` would flush, for a given set of
    /// components it had to create.
    fn flushed(created: &[&str]) -> Vec<String> {
        parents_of(created.iter().map(PathBuf::from).collect())
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    }

    #[test]
    fn a_bare_relative_out_flushes_the_working_directory() {
        // `Path::new("backup").parent()` is `Some("")`, not `None`.
        assert_eq!(flushed(&["backup"]), vec![".".to_string()]);
    }

    #[test]
    fn a_nested_relative_out_flushes_every_created_parent_deepest_first() {
        assert_eq!(
            flushed(&["a", "a/b", "a/b/c"]),
            vec!["a/b".to_string(), "a".to_string(), ".".to_string()],
            "each created directory's name lives in the one above it"
        );
    }

    #[test]
    fn a_dot_relative_out_names_the_working_directory_the_same_way() {
        // `./backup` and `backup` are the same directory, so they must
        // produce the same flush set.
        assert_eq!(flushed(&["./backup"]), vec![".".to_string()]);
    }

    #[test]
    fn an_absolute_out_flushes_up_to_the_first_directory_that_existed() {
        assert_eq!(
            flushed(&["/tmp/x", "/tmp/x/y"]),
            vec!["/tmp/x".to_string(), "/tmp".to_string()],
            "the pre-existing directory holds the name of the first new one"
        );
    }

    #[test]
    fn an_out_that_already_existed_flushes_nothing_extra() {
        assert!(flushed(&[]).is_empty());
    }

    #[test]
    fn repeated_parents_are_collapsed() {
        // Two siblings created in one directory need it flushed once.
        assert_eq!(
            flushed(&["a", "a/b", "a/c"]),
            vec!["a".to_string(), ".".to_string()]
        );
    }

    #[test]
    fn no_flush_target_is_ever_the_empty_path() {
        // An empty path can never be opened.
        for created in [
            vec!["backup"],
            vec!["a", "a/b"],
            vec!["./x", "./x/y"],
            vec!["/abs", "/abs/deep"],
        ] {
            for target in flushed(&created) {
                assert!(
                    !target.is_empty(),
                    "empty flush target from {created:?}: it can only fail"
                );
            }
        }
    }

    #[test]
    fn only_exact_temporary_names_count_as_our_leftovers() {
        assert!(is_our_leftover(".otl-export-0123456789abcdef.md"));
        assert!(is_our_leftover(".otl-export-ffffffffffffffff.md"));
        for name in [
            ".otl-export-notes.md",             // not hex
            ".otl-export-0123456789abcdef.txt", // not .md
            ".otl-export-0123456789abcde.md",   // 15 digits
            ".otl-export-0123456789abcdef0.md", // 17 digits
            ".otl-export-.md",                  // no digits
            "otl-export-0123456789abcdef.md",   // no leading dot
            "Alpha.md",
            "",
        ] {
            assert!(!is_our_leftover(name), "{name:?} was claimed as ours");
        }
    }

    #[test]
    fn a_hostile_leftover_name_cannot_carry_control_characters_into_the_message() {
        // A filename may contain any byte but NUL and `/`, and this one goes
        // into a message that reaches a terminal.
        let contents = Contents {
            others: 0,
            leftovers: vec![
                ".otl-export-\u{1b}]52;c;cGF5bG9hZA==\u{7}.md".to_string(),
                "second\nforged: line".to_string(),
            ],
        };
        let rendered = not_empty_error(Path::new("out"), &contents).to_string();
        assert!(!rendered.contains('\u{1b}'), "ESC survived: {rendered:?}");
        assert!(!rendered.contains('\u{7}'), "BEL survived: {rendered:?}");
        assert!(
            !rendered.contains('\n'),
            "a name forged a line break: {rendered:?}"
        );
    }

    #[test]
    fn ordinary_content_keeps_the_overwrite_advice() {
        let contents = Contents {
            others: 1,
            leftovers: Vec::new(),
        };
        let rendered = not_empty_error(Path::new("out"), &contents).to_string();
        assert!(rendered.contains("--overwrite"), "{rendered}");
        assert!(!rendered.contains("leftover"), "{rendered}");
    }

    #[test]
    fn a_parent_segment_after_a_missing_directory_is_refused() {
        // `--out a/../b` with no `a` would create `a`, step out of it and
        // leave it behind empty.
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("a").join("..").join("b");
        let error =
            create_dir_recording(&out).expect_err("a pointless parent segment must be refused");
        assert_eq!(error.code, crate::exit::ExitCode::Usage);
        assert!(error.to_string().contains("steps back out"), "{error}");
        // Nothing was created: the check runs before any mkdir.
        assert!(
            !dir.path().join("a").exists(),
            "an empty directory was left"
        );
        assert!(!dir.path().join("b").exists());
    }

    #[test]
    fn parent_segments_after_existing_directories_are_fine() {
        // `..` is only a problem when it follows something this run would
        // have to create. These shapes leave nothing behind.
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).unwrap();

        let out = existing.join("..").join("target");
        create_dir_recording(&out).expect("a `..` after an existing directory");
        assert!(dir.path().join("target").is_dir());

        // And a plain relative `..` at the front.
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let up = nested.join("..").join("sibling");
        create_dir_recording(&up).expect("a leading `..`");
        assert!(dir.path().join("sibling").is_dir());
    }
}
