//! The output directory of an export, pinned to the entry it named when it
//! was opened so a swapped directory becomes a reported failure instead of
//! a silent redirect. Pinning is not locking (see [`super::target`]).

use std::path::{Path, PathBuf};

/// The filesystem identity of a file or directory.
///
/// A missing identity means "not available on this platform", never
/// "different", and no guarantee may be reported from it.
///
/// Linux reuses a freed inode number immediately, so `(dev, ino)` is only
/// trustworthy while the file is held open (see [`Dir::open`]). Change time
/// is left out because every write moves it.
pub type FileId = (u64, u64);

/// The identity of whatever `path` names right now.
pub(super) fn identity(path: &Path) -> Option<FileId> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    identity_of(&metadata)
}

/// The identity of an OPEN file, taken from its handle.
///
/// No path is consulted, so nothing done to the directory can redirect it.
pub(super) fn identity_of_handle(file: &std::fs::File) -> Option<FileId> {
    identity_of(&file.metadata().ok()?)
}

/// Open a directory so its inode stays allocated while we hold the handle.
///
/// Windows needs a backup-semantics flag the standard library does not
/// expose, so there the pin keeps no handle; it has no identity to pin
/// either (see [`identity_of`]).
#[cfg(unix)]
fn open_directory(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[cfg(not(unix))]
fn open_directory(path: &Path) -> std::io::Result<std::fs::File> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "opening a directory handle needs an API the standard library does not expose here",
    ))
}

/// Pull the identity out of metadata, where the platform has one.
fn identity_of(metadata: &std::fs::Metadata) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        // Windows exposes a file index only through an unstable std API.
        let _ = metadata;
        None
    }
}

/// Whether a directory's entries were actually flushed to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Each variant is built on only one side of the `cfg` in `flush_directory`,
// hence the per-target `allow`s.
pub enum Durability {
    /// The directory's entries were fsynced.
    #[cfg_attr(not(unix), allow(dead_code))]
    Flushed,
    /// This platform cannot flush a directory through the standard library.
    #[cfg_attr(unix, allow(dead_code))]
    Unconfirmed,
}

/// A directory of the output tree, pinned to the entry it named when it was
/// opened.
#[derive(Debug, Clone)]
pub struct Dir {
    path: PathBuf,
    /// Identity at open time, when the platform exposes one.
    id: Option<FileId>,
    /// The open directory, held so its inode, and so `id`, cannot be reused
    /// while the pin lives. Never read. `Arc` so every clone keeps it.
    #[allow(dead_code)]
    held: Option<std::sync::Arc<std::fs::File>>,
}

impl Dir {
    /// Pin an existing real directory.
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("cannot inspect the directory: {}", error.kind()))?;
        if !metadata.file_type().is_dir() {
            return Err("the export directory is not a directory".to_string());
        }
        // Opened before the identity is read, so the number recorded belongs
        // to an inode this process is already holding.
        let held = open_directory(&path).ok().map(std::sync::Arc::new);
        let id = held
            .as_deref()
            .and_then(identity_of_handle)
            .or_else(|| identity(&path));
        Ok(Self { path, id, held })
    }

    /// The directory's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-check that this path still names the directory that was pinned.
    ///
    /// Called before every write and again at flush time, which covers a
    /// swap after the last write.
    pub fn verify(&self) -> Result<(), String> {
        let metadata = std::fs::symlink_metadata(&self.path)
            .map_err(|error| format!("the target directory is gone: {}", error.kind()))?;
        if !metadata.file_type().is_dir() {
            return Err("the target directory was replaced by a file or symlink".to_string());
        }
        match (self.id, identity(&self.path)) {
            (Some(pinned), Some(current)) if pinned != current => {
                Err("the target directory was replaced since the export started".to_string())
            }
            _ => Ok(()),
        }
    }

    /// Create (or accept) a subdirectory and pin it.
    ///
    /// `create_dir` is used rather than `create_dir_all` so nothing is ever
    /// created *through* a link, an existing entry is accepted only when it
    /// is a real directory, and the resolved path must still be inside
    /// `root`.
    pub fn child(&self, root: &Path, name: &str) -> Result<Self, String> {
        self.verify()?;
        let path = self.path.join(name);
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                    format!("cannot inspect the target directory: {}", error.kind())
                })?;
                if !metadata.file_type().is_dir() {
                    return Err(
                        "a symlink or file already occupies the target directory".to_string()
                    );
                }
            }
            Err(error) => return Err(format!("cannot create the directory: {}", error.kind())),
        }
        let resolved = std::fs::canonicalize(&path)
            .map_err(|error| format!("cannot resolve the directory: {}", error.kind()))?;
        if !resolved.starts_with(root) {
            return Err("the directory resolves outside the export directory".to_string());
        }
        Self::open(path)
    }

    /// Flush this directory's entries to disk, re-verifying it first.
    ///
    /// A file's `sync_all` does not make its directory entry durable, so
    /// the directory is flushed too. Returns [`Durability::Unconfirmed`]
    /// where that is impossible.
    pub fn sync(&self) -> Result<Durability, String> {
        self.verify()?;
        flush_directory(&self.path)
    }
}

