//! What is allowed to hold credentials: permissions, file type, ownership,
//! and the directory around them.
//!
//! [`crate::auth::secret_file`] owns the read/write primitives. Nothing is
//! trusted by pathname: judgements are made about an already-open
//! descriptor, so a path swapped between check and use cannot get past.

use std::fs::{self, DirBuilder};
use std::path::Path;

use crate::auth::error::StoreError;
#[cfg(unix)]
use crate::auth::paths::{DIR_MODE, FORBIDDEN_MODE_BITS};
use crate::auth::secret_file::display;

/// Directory permission bits that make a credential directory unusable:
/// group- or other-write, which lets another user swap the credential file
/// or the refresh lock. Read access is fine (`~/.config` at 0755).
#[cfg(unix)]
const DIR_FORBIDDEN_WRITE_BITS: u32 = 0o022;

/// What the platform can say about a credential file's permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permissions {
    /// Unix: only the owner can read or write (no group/other bits).
    OwnerOnly {
        /// Rendered octal mode, e.g. `0600`.
        mode: String,
    },
    /// Unix: someone other than the owner has access.
    TooOpen {
        /// Rendered octal mode, e.g. `0644`.
        mode: String,
    },
    /// The file does not exist yet.
    Missing,
    /// Windows: POSIX permission bits do not exist on this platform.
    NotApplicable,
    /// Metadata could not be read.
    Unknown {
        /// I/O failure description.
        reason: String,
    },
}

impl Permissions {
    /// One line for `auth info` / `doctor`.
    pub fn describe(&self) -> String {
        match self {
            Self::OwnerOnly { mode } => format!("{mode} (owner read/write only)"),
            Self::TooOpen { mode } => {
                format!("{mode} - TOO OPEN, other users can read it; run `chmod 600` on it")
            }
            Self::Missing => "file does not exist yet".to_string(),
            Self::NotApplicable => "not applicable on Windows: this platform has no POSIX \
                 permission bits, so otl does not set any. Protection relies \
                 entirely on the per-user ACL of your profile directory."
                .to_string(),
            Self::Unknown { reason } => format!("could not be determined ({reason})"),
        }
    }

    /// Whether the file may be used as-is.
    pub fn usable(&self) -> bool {
        !matches!(self, Self::TooOpen { .. })
    }
}

/// Inspect the permissions of a credential file without reading it.
///
/// Does not follow symlinks, matching the read path's `O_NOFOLLOW`: a
/// dangling link must not report `Missing` for a path every read fails on.
pub fn permissions(path: &Path) -> Permissions {
    match fs::symlink_metadata(path) {
        // A link is never a credential file, whatever it points at.
        Ok(metadata) if metadata.file_type().is_symlink() => Permissions::Unknown {
            reason: "it is a symbolic link, and a credential file is never one".to_string(),
        },
        Ok(metadata) => classify(&metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Permissions::Missing,
        Err(error) => Permissions::Unknown {
            reason: error.to_string(),
        },
    }
}

/// Classify already-fetched metadata.
#[cfg(unix)]
pub(crate) fn classify(metadata: &fs::Metadata) -> Permissions {
    use std::os::unix::fs::MetadataExt;

    let mode = metadata.mode() & 0o777;
    let rendered = format!("{mode:04o}");
    if mode & FORBIDDEN_MODE_BITS == 0 {
        Permissions::OwnerOnly { mode: rendered }
    } else {
        Permissions::TooOpen { mode: rendered }
    }
}

/// Classify already-fetched metadata (Windows has no bits to classify).
#[cfg(not(unix))]
pub(crate) fn classify(_metadata: &fs::Metadata) -> Permissions {
    Permissions::NotApplicable
}

/// Create `dir` if needed, then require it to be safe to keep secrets in.
///
/// Only the final component is created owner-only; parents such as
/// `~/.config` are left alone. An existing directory is validated with
/// `require_private_dir`, never re-permissioned.
pub fn ensure_dir(dir: &Path) -> Result<(), StoreError> {
    if !dir.is_dir() {
        create_dir(dir)?;
    }
    require_private_dir(dir)
}

/// Create the directory chain, with owner-only bits on the last component.
fn create_dir(dir: &Path) -> Result<(), StoreError> {
    let failed = |error: std::io::Error| StoreError::Directory {
        path: display(dir),
        reason: error.to_string(),
    };
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
    }
    match dir_builder().create(dir) {
        Ok(()) => Ok(()),
        // Another process won the race; the directory is what matters.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(failed(error)),
    }
}

