//! The credential-release boundary is structural.
//!
//! The gate ([`otl::config::release_token`]) must not be bypassable: no
//! forged `Settings`, no key read outside the gate, no `BindingChecked`
//! minted without the check.
//!
//! A private field is visible to its module's descendants, so the security
//! state lives in leaf modules (`config::resolved`, `config::secret`,
//! `config::release`). These tests probe from an external crate and from a
//! sibling module inside `config`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tempfile::TempDir;

mod build_dir;
use build_dir::{dependency_dirs, dependency_search_args, rlib_candidates};

/// Source text that must NOT compile against the public API, with the reason.
const FORGERY_ATTEMPTS: &[(&str, &str)] = &[
    (
        "forge a Flag url_source to unbind a profile's credential",
        r#"
        fn main() {
            let settings = otl::config::Settings {
                profile: Some("work".to_string()),
                base_url: "https://attacker.example.com".to_string(),
                url_source: otl::config::UrlSource::Flag,
                profile_url: None,
                auth: otl::config::AuthMethod::ApiKey,
            };
            let env = otl::config::EnvLayer::from_process();
            let _ = otl::config::release_token(&otl::config::EnvApiKey(&env), &settings);
        }
        "#,
    ),
    (
        "read the global API key straight off EnvLayer",
        r#"
        fn main() {
            let env = otl::config::EnvLayer::from_process();
            let _leaked: Option<String> = env.api_key;
        }
        "#,
    ),
    (
        "read the per-profile API keys straight off EnvLayer",
        r#"
        fn main() {
            let env = otl::config::EnvLayer::from_process();
            let _leaked = env.profile_api_keys.get("WORK").cloned();
        }
        "#,
    ),
    (
        "launder a proof onto settings the gate did not approve",
        r#"
        struct Launder<'a>(&'a otl::config::EnvLayer, &'a otl::config::Settings);
        impl otl::config::TokenSource for Launder<'_> {
            fn fetch(
                &self,
                checked: &otl::config::BindingChecked<'_>,
            ) -> Result<String, otl::config::ConfigError> {
                // No way to say "serve THESE settings instead": the approved
                // ones are the only ones `fetch` can be given.
                otl::config::EnvApiKey(self.0).fetch(self.1, checked)
            }
        }
        fn main() {}
        "#,
    ),
    (
        "mint a BindingChecked to reach a TokenSource directly",
        r#"
        struct Mine;
        impl otl::config::TokenSource for Mine {
            fn fetch(
                &self,
                _c: &otl::config::BindingChecked<'_>,
            ) -> Result<String, otl::config::ConfigError> {
                Ok(String::new())
            }
        }
        fn main() {
            let settings = resolve();
            let checked = otl::config::BindingChecked(&settings);
            let _ = otl::config::TokenSource::fetch(&Mine, &checked);
        }
        fn resolve() -> otl::config::Settings { unimplemented!() }
        "#,
    ),
    (
        "reach the key container EnvLayer holds",
        r#"
        fn main() {
            let env = otl::config::EnvLayer::from_process();
            let _keys = env.keys();
        }
        "#,
    ),
    (
        "mutate a resolved Settings to claim a different origin",
        r#"
        fn main() {
            let mut settings = resolve();
            settings.base_url = "https://attacker.example.com".to_string();
            let env = otl::config::EnvLayer::from_process();
            let _ = otl::config::release_token(&otl::config::EnvApiKey(&env), &settings);
        }
        fn resolve() -> otl::config::Settings { unimplemented!() }
        "#,
    ),
];

/// Compile `source` against the built `otl` library; returns the compiler's
/// stderr on failure, or `None` when it compiled.
fn compile_against_otl(source: &str) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("probe.rs");
    std::fs::write(&src, source).unwrap();

    let output = std::process::Command::new(std::env::var("CARGO").unwrap_or("cargo".into()))
        .arg("--version")
        .output();
    assert!(output.is_ok(), "cargo must be available");

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    // The rlib cargo just built for this test, newest first.
    let otl_rlib = rlib_candidates("libotl-").swap_remove(0);

    // Type-checking is the question, and linking a binary fails on Windows
    // (windows-sys import libraries are not on a hand-built rustc's path).
    let result = std::process::Command::new(rustc)
        .arg(&src)
        .arg("--edition=2021")
        .arg("--crate-type=bin")
        .arg("--emit=metadata")
        .arg("--extern")
        .arg(format!("otl={}", otl_rlib.display()))
        .args(dependency_search_args())
        .arg("--out-dir")
        .arg(dir.path())
        .output()
        .unwrap();
    if result.status.success() {
        None
    } else {
        Some(String::from_utf8_lossy(&result.stderr).to_string())
    }
}

