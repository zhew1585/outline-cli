//! The filesystem side of `otl docs export`: every write into the output
//! tree goes through here.
//!
//! Content is written to a temporary file, fsynced, and only then given its
//! real name, so a destination never exists half-written. Without
//! `--overwrite` the name is taken with [`std::fs::hard_link`], which fails
//! if the name is taken (no-clobber, and collision detection for names the
//! filesystem treats as equal). With `--overwrite` it is
//! [`std::fs::rename`], which replaces a symlink rather than following it.
//!
//! The temporary file's identity comes from its open handle, and after
//! placement it is compared with what the destination names. That catches
//! a directory swapped mid-write even if the swap is reverted. It cannot
//! prevent the redirected write: that needs `openat`-style handles, which
//! the standard library does not expose. Windows has no identity to
//! compare, so there the check falls back to resolving the path.
//!
//! Directories are fsynced too, and the outcome is a
//! [`super::dir::Durability`] so an unflushable platform is reported.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::{Path, PathBuf};

use super::dir::{identity, identity_of_handle, Dir, FileId};

/// Prefix of the temporary file each document is written through.
///
/// Public so the command can recognize its own hidden leftovers in a
/// directory that otherwise looks empty.
pub const TEMP_PREFIX: &str = ".otl-export-";

/// A temporary file that removes itself unless it is explicitly kept.
///
/// The file is created with `create_new`, so the guard only ever removes a
/// file this run created.
struct TempFile {
    path: PathBuf,
    file: Option<std::fs::File>,
    /// Identity taken from the open handle at creation time.
    id: Option<FileId>,
    keep: bool,
}

impl TempFile {
    /// Create a new temporary file in `dir`, failing if the name is taken.
    fn create(dir: &Path, name: &str) -> std::io::Result<Self> {
        let path = dir.join(name);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let id = identity_of_handle(&file);
        Ok(Self {
            path,
            file: Some(file),
            id,
            keep: false,
        })
    }

    /// Write the content and flush it all the way to disk.
    ///
    /// fsync before the file is given its real name, so a power loss cannot
    /// leave an empty document behind.
    fn fill(&mut self, content: &str) -> std::io::Result<()> {
        use std::io::Write;

        let Some(file) = self.file.as_mut() else {
            return Err(std::io::Error::other("the temporary file is closed"));
        };
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        // Windows will not rename an open file. On Unix the handle stays, so
        // the inode number cannot be reused by a file swapped in at this
        // path, which `remove` would then delete as ours.
        #[cfg(not(unix))]
        {
            self.file = None;
        }
        Ok(())
    }

    /// Remove the temporary file, but only if the path still names it.
    ///
    /// Someone with write access could replace it at the same name, so
    /// removal is by identity. Without identities it removes by path rather
    /// than leave a copy of the document behind.
    fn remove(&mut self) -> std::io::Result<()> {
        self.keep = true;
        // Decided before the handle is dropped, which would free the inode
        // number for reuse.
        let is_ours = match (self.id, identity(&self.path)) {
            (Some(mine), Some(current)) => mine == current,
            (Some(_), None) => false,
            _ => true,
        };
        self.file = None;
        if is_ours {
            std::fs::remove_file(&self.path)
        } else {
            Ok(())
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let _ = self.remove();
    }
}

/// Names the temporary files of one export run.
///
/// The names are unpredictable, so nobody can occupy one in advance.
pub struct TempNames {
    /// Keyed hasher, seeded once from the operating system.
    state: RandomState,
    counter: u64,
}

impl TempNames {
    /// A fresh namer whose sequence cannot be predicted from outside.
    ///
    /// `RandomState` is keyed by the operating system, so sequences are
    /// unguessable; the counter keeps names unique within a run.
    pub fn new() -> Self {
        Self {
            state: RandomState::new(),
            counter: 0,
        }
    }

