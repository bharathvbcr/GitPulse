//! Forwarding contract. vte's `Handler` gives every method a no-op default, so
//! a method the wrapper forgets would silently drop behaviour. This test reads
//! the `Handler` trait from the vte source that Cargo.lock resolves and checks
//! that the wrapper's impl block (src/wrapper.rs) declares every method, each
//! delegating to the same-named engine method, and nothing that is not in the trait.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const WRAPPER: &str = include_str!("../src/wrapper.rs");

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The resolved version of the only `vte` package in `lock_path`.
fn locked_vte_version_in(lock_path: &Path) -> String {
    let lock = std::fs::read_to_string(lock_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", lock_path.display()));
    let versions: Vec<String> = lock
        .split("[[package]]")
        .filter(|block| block.lines().any(|l| l.trim() == "name = \"vte\""))
        .filter_map(|block| {
            block
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("version = \"")
                        .and_then(|v| v.strip_suffix('"'))
                })
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        versions.len(),
        1,
        "expected exactly one vte in {}, found {versions:?}",
        lock_path.display()
    );
    versions[0].clone()
}

/// The resolved version of the only `vte` package in Cargo.lock, verified to
/// match `src-tauri/Cargo.lock` when present.
fn locked_vte_version() -> String {
    let own = locked_vte_version_in(&manifest_dir().join("Cargo.lock"));
    if let Some(app_lock) = manifest_dir()
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("Cargo.lock"))
        .filter(|p| p.is_file())
    {
        let app_vte = locked_vte_version_in(&app_lock);
        assert_eq!(
            own,
            app_vte,
            "waylode-vt/Cargo.lock resolves vte {own}, but {} resolves vte {app_vte}",
            app_lock.display()
        );
    }
    own
}

fn cargo_homes() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if let Some(h) = std::env::var_os("CARGO_HOME") {
        homes.push(PathBuf::from(h));
    }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        homes.push(Path::new(&h).join(".cargo"));
    }
    homes
}

/// `registry/src/*/vte-<version>/src/ansi.rs` under CARGO_HOME or ~/.cargo.
fn vte_ansi_source(version: &str) -> PathBuf {
    let mut tried = Vec::new();
    for home in cargo_homes() {
        let Ok(indexes) = std::fs::read_dir(home.join("registry").join("src")) else {
            continue;
        };
        for index in indexes.flatten() {
            let candidate = index
                .path()
                .join(format!("vte-{version}"))
                .join("src")
                .join("ansi.rs");
            if candidate.is_file() {
                return candidate;
            }
            tried.push(candidate);
        }
    }
    panic!("vte-{version} source not found (failing closed; tried {tried:?}); run cargo fetch")
}

fn trait_methods(source: &str) -> BTreeSet<String> {
    let start = source
        .find("pub trait Handler {")
        .expect("Handler trait not found in vte source");
    let body = &source[start..];
    let end = body.find("\n}\n").expect("end of Handler trait not found");
    fn_names(&body[..end], "    fn ")
}

/// Names following `prefix` at the start of a line.
fn fn_names(text: &str, prefix: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix(prefix))
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .collect()
}

/// The wrapper's `impl Handler for Guard` block, up to its closing brace at column 0.
fn wrapper_impl() -> &'static str {
    let start = WRAPPER
        .find("impl<L: EventListener> Handler for Guard")
        .expect("Handler impl not found");
    let body = &WRAPPER[start..];
    let end = body.find("\n}\n").expect("end of Handler impl not found");
    &body[..end]
}

/// Methods declared in the impl: hand-written ones (4-space `fn`) plus the
/// `forward!` list (8-space `fn ...;` lines).
fn wrapper_methods() -> (BTreeSet<String>, BTreeSet<String>) {
    let block = wrapper_impl();
    let manual = fn_names(block, "    fn ");
    let forwarded = block
        .lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with("fn ") && l.ends_with(';'))
        .flat_map(|l| fn_names(l, "fn "))
        .collect();
    (manual, forwarded)
}

#[test]
fn wrapper_declares_every_upstream_handler_method_and_nothing_else() {
    let version = locked_vte_version();
    let upstream =
        trait_methods(&std::fs::read_to_string(vte_ansi_source(&version)).expect("read ansi.rs"));
    assert!(
        upstream.len() > 50,
        "parsed only {} trait methods from vte {version}",
        upstream.len()
    );
    let (manual, forwarded) = wrapper_methods();
    let ours: BTreeSet<String> = manual.union(&forwarded).cloned().collect();
    let missing: Vec<_> = upstream.difference(&ours).collect();
    let extra: Vec<_> = ours.difference(&upstream).collect();
    assert!(
        missing.is_empty(),
        "vte {version} methods not forwarded by the wrapper: {missing:?}"
    );
    assert!(
        extra.is_empty(),
        "wrapper methods that are not in vte {version}'s Handler: {extra:?}"
    );
    assert!(
        manual.is_disjoint(&forwarded),
        "declared twice: {:?}",
        manual.intersection(&forwarded)
    );
}

#[test]
fn hand_written_methods_delegate_to_the_engine_method_of_the_same_name() {
    let block = wrapper_impl();
    let (manual, _) = wrapper_methods();
    for name in &manual {
        let call = format!("Handler::{name}(&mut *self.term");
        assert!(
            block.contains(&call),
            "{name} does not delegate with {call}"
        );
    }
}

#[test]
fn forward_macro_delegates_by_name() {
    // Every forwarded method is expanded from this single template.
    assert!(
        WRAPPER.contains("Handler::$name(&mut *self.term $(, $arg)*)"),
        "forward! no longer delegates to the same-named engine method"
    );
}

#[test]
fn hand_written_methods_are_exactly_the_known_set() {
    let (manual, _) = wrapper_methods();
    let expected: BTreeSet<String> = [
        "input",
        "clear_screen",
        "terminal_attribute",
        "set_scrolling_region",
        "set_private_mode",
        "unset_private_mode",
        "reset_state",
        "linefeed",
        "newline",
        "reverse_index",
        "insert_blank",
        "insert_blank_lines",
        "delete_lines",
        "erase_chars",
        "delete_chars",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        manual, expected,
        "a new hand-written method needs its own test (and a switch if it changes behaviour)"
    );
}