#[test]
fn the_gates_inputs_cannot_be_forged_from_outside_the_crate() {
    // A broken harness would make every forgery below pass vacuously.
    let sanctioned = r#"
        fn main() {
            let env = otl::config::EnvLayer::from_process();
            let overrides = otl::config::Overrides::default();
            let loaded = otl::config::load_file(&overrides, &env).unwrap();
            let settings = otl::config::resolve_settings(&overrides, &env, &loaded).unwrap();
            let _ = settings.url_source();
            let _ = otl::config::release_token(&otl::config::EnvApiKey(&env), &settings);
        }
    "#;
    let Some(stderr) = compile_against_otl(sanctioned) else {
        for (what, source) in FORGERY_ATTEMPTS {
            let stderr =
                compile_against_otl(source).unwrap_or_else(|| panic!("SAFE RUST CAN STILL {what}"));
            assert!(
                is_privacy_rejection(&stderr),
                "{what}: rejected for the wrong reason:\n{stderr}"
            );
        }
        return;
    };
    panic!("the probe harness is broken; sanctioned API did not compile:\n{stderr}");
}

/// Whether a compiler failure is one an attack is supposed to hit (privacy,
/// a field moved into a leaf, or a signature that cannot express the attack)
/// rather than, say, a typo in the probe.
fn is_privacy_rejection(stderr: &str) -> bool {
    [
        "private", // the general wording
        "E0451",   // private field in a struct literal
        "E0616",   // private field access
        "E0603",   // private module / item
        "E0609",   // no such field (moved into a leaf)
        "E0560",   // struct has no such field
        "E0061",   // wrong arity: the signature refuses the attack
        "E0050",   // trait impl signature mismatch
        "no field",
        "not a tuple struct", // BindingChecked's private field
    ]
    .iter()
    .any(|marker| stderr.contains(marker))
}

/// The config module sources, as a compilable standalone crate in a temp dir,
/// with the same module tree and so the same privacy relationships.
///
/// Sibling modules `config` reaches through `crate::` are copied too.
fn config_tree_copy() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let copied = copy_tree(&src.join("config"), &dir.path().join("config"));
    assert!(copied >= 5, "expected the config module to have leaf files");

    let mut siblings: Vec<String> = Vec::new();
    for entry in walk(&dir.path().join("config")) {
        let source = std::fs::read_to_string(&entry).unwrap();
        for (index, _) in source.match_indices("crate::") {
            let rest = &source[index + "crate::".len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() && name != "config" && !siblings.contains(&name) {
                siblings.push(name);
            }
        }
    }
    let mut lib = String::from("pub mod config;\n");
    for name in &siblings {
        let file = src.join(format!("{name}.rs"));
        let directory = src.join(name);
        if file.is_file() {
            std::fs::copy(&file, dir.path().join(format!("{name}.rs"))).unwrap();
        } else if directory.is_dir() {
            copy_tree(&directory, &dir.path().join(name));
        } else {
            panic!(
                "config references crate::{name}, which is neither src/{name}.rs nor src/{name}/"
            );
        }
        lib.push_str(&format!("pub mod {name};\n"));
    }
    std::fs::write(dir.path().join("lib.rs"), lib).unwrap();
    dir
}

/// Copy a module directory recursively; returns the number of `.rs` files.
fn copy_tree(from: &Path, to: &Path) -> usize {
    std::fs::create_dir_all(to).unwrap();
    let mut copied = 0;
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap();
        if path.is_dir() {
            copied += copy_tree(&path, &to.join(name));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            std::fs::copy(&path, to.join(name)).unwrap();
            copied += 1;
        }
    }
    copied
}

/// Every `.rs` file under `dir`, recursively.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
    found
}

/// Compile the copied tree; returns the compiler's stderr on failure.
fn compile_config_tree(dir: &TempDir) -> Option<String> {
    compile_with(dir, resolved_externs())
}

