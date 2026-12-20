use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "src/build_lockfile.rs"]
mod lockfile;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rustc-check-cfg=cfg(devmap_has_vendored_grammars)");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);

    // The grammar versions are stamped only when the grammars are compiled in.
    //
    // They are read back by `cache.rs`, which is `#[cfg(feature = "parse")]`
    // and is their only consumer. Emitting them unconditionally meant this
    // build script read the *workspace's* `Cargo.lock` and failed unless all
    // thirty tree-sitter packages were resolved in it — with `parse` off, when
    // none of them is a dependency at all.
    //
    // That made the feature only half a feature. `--no-default-features` built
    // fine inside this workspace, whose lockfile happens to carry the grammars
    // for the other members, and could not build anywhere else: a consumer that
    // vendored or copied this crate to answer queries about a persisted map hit
    // "tree-sitter-python is absent from …/Cargo.lock" for a package it had
    // deliberately excluded. The point of the feature is that such a consumer
    // needs none of this.
    if env::var_os("CARGO_FEATURE_PARSE").is_some() {
        stamp_grammar_versions(&manifest_dir)?;
    }

    build_vendored_grammars(&manifest_dir)?;
    Ok(())
}

/// Records the resolved version of every grammar, for the extraction cache key.
///
/// The lockfile is chosen by `grammar_lockfile` (`src/build_lockfile.rs`):
/// `DEVMAP_GRAMMAR_LOCKFILE` when set, else the nearest ancestor `Cargo.lock`.
fn stamp_grammar_versions(manifest_dir: &Path) -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-env-changed={}", lockfile::LOCKFILE_ENV);
    let override_path = env::var_os(lockfile::LOCKFILE_ENV).map(PathBuf::from);
    let lock_path = lockfile::grammar_lockfile(manifest_dir, override_path.as_deref())?;
    println!("cargo:rerun-if-changed={}", lock_path.display());

    let lock = fs::read_to_string(&lock_path)?;
    for (env_name, version) in lockfile::grammar_versions(&lock, &lock_path)? {
        println!("cargo:rustc-env={env_name}={version}");
    }
    Ok(())
}

/// Compile grammars vendored as C source.
///
/// Some languages have no Rust binding crate that works with a current
/// tree-sitter: the published wrappers pin tree-sitter 0.20, whose `Language`
/// type is a different type from ours, so they cannot be linked at all. The
/// *generated parser* is fine — `parser.c` emits ABI 13/14, which the 0.25
/// runtime accepts — so only the stale Rust wrapper was ever the problem.
/// Compiling the C directly and declaring the entry point ourselves sidesteps
/// it and keeps the grammar on the same runtime as every other one.
fn build_vendored_grammars(manifest_dir: &Path) -> Result<(), Box<dyn Error>> {
    let vendor = manifest_dir.join("../vendor/grammars");
    if !vendor.is_dir() {
        return Ok(());
    }
    println!("cargo:rustc-cfg=devmap_has_vendored_grammars");
    // Watch the *root*, not just the grammar directories found on this run:
    // registering only the latter means adding a new grammar never re-triggers
    // the build script, so its C is silently never compiled and the link fails
    // with an undefined symbol.
    println!("cargo:rerun-if-changed={}", vendor.display());
    for entry in fs::read_dir(&vendor)? {
        let dir = entry?.path();
        let parser = dir.join("parser.c");
        if !parser.is_file() {
            continue;
        }
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("vendored grammar directory has no name")?
            .to_string();
        // COBOL is in UNSAFE_GRAMMARS and must not be linked: its scanner uses
        // VLAs that MSVC rejects (C2057), and even on Unix the grammar does not
        // terminate on malformed input. Keep the sources in vendor/ for the
        // day a terminating grammar replaces them; do not compile them.
        if name == "cobol" {
            println!("cargo:rerun-if-changed={}", dir.display());
            continue;
        }
        println!("cargo:rerun-if-changed={}", dir.display());

        let mut build = cc::Build::new();
        build.include(&dir).warnings(false).opt_level(2);
        build.file(&parser);
        // An external scanner is optional and may be C or C++.
        for scanner in ["scanner.c", "scanner.cc"] {
            let path = dir.join(scanner);
            if path.is_file() {
                if scanner.ends_with(".cc") {
                    let mut cpp = cc::Build::new();
                    cpp.cpp(true)
                        .include(&dir)
                        .warnings(false)
                        .opt_level(2)
                        .file(&path)
                        .compile(&format!("tree_sitter_{name}_scanner"));
                } else {
                    build.file(&path);
                }
            }
        }
        build.compile(&format!("tree_sitter_{name}"));
    }
    Ok(())
}