/// Flush one directory's entries to disk.
///
/// Also used for created ancestors, since a directory's name lives in its
/// parent.
pub fn flush_directory(path: &Path) -> Result<Durability, String> {
    #[cfg(unix)]
    {
        std::fs::File::open(path)
            .and_then(|dir| dir.sync_all())
            .map(|()| Durability::Flushed)
            .map_err(|error| format!("cannot flush the directory: {}", error.kind()))
    }
    #[cfg(not(unix))]
    {
        // No directory handle through the standard library: report the gap
        // rather than claim success.
        let _ = path;
        Ok(Durability::Unconfirmed)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_recreated_directory_no_longer_verifies() {
        // Same path; the held handle keeps the old inode from being reused.
        let outer = tempfile::tempdir().unwrap();
        let path = outer.path().join("dir");
        std::fs::create_dir(&path).unwrap();
        let target = Dir::open(path.clone()).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        if cfg!(unix) {
            let error = target.verify().unwrap_err();
            assert!(error.contains("replaced"), "{error}");
        }
    }

    /// Why [`Dir`] keeps the directory open: without the held handle, Linux
    /// gives the recreated directory the pinned inode number.
    #[test]
    #[cfg(unix)]
    fn a_pinned_directory_keeps_its_inode_from_being_reused() {
        let outer = tempfile::tempdir().unwrap();
        let path = outer.path().join("dir");
        std::fs::create_dir(&path).unwrap();

        let pinned = Dir::open(path.clone()).unwrap();
        let pinned_id = pinned.id.expect("unix exposes an identity");

        std::fs::remove_dir(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let replacement = identity(&path).expect("unix exposes an identity");

        assert_ne!(
            pinned_id, replacement,
            "the replacement was given the pinned inode, so the pin cannot \
             tell them apart - the open handle is what has to prevent this"
        );
        // The pin must outlive the comparison.
        assert!(pinned.verify().is_err());
    }

    #[test]
    fn a_directory_replaced_by_a_file_is_reported() {
        let outer = tempfile::tempdir().unwrap();
        let path = outer.path().join("dir");
        std::fs::create_dir(&path).unwrap();
        let target = Dir::open(path.clone()).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "not a directory").unwrap();
        let error = target.verify().unwrap_err();
        assert!(error.contains("replaced"), "{error}");
    }

    #[test]
    fn syncing_verifies_the_directory_too() {
        // Covers a directory swapped after the last write into it.
        let outer = tempfile::tempdir().unwrap();
        let path = outer.path().join("dir");
        std::fs::create_dir(&path).unwrap();
        let target = Dir::open(path.clone()).unwrap();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "swapped").unwrap();
        assert!(target.sync().is_err(), "sync accepted a swapped directory");
    }

    #[test]
    fn opening_a_file_as_a_directory_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "x").unwrap();
        assert!(Dir::open(path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_child_directory_that_resolves_outside_the_root_is_refused() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = outer.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, root.join("escape")).unwrap();

        let target = Dir::open(root.clone()).unwrap();
        let error = target.child(&root, "escape").unwrap_err();
        assert!(
            error.contains("symlink") || error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn a_child_directory_inside_the_root_is_accepted_and_reusable() {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let canonical = std::fs::canonicalize(&root).unwrap();
        let target = Dir::open(canonical.clone()).unwrap();
        let child = target.child(&canonical, "sub").unwrap();
        assert!(child.path().ends_with("sub"));
        assert!(target.child(&canonical, "sub").is_ok());
    }

    #[test]
    fn syncing_a_directory_succeeds_or_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let target = Dir::open(dir.path().to_path_buf()).unwrap();
        target.sync().expect("syncing the output directory");
    }
}