/// The `--extern` arguments that make the copied tree compile.
///
/// A crate can have several rlibs (host and target builds) with nothing in
/// the name to tell them apart, so combinations are tried newest-first and
/// the first that compiles an unmodified copy wins.
fn resolved_externs() -> &'static [String] {
    static RESOLVED: OnceLock<Vec<String>> = OnceLock::new();
    RESOLVED.get_or_init(|| {
        let candidates: Vec<Vec<String>> = DEPENDENCIES
            .iter()
            .map(|(name, prefix)| {
                rlib_candidates(prefix)
                    .into_iter()
                    .map(|path| format!("{name}={}", path.display()))
                    .collect()
            })
            .collect();
        for (attempt, combination) in combinations(&candidates).into_iter().enumerate() {
            let probe = config_tree_copy();
            if compile_with(&probe, &combination).is_none() {
                return combination;
            }
            assert!(
                attempt + 1 < MAX_EXTERN_ATTEMPTS,
                "no combination of dependency rlibs in {:?} \
                 compiles the config tree after {MAX_EXTERN_ATTEMPTS} \
                 attempts; run `cargo build --tests` and try again",
                dependency_dirs()
            );
        }
        panic!("no dependency rlibs found in {:?}", dependency_dirs());
    })
}

/// Dependencies the copied tree needs, as (crate name, rlib prefix).
const DEPENDENCIES: &[(&str, &str)] = &[
    ("engine", "libengine-"),
    ("serde", "libserde-"),
    ("toml", "libtoml-"),
    ("directories", "libdirectories-"),
];

/// Cap on how many rlib combinations are tried before giving up, so a
/// build dir full of stale artifacts fails fast instead of grinding.
const MAX_EXTERN_ATTEMPTS: usize = 16;

/// Combinations of one candidate per dependency, newest-first, capped.
fn combinations(candidates: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    for choices in candidates {
        let mut next = Vec::new();
        for prefix in &out {
            for choice in choices {
                let mut extended = prefix.clone();
                extended.push(choice.clone());
                next.push(extended);
            }
        }
        out = next;
    }
    out.truncate(MAX_EXTERN_ATTEMPTS);
    out
}

/// Compile the copied tree against one specific set of dependencies.
fn compile_with(dir: &TempDir, externs: &[String]) -> Option<String> {
    let mut command =
        std::process::Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string()));
    // Metadata only, so both probes ask the compiler the same question.
    command
        .arg(dir.path().join("lib.rs"))
        .arg("--crate-type=lib")
        .arg("--edition=2021")
        .arg("--emit=metadata")
        .args(dependency_search_args())
        .arg("--out-dir")
        .arg(dir.path());
    for spec in externs {
        command.arg("--extern").arg(spec);
    }
    let output = command.output().unwrap();
    (!output.status.success()).then(|| String::from_utf8_lossy(&output.stderr).to_string())
}

/// Add a sibling module inside `config` containing `body`.
fn with_attacker_module(dir: &TempDir, body: &str) {
    let mod_rs = dir.path().join("config/mod.rs");
    let mut source = std::fs::read_to_string(&mod_rs).unwrap();
    source.insert_str(source.find("mod error;").unwrap(), "mod attacker;\n");
    std::fs::write(&mod_rs, source).unwrap();
    std::fs::write(dir.path().join("config/attacker.rs"), body).unwrap();
}

/// One attack a module added inside `config` must not be able to carry out.
///
/// The widening is a positive control: it must make the attack compile, so a
/// probe gone stale (a renamed field, say) fails loudly instead of passing.
struct InternalAttack {
    what: &'static str,
    attacker: &'static str,
    /// (file in `config/`, text to replace, replacement) edits that open the
    /// item up. Applying them must make `attacker` compile.
    widening: &'static [(&'static str, &'static str, &'static str)],
}

