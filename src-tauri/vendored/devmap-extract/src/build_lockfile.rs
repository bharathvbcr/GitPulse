//! Which `Cargo.lock` the build script reads grammar versions from.
//!
//! Not a module of the library: `build.rs` includes it with `#[path]`, and so
//! does `tests/grammar_lockfile.rs`, so the choice the build script makes is
//! tested. It lives under `src/` because embedders vendor this crate by copying
//! `Cargo.toml`, `src/` and `build.rs` only.
//!
//! The grammar versions are stamped from the lockfile of the build that
//! compiles this crate with `parse`. Cargo tells a build script neither which
//! workspace it is building nor where that workspace's lockfile is, so the
//! nearest ancestor `Cargo.lock` stands in for it. That guess is right inside
//! DevCouncil's workspace and wrong for a crate vendored under another one:
//! Waylode builds `src-tauri/vendored/devmap-accuracy-smoke` as a workspace of
//! its own, whose lockfile sits beside it, while the nearest ancestor of
//! `src-tauri/vendored/devmap-extract` is `src-tauri/Cargo.lock`, a lockfile in
//! which `parse` is off and most grammars are absent. [`LOCKFILE_ENV`] names the
//! right one explicitly; without it a lockfile that lacks a grammar is an error
//! that says so, never a partial stamp.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The environment variable that names the lockfile of the build, as an
/// absolute path. Overrides the ancestor search.
pub const LOCKFILE_ENV: &str = "DEVMAP_GRAMMAR_LOCKFILE";

/// Every grammar whose resolved version is stamped, with the variable it is
/// stamped into.
pub const GRAMMARS: &[(&str, &str)] = &[
    ("tree-sitter-python", "DEVMAP_GRAMMAR_PYTHON_VERSION"),
    (
        "tree-sitter-javascript",
        "DEVMAP_GRAMMAR_JAVASCRIPT_VERSION",
    ),
    (
        "tree-sitter-typescript",
        "DEVMAP_GRAMMAR_TYPESCRIPT_VERSION",
    ),
    ("tree-sitter-rust", "DEVMAP_GRAMMAR_RUST_VERSION"),
    ("tree-sitter-go", "DEVMAP_GRAMMAR_GO_VERSION"),
    ("tree-sitter-hcl", "DEVMAP_GRAMMAR_HCL_VERSION"),
    ("tree-sitter-astro-next", "DEVMAP_GRAMMAR_ASTRO_VERSION"),
    ("tree-sitter-kotlin-ng", "DEVMAP_GRAMMAR_KOTLIN_VERSION"),
    ("tree-sitter-svelte-ng", "DEVMAP_GRAMMAR_SVELTE_VERSION"),
    ("tree-sitter-java", "DEVMAP_GRAMMAR_JAVA_VERSION"),
    ("tree-sitter-c-sharp", "DEVMAP_GRAMMAR_CSHARP_VERSION"),
    ("tree-sitter-php", "DEVMAP_GRAMMAR_PHP_VERSION"),
    ("tree-sitter-ruby", "DEVMAP_GRAMMAR_RUBY_VERSION"),
    ("tree-sitter-c", "DEVMAP_GRAMMAR_C_VERSION"),
    ("tree-sitter-cpp", "DEVMAP_GRAMMAR_CPP_VERSION"),
    ("tree-sitter-objc", "DEVMAP_GRAMMAR_OBJC_VERSION"),
    ("tree-sitter-cuda", "DEVMAP_GRAMMAR_CUDA_VERSION"),
    ("tree-sitter-swift", "DEVMAP_GRAMMAR_SWIFT_VERSION"),
    ("tree-sitter-scala", "DEVMAP_GRAMMAR_SCALA_VERSION"),
    ("tree-sitter-dart", "DEVMAP_GRAMMAR_DART_VERSION"),
    ("tree-sitter-pascal", "DEVMAP_GRAMMAR_PASCAL_VERSION"),
    ("tree-sitter-lua", "DEVMAP_GRAMMAR_LUA_VERSION"),
    ("tree-sitter-luau", "DEVMAP_GRAMMAR_LUAU_VERSION"),
    ("tree-sitter-r", "DEVMAP_GRAMMAR_R_VERSION"),
    ("tree-sitter-cfml", "DEVMAP_GRAMMAR_CFML_VERSION"),
    ("tree-sitter-erlang", "DEVMAP_GRAMMAR_ERLANG_VERSION"),
    ("tree-sitter-solidity", "DEVMAP_GRAMMAR_SOLIDITY_VERSION"),
    ("tree-sitter-nix", "DEVMAP_GRAMMAR_NIX_VERSION"),
    ("tree-sitter-bash", "DEVMAP_GRAMMAR_BASH_VERSION"),
    ("tree-sitter-sequel", "DEVMAP_GRAMMAR_SQL_VERSION"),
    ("tree-sitter-proto", "DEVMAP_GRAMMAR_PROTO_VERSION"),
    (
        "tree-sitter-powershell",
        "DEVMAP_GRAMMAR_POWERSHELL_VERSION",
    ),
];

/// The lockfile to read: `override_path` (the value of [`LOCKFILE_ENV`]) when
/// set, which must be an absolute path to a file, else the nearest
/// `Cargo.lock` among the ancestors of `manifest_dir`.
pub fn grammar_lockfile(
    manifest_dir: &Path,
    override_path: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = override_path {
        if !path.is_absolute() {
            return Err(format!(
                "{LOCKFILE_ENV}={} is not an absolute path",
                path.display()
            ));
        }
        if !path.is_file() {
            return Err(format!("{LOCKFILE_ENV}={} is not a file", path.display()));
        }
        return Ok(path.to_path_buf());
    }
    manifest_dir
        .ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            format!(
                "Cargo.lock not found in any ancestor of {}; set {LOCKFILE_ENV} to the absolute path of this build's lockfile",
                manifest_dir.display()
            )
        })
}

/// `(variable, version)` for every grammar in [`GRAMMARS`], read from the
/// lockfile text `lock` found at `lock_path`. A grammar the lockfile does not
/// list is an error naming the lockfile and [`LOCKFILE_ENV`]: it means this is
/// not the lockfile of the build, and a partial stamp would key the
/// extraction cache on versions nobody compiled.
pub fn grammar_versions(
    lock: &str,
    lock_path: &Path,
) -> Result<Vec<(&'static str, String)>, String> {
    let versions = package_versions(lock);
    GRAMMARS
        .iter()
        .map(|(package, env_name)| {
            versions
                .get(*package)
                .map(|version| (*env_name, version.clone()))
                .ok_or_else(|| {
                    format!(
                        "{package} is absent from {}, so it is not the lockfile of the build compiling devmap-extract with the parse feature (a crate vendored under another workspace finds that workspace's lockfile first); set {LOCKFILE_ENV} to the absolute path of this build's Cargo.lock",
                        lock_path.display()
                    )
                })
        })
        .collect()
}

fn package_versions(lock: &str) -> BTreeMap<String, String> {
    let mut versions = BTreeMap::new();
    let mut name: Option<String> = None;
    for line in lock.lines() {
        if line == "[[package]]" {
            name = None;
            continue;
        }
        if let Some(value) = line
            .strip_prefix("name = \"")
            .and_then(|v| v.strip_suffix('"'))
        {
            name = Some(value.to_string());
            continue;
        }
        if let Some(version) = line
            .strip_prefix("version = \"")
            .and_then(|v| v.strip_suffix('"'))
        {
            if let Some(package) = name.take() {
                versions.insert(package, version.to_string());
            }
        }
    }
    versions
}