/// A `DirBuilder` that creates the directory owner-only.
///
/// Two `cfg` functions so the `mut` binding is not `unused_mut` on Windows.
#[cfg(unix)]
fn dir_builder() -> DirBuilder {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = DirBuilder::new();
    builder.mode(DIR_MODE);
    builder
}

/// A plain `DirBuilder`: Windows has no POSIX bits to ask for, and the
/// per-user profile ACL protects the directory.
#[cfg(not(unix))]
fn dir_builder() -> DirBuilder {
    DirBuilder::new()
}

/// Refuse a credential directory anyone but its owner can write to, or that
/// another user owns. Checked on the opened directory.
#[cfg(unix)]
pub fn require_private_dir(dir: &Path) -> Result<(), StoreError> {
    use std::fs::File;
    use std::os::unix::fs::MetadataExt;

    let handle = File::open(dir).map_err(|error| StoreError::Directory {
        path: display(dir),
        reason: error.to_string(),
    })?;
    let metadata = handle.metadata().map_err(|error| StoreError::Directory {
        path: display(dir),
        reason: error.to_string(),
    })?;
    if !metadata.is_dir() {
        return Err(StoreError::NotARegularFile {
            path: display(dir),
            kind: "not a directory",
        });
    }
    let us = rustix::process::geteuid().as_raw();
    if metadata.uid() != us {
        return Err(StoreError::ForeignOwner {
            path: display(dir),
            owner: metadata.uid(),
            us,
        });
    }
    let mode = metadata.mode() & 0o777;
    if mode & DIR_FORBIDDEN_WRITE_BITS != 0 {
        return Err(StoreError::DirectoryTooOpen {
            path: display(dir),
            mode: format!("{mode:04o}"),
        });
    }
    Ok(())
}

/// Windows has no POSIX bits; the per-user profile ACL governs this.
#[cfg(not(unix))]
pub fn require_private_dir(_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// The directory's octal mode, for health reports. [`require_private_dir`]
/// decides usability.
#[cfg(unix)]
pub fn directory_mode(dir: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(dir).ok()?;
    Some(format!("{:04o}", metadata.mode() & 0o777))
}

/// The directory's octal mode (Windows has none).
#[cfg(not(unix))]
pub fn directory_mode(_dir: &Path) -> Option<String> {
    None
}

/// Unix-only: the tests are about POSIX bits and symlinks. Gated on the
/// module so `use super::*` is not an unused import on Windows.
#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// `permissions` answers what the `O_NOFOLLOW` read path asks.
    #[test]
    fn a_symlink_is_never_classified_by_the_permissions_of_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.toml");
        std::fs::write(&target, b"x").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();

        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dangling = dir.path().join("dangling.toml");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();

        for path in [&link, &dangling] {
            match permissions(path) {
                Permissions::Unknown { reason } => {
                    assert!(reason.contains("symbolic link"), "{reason}");
                }
                other => panic!("a symlink must not be classified as {other:?}"),
            }
        }
        // The target itself, reached directly, is still judged normally.
        assert_eq!(
            permissions(&target),
            Permissions::OwnerOnly {
                mode: "0600".to_string()
            }
        );
        // And a path with nothing at all at it is still missing.
        assert_eq!(
            permissions(&dir.path().join("absent.toml")),
            Permissions::Missing
        );
    }
}