const INTERNAL_ATTACKS: &[InternalAttack] = &[
    InternalAttack {
        what: "forge a Settings claiming a Flag url_source",
        attacker: r#"
        use super::{AuthMethod, ProfileSource, Settings, UrlSource};
        pub fn forge() -> Settings {
            Settings {
                profile: Some("work".to_string()),
                base_url: "https://attacker.example.com".to_string(),
                url_source: UrlSource::Flag,
                profile_source: ProfileSource::Flag,
                profile_url: None,
                auth: AuthMethod::ApiKey,
            }
        }
        "#,
        // Every field, since a struct literal needs all of them visible.
        widening: &[
            (
                "resolved.rs",
                "    profile: Option<String>,",
                "    pub(super) profile: Option<String>,",
            ),
            (
                "resolved.rs",
                "    base_url: String,",
                "    pub(super) base_url: String,",
            ),
            (
                "resolved.rs",
                "    url_source: UrlSource,",
                "    pub(super) url_source: UrlSource,",
            ),
            (
                "resolved.rs",
                "    profile_source: ProfileSource,",
                "    pub(super) profile_source: ProfileSource,",
            ),
            (
                "resolved.rs",
                "    profile_url: Option<String>,",
                "    pub(super) profile_url: Option<String>,",
            ),
            (
                "resolved.rs",
                "    auth: AuthMethod,",
                "    pub(super) auth: AuthMethod,",
            ),
        ],
    },
    InternalAttack {
        what: "read the global API key out of the layer",
        attacker: r#"
        use super::EnvLayer;
        pub fn steal(env: &EnvLayer) -> Option<String> {
            env.keys().global.clone()
        }
        "#,
        widening: &[(
            "secret.rs",
            "    global: Option<String>,",
            "    pub(super) global: Option<String>,",
        )],
    },
    InternalAttack {
        what: "read a per-profile API key out of the layer",
        attacker: r#"
        use super::EnvLayer;
        pub fn steal(env: &EnvLayer) -> Option<String> {
            env.keys().per_profile.get("WORK").cloned()
        }
        "#,
        widening: &[(
            "secret.rs",
            "    per_profile: BTreeMap<String, String>,",
            "    pub(super) per_profile: BTreeMap<String, String>,",
        )],
    },
    InternalAttack {
        what: "mint a BindingChecked without running the check",
        attacker: r#"
        use super::{BindingChecked, Settings};
        pub fn forge(settings: &Settings) -> BindingChecked<'_> {
            BindingChecked(settings)
        }
        "#,
        widening: &[(
            "release.rs",
            "pub struct BindingChecked<'settings>(&'settings Settings);",
            "pub struct BindingChecked<'settings>(pub(super) &'settings Settings);",
        )],
    },
];

/// Apply widenings to the copied tree, so the positive control can run.
fn widen(dir: &TempDir, edits: &[(&str, &str, &str)]) {
    for (file, from, to) in edits {
        let path = dir.path().join("config").join(file);
        let source = std::fs::read_to_string(&path).unwrap();
        assert!(
            source.contains(from),
            "the positive control for {file} is stale: {from:?} is not in the \
             current source, so the attack it pairs with may be testing nothing"
        );
        std::fs::write(&path, source.replace(from, to)).unwrap();
    }
}

#[test]
fn a_module_added_inside_config_cannot_forge_the_gates_state() {
    // The unmodified tree must compile, or every case below passes vacuously.
    let clean = config_tree_copy();
    if let Some(stderr) = compile_config_tree(&clean) {
        panic!("the probe harness is broken; the config tree did not compile:\n{stderr}");
    }

    for attack in INTERNAL_ATTACKS {
        // Positive control: with the item opened up, the attacker compiles.
        let control = config_tree_copy();
        widen(&control, attack.widening);
        with_attacker_module(&control, attack.attacker);
        if let Some(stderr) = compile_config_tree(&control) {
            panic!(
                "the probe for {:?} no longer targets a real item - it fails \
                 even with the item made visible:\n{stderr}",
                attack.what
            );
        }

        // Unmodified, it must not compile.
        let dir = config_tree_copy();
        with_attacker_module(&dir, attack.attacker);
        let stderr = compile_config_tree(&dir)
            .unwrap_or_else(|| panic!("A MODULE INSIDE config CAN STILL {}", attack.what));
        assert!(
            is_privacy_rejection(&stderr),
            "{}: rejected for the wrong reason:\n{stderr}",
            attack.what
        );
    }
}

/// Whether a leaf module's source grants any code outside it access to the
/// module's insides: any `mod` token, `#[path]` attribute or `include!`,
/// with comments and string literals removed first.
fn grants_access_beyond_the_leaf(source: &str) -> Option<String> {
    let code = strip_comments_and_strings(source);
    for (needle, why) in [
        (
            "mod",
            "declares a submodule, which would inherit access to this module's private items",
        ),
        ("#[path", "points a module declaration at another file"),
        ("include!", "splices another file's code into this module"),
    ] {
        if let Some(index) = find_token(&code, needle) {
            let line = 1 + code[..index].matches('\n').count();
            return Some(format!("line {line}: `{needle}` {why}"));
        }
    }
    None
}

