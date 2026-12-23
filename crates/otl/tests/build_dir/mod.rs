//! Where cargo put the rlibs it built for the current test.
//!
//! Split out of `config_isolation.rs`, whose probes compile code against
//! those rlibs by hand: finding them depends on cargo's build-dir layout,
//! which is a different concern from what the probes check.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The dirs holding the rlibs cargo built for this test, under either
/// build-dir layout: older cargo keeps every unit in one `deps/` beside the
/// binary, newer cargo (seen in 1.100) gives each unit its own
/// `build/<pkg>/<hash>/out/`. Both are collected, since the MSRV is old
/// enough to use the first and a target dir shared across toolchains can
/// hold both.
pub fn dependency_dirs() -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let exe = Path::new(env!("CARGO_BIN_EXE_otl"));
        let profile = exe
            .ancestors()
            .skip(1)
            .find(|dir| dir.join("deps").is_dir() || dir.join("build").is_dir())
            .unwrap_or_else(|| panic!("no cargo build dir above {}", exe.display()));
        let mut dirs: Vec<PathBuf> = vec![profile.join("deps")];
        for package in subdirs(&profile.join("build")) {
            dirs.extend(subdirs(&package).into_iter().map(|unit| unit.join("out")));
        }
        dirs.retain(|dir| dir.is_dir());
        dirs
    })
}

/// The directories directly inside `dir`; none if it does not exist.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// `-L dependency=<dir>` for every dependency dir, so rustc can resolve the
/// transitive crates behind each `--extern`.
pub fn dependency_search_args() -> Vec<String> {
    dependency_dirs()
        .iter()
        .flat_map(|dir| ["-L".to_string(), format!("dependency={}", dir.display())])
        .collect()
}

/// Every rlib matching `prefix`, newest first.
pub fn rlib_candidates(prefix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = dependency_dirs()
        .iter()
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".rlib"))
        })
        .collect();
    found.sort_by_key(|path| {
        std::cmp::Reverse(
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok(),
        )
    });
    assert!(
        !found.is_empty(),
        "no {prefix}*.rlib in {:?}",
        dependency_dirs()
    );
    found
}