    /// The next temporary file name.
    fn next(&mut self, extension: &str) -> String {
        self.counter += 1;
        let mut hasher = self.state.build_hasher();
        hasher.write_u64(self.counter);
        format!("{TEMP_PREFIX}{:016x}.{extension}", hasher.finish())
    }
}

impl Default for TempNames {
    fn default() -> Self {
        Self::new()
    }
}

/// The outcome of publishing one document.
#[derive(Debug)]
pub struct Written {
    /// Where it was published.
    pub path: PathBuf,
    /// Identity of the file that was published, from the handle this call
    /// held. `None` on platforms without identities.
    pub id: Option<FileId>,
    /// A temporary file that could not be removed after a successful
    /// publish. It is a hidden full copy, so the caller must surface it.
    pub stray: Option<PathBuf>,
}

/// Write one file into `dir`.
///
/// The content lands complete or not at all. The returned identity lets the
/// caller confirm the landing with `confirm_landing`.
pub fn write_atomically(
    dir: &Dir,
    file_name: &str,
    extension: &str,
    names: &mut TempNames,
    content: &str,
    overwrite: bool,
) -> Result<Written, String> {
    dir.verify()?;
    let dest = dir.path().join(file_name);

    let mut temp = TempFile::create(dir.path(), &names.next(extension))
        .map_err(|error| format!("cannot create a temporary file: {}", error.kind()))?;
    temp.fill(content)
        .map_err(|error| format!("cannot write the file: {}", error.kind()))?;
    let id = temp.id;

    let stray = if overwrite {
        replace(&mut temp, &dest)?
    } else {
        link_exclusively(&mut temp, &dest)?
    };
    Ok(Written {
        path: dest,
        id,
        stray,
    })
}

/// Give the temporary file its real name, replacing whatever is there.
///
/// The destination either becomes the new file or stays as it was; a
/// symlink there is replaced, not followed.
fn replace(temp: &mut TempFile, dest: &Path) -> Result<Option<PathBuf>, String> {
    std::fs::rename(&temp.path, dest)
        .map_err(|error| format!("cannot place the file: {}", error.kind()))?;
    // Renamed away: nothing left for the guard to remove.
    temp.keep = true;
    Ok(None)
}

/// Give the temporary file its real name, failing if the name is taken.
///
/// Also the collision check for names the filesystem treats as equal.
/// Returns the temporary path when it could not be unlinked afterwards.
fn link_exclusively(temp: &mut TempFile, dest: &Path) -> Result<Option<PathBuf>, String> {
    match std::fs::hard_link(&temp.path, dest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(
                "a file already exists at this path; pass --overwrite to replace it".to_string(),
            )
        }
        Err(error) => return Err(format!("cannot place the file: {}", error.kind())),
    }
    Ok(temp.remove().err().map(|_| temp.path.clone()))
}

/// Confirm that `dest` names the file that was just written.
///
/// Compares filesystem identities, not paths, so a swap reverted before
/// the check is still caught. Without identities it falls back to checking
/// the resolved path is inside `root`, which only catches a swap left in
/// place.
pub fn confirm_landing(root: &Path, dest: &Path, written: Option<FileId>) -> Result<(), String> {
    let Some(expected) = written else {
        let resolved = std::fs::canonicalize(dest).map_err(|error| {
            format!(
                "cannot confirm where the file was written: {}",
                error.kind()
            )
        })?;
        if !resolved.starts_with(root) {
            return Err(REDIRECTED.to_string());
        }
        return Ok(());
    };
    match identity(dest) {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(REDIRECTED.to_string()),
    }
}

/// Reported when a written file is not where it was supposed to go.
const REDIRECTED: &str = "the file was not written where it should have been: a directory in \
     the path was replaced while the export was running";