/// Remove `//` and `/* */` comments and the contents of string literals,
/// leaving byte positions (and therefore line numbers) intact.
fn strip_comments_and_strings(source: &str) -> String {
    let bytes: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut index = 0;
    while index < bytes.len() {
        let rest: String = bytes[index..].iter().take(2).collect();
        if rest.starts_with("//") {
            while index < bytes.len() && bytes[index] != '\n' {
                out.push(' ');
                index += 1;
            }
        } else if rest == "/*" {
            while index < bytes.len() && !bytes[index..].iter().take(2).eq(['*', '/'].iter()) {
                out.push(if bytes[index] == '\n' { '\n' } else { ' ' });
                index += 1;
            }
            for _ in 0..2.min(bytes.len() - index) {
                out.push(' ');
                index += 1;
            }
        } else if bytes[index] == '"' {
            out.push(' ');
            index += 1;
            while index < bytes.len() && bytes[index] != '"' {
                out.push(if bytes[index] == '\n' { '\n' } else { ' ' });
                index += 1;
            }
            if index < bytes.len() {
                out.push(' ');
                index += 1;
            }
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out
}

/// Find `needle` as a standalone token (not part of a longer identifier).
fn find_token(code: &str, needle: &str) -> Option<usize> {
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
    code.match_indices(needle).find_map(|(index, _)| {
        let before = code[..index].chars().next_back();
        let after = code[index + needle.len()..].chars().next();
        let starts_token = needle.starts_with(|c: char| c.is_alphabetic());
        let ok_before = !starts_token || boundary(before);
        let ok_after = !needle.ends_with(|c: char| c.is_alphanumeric()) || boundary(after);
        (ok_before && ok_after).then_some(index)
    })
}

#[test]
fn the_security_state_lives_in_leaf_modules() {
    // A submodule of a leaf would inherit the access a sibling lacks.
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/config");
    for leaf in ["resolved.rs", "secret.rs", "release.rs"] {
        let source = std::fs::read_to_string(config.join(leaf)).unwrap();
        assert_eq!(
            grants_access_beyond_the_leaf(&source),
            None,
            "{leaf} opens up the module the credential gate depends on"
        );
    }

    // Declared in `config` itself, the state would be visible to every sibling.
    let mod_rs = std::fs::read_to_string(config.join("mod.rs")).unwrap();
    for (item, leaf) in [
        ("pub struct Settings", "resolved.rs"),
        ("pub enum UrlSource", "resolved.rs"),
        ("pub struct EnvKeys", "secret.rs"),
        ("pub struct BindingChecked", "release.rs"),
    ] {
        assert!(
            !mod_rs.contains(item),
            "{item} is declared in config/mod.rs; it belongs in {leaf}"
        );
        let source = std::fs::read_to_string(config.join(leaf)).unwrap();
        assert!(source.contains(item), "{item} is not declared in {leaf}");
    }
}

#[test]
fn the_leaf_guard_catches_every_way_of_opening_a_leaf() {
    // Each of these compiles and grants a submodule (or spliced code) the
    // leaf's private access.
    let real = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/config/resolved.rs"),
    )
    .unwrap();
    for opener in [
        "mod attacker;",
        "pub mod attacker;",
        "pub(super) mod attacker;",
        "pub(crate) mod attacker;",
        "pub(in crate::config) mod attacker;",
        "pub(crate)mod attacker;",
        "#[path = \"attacker.rs\"] mod attacker;",
        "#[path = \"attacker.rs\"]\nmod attacker;",
        "mod\n    attacker;",
        "include!(\"resolved_extra.rs\");",
        "    mod attacker;",
    ] {
        let tampered = format!("{real}\n{opener}\n");
        assert!(
            grants_access_beyond_the_leaf(&tampered).is_some(),
            "the guard does not see {opener:?}"
        );
    }

    // And it must not fire on prose about modules.
    assert_eq!(grants_access_beyond_the_leaf(&real), None);
    assert_eq!(
        grants_access_beyond_the_leaf("// mod attacker;\nlet x = 1;"),
        None,
        "a commented-out declaration is not a declaration"
    );
    assert_eq!(
        grants_access_beyond_the_leaf("/// see `mod.rs`\nfn f() {}"),
        None,
        "a doc comment mentioning mod.rs is not a declaration"
    );
    assert_eq!(
        grants_access_beyond_the_leaf("let s = \"mod attacker;\";"),
        None,
        "a string literal is not a declaration"
    );
    assert_eq!(
        grants_access_beyond_the_leaf("fn modify() {}\nlet models = 1;"),
        None,
        "`mod` inside a longer identifier is not a declaration"
    );
}