/// The filesystem identity of a file that already exists at `path`.
///
/// Lets `--overwrite` notice, before the write, that two documents would
/// land on one directory entry.
pub fn existing_identity(path: &Path) -> Option<FileId> {
    identity(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::commands::docs::dir::identity;

    fn names() -> TempNames {
        TempNames::new()
    }

    /// Every entry of a directory, sorted, as plain names.
    fn entries(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn writes_content_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        let written =
            write_atomically(&target, "a.md", "md", &mut names(), "body\n", false).unwrap();
        assert_eq!(std::fs::read_to_string(&written.path).unwrap(), "body\n");
        assert!(written.stray.is_none(), "a temporary file survived");
        assert_eq!(entries(dir.path()), vec!["a.md".to_string()]);
    }

    #[test]
    fn the_destination_never_exists_empty() {
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        let mut namer = names();
        write_atomically(&target, "a.md", "md", &mut namer, "whole\n", false).unwrap();
        assert_eq!(entries(dir.path()), vec!["a.md".to_string()]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "whole\n"
        );
    }

    #[test]
    fn refuses_an_existing_destination_without_overwrite() {
        // `hard_link` fails when the name is taken.
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        let mut namer = names();
        write_atomically(&target, "a.md", "md", &mut namer, "first", false).unwrap();
        let error =
            write_atomically(&target, "a.md", "md", &mut namer, "second", false).unwrap_err();
        assert!(error.contains("--overwrite"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "first",
            "the first writer's content was replaced"
        );
        // And the refused attempt left nothing behind.
        assert_eq!(entries(dir.path()), vec!["a.md".to_string()]);
    }

    #[test]
    fn overwrite_replaces_the_content() {
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        std::fs::write(dir.path().join("a.md"), "stale").unwrap();
        write_atomically(&target, "a.md", "md", &mut names(), "fresh", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "fresh"
        );
        assert_eq!(entries(dir.path()), vec!["a.md".to_string()]);
    }

    #[test]
    fn a_failed_placement_leaves_the_old_content_and_no_debris() {
        // The destination is a directory, so neither rename nor link can
        // succeed.
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        std::fs::create_dir(dir.path().join("a.md")).unwrap();
        std::fs::write(dir.path().join("a.md").join("keep"), "keep").unwrap();
        assert!(write_atomically(&target, "a.md", "md", &mut names(), "x", true).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md").join("keep")).unwrap(),
            "keep",
            "the pre-existing directory was damaged"
        );
        assert_eq!(entries(dir.path()), vec!["a.md".to_string()]);
    }

    #[test]
    fn a_pre_existing_file_is_never_deleted_by_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        let bystander = dir.path().join("someone-elses-file");
        std::fs::write(&bystander, "not mine").unwrap();

        let mut namer = names();
        for index in 0..5 {
            write_atomically(
                &target,
                &format!("{index}.md"),
                "md",
                &mut namer,
                "x",
                false,
            )
            .unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&bystander).unwrap(),
            "not mine",
            "a file belonging to someone else was removed"
        );
    }

    #[test]
    fn an_occupied_temporary_name_does_not_destroy_the_occupant() {
        // The namer is seeded per instance, so it reproduces the name.
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        let mut namer = names();
        let taken = namer.next("md");
        std::fs::write(dir.path().join(&taken), "occupied").unwrap();

        // Rewind so the next call produces the same name.
        namer.counter -= 1;
        let error = write_atomically(&target, "a.md", "md", &mut namer, "x", false).unwrap_err();
        assert!(error.contains("temporary file"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&taken)).unwrap(),
            "occupied",
            "the occupying file was deleted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_temporary_file_replaced_after_creation_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let name = names().next("md");
        let temp_path = dir.path().join(&name);
        let mut guard = TempFile::create(dir.path(), &name).unwrap();
        guard.fill("ours").unwrap();

        // The attacker swaps the file out from under the guard.
        std::fs::remove_file(&temp_path).unwrap();
        std::fs::write(&temp_path, "someone else's file").unwrap();

        drop(guard);
        assert_eq!(
            std::fs::read_to_string(&temp_path).unwrap(),
            "someone else's file",
            "the guard deleted a file it did not create"
        );
    }

    #[test]
    fn a_temporary_file_the_guard_created_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut namer = names();
        let name = namer.next("md");
        let temp_path = dir.path().join(&name);
        {
            let mut guard = TempFile::create(dir.path(), &name).unwrap();
            guard.fill("ours").unwrap();
            assert!(temp_path.exists());
        }
        assert!(!temp_path.exists(), "the temporary file was left behind");
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_that_fails_is_reported_rather_than_swallowed() {
        // The returned error is what becomes `Written::stray`.
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let mut guard = TempFile::create(&work, ".otl-export-test.md").unwrap();
        guard.fill("body").unwrap();

        // A directory with no write permission refuses the unlink.
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = guard.remove();
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();

        if std::fs::metadata(work.join(".otl-export-test.md")).is_err() {
            // Running as root, where permissions do not apply.
            return;
        }
        assert!(
            outcome.is_err(),
            "a failed removal was reported as success, so the leftover copy \
             would never be mentioned"
        );
    }

    #[test]
    fn temporary_names_are_hidden_and_unpredictable() {
        let mut namer = names();
        let first = namer.next("md");
        let second = namer.next("md");
        assert_ne!(first, second);
        assert!(first.starts_with('.'), "{first}");
        assert!(first.ends_with(".md"), "{first}");
        // Two namers must not agree.
        let other = names().next("md");
        assert_ne!(first, other);
        // And the pid must not be readable out of the name.
        assert!(
            !first.contains(&std::process::id().to_string()),
            "{first} exposes the pid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn landing_is_confirmed_by_identity_not_by_the_path() {
        // The file was written elsewhere and the directory put back:
        // `root/a.md` resolves inside the root, but to a different file.
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();

        // Stands in for the file this run wrote.
        let elsewhere = root.join("elsewhere.md");
        std::fs::write(&elsewhere, "the document that was really written").unwrap();
        let written = identity(&elsewhere);

        let dest = root.join("a.md");
        std::fs::write(&dest, "an older file that was here all along").unwrap();

        if written.is_some() {
            let error = confirm_landing(&root, &dest, written)
                .expect_err("a destination naming another file must be rejected");
            assert!(error.contains("not written where"), "{error}");
        }
        confirm_landing(&root, &elsewhere, written).expect("the file it really is");
    }

    #[test]
    fn a_destination_that_vanished_is_not_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let gone = root.join("gone.md");
        std::fs::write(&gone, "x").unwrap();
        let written = identity(&gone);
        std::fs::remove_file(&gone).unwrap();
        assert!(confirm_landing(&root, &gone, written).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn without_identities_landing_falls_back_to_resolving_the_path() {
        // The Windows path, exercised here by passing `None`: weaker, but
        // it still catches a symlink that is left in place.
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(outer.path()).unwrap().join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = outer.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("a.md"), "escaped").unwrap();
        symlink(&outside, root.join("link")).unwrap();

        std::fs::write(root.join("a.md"), "inside").unwrap();
        confirm_landing(&root, &root.join("a.md"), None).expect("a file inside the root");
        let error = confirm_landing(&root, &root.join("link").join("a.md"), None).unwrap_err();
        assert!(error.contains("not written where"), "{error}");
    }

    #[test]
    fn a_replaced_directory_is_reported_rather_than_written_into() {
        let outer = tempfile::tempdir().unwrap();
        let path = outer.path().join("dir");
        std::fs::create_dir(&path).unwrap();
        let target = Dir::open(path.clone()).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        let result = write_atomically(&target, "a.md", "md", &mut names(), "x", false);
        if cfg!(unix) {
            let error = result.unwrap_err();
            assert!(error.contains("replaced"), "{error}");
        }
    }
}
