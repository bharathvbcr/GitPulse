use super::workspace::{provided_modules, specifier_matches, ImportProviders, Reach};

/// A module prefix matches its own path and anything beneath it — and
/// nothing that merely starts with the same letters. `manvibench` sharing a
/// prefix with `manvi` is not an import of it, and a bare `starts_with`
/// would claim it is.
#[test]
fn a_prefix_matches_only_on_a_segment_boundary() {
    assert!(specifier_matches("example.com/libb", "example.com/libb"));
    assert!(specifier_matches(
        "example.com/libb/store",
        "example.com/libb"
    ));
    assert!(specifier_matches("devcouncil.app.config", "devcouncil"));

    assert!(!specifier_matches(
        "example.com/libbeta",
        "example.com/libb"
    ));
    assert!(!specifier_matches("manvibench", "manvi"));
    assert!(!specifier_matches("libb", "example.com/libb"));
}

fn provider_scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "devmap-provided-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(root: &std::path::Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A root `package.json` names the package a linked checkout is imported by,
/// and one that will not parse is a gap — never an absent name, which would
/// read as "this repository provides nothing to JavaScript".
#[test]
fn a_package_json_name_is_provided_and_a_broken_one_is_a_gap() {
    let named = provider_scratch("pkg-named");
    put(
        &named,
        "package.json",
        r#"{"name": "@acme/ui", "version": "1.0.0"}"#,
    );
    let provided = provided_modules(&named);
    assert!(
        provided
            .declared
            .iter()
            .any(|declaration| declaration.prefix == "@acme/ui"
                && declaration.evidence.contains("package.json")),
        "{:?}",
        provided.declared
    );
    assert!(provided.gaps.is_empty(), "{:?}", provided.gaps);

    let broken = provider_scratch("pkg-broken");
    put(&broken, "package.json", "{ not json");
    let provided = provided_modules(&broken);
    assert!(provided.declared.is_empty(), "{:?}", provided.declared);
    assert!(
        provided
            .gaps
            .iter()
            .any(|gap| gap.contains("package.json is not valid JSON")),
        "{:?}",
        provided.gaps
    );
    let _ = std::fs::remove_dir_all(&named);
    let _ = std::fs::remove_dir_all(&broken);
}

/// A `Cargo.toml` the manifest pass refuses only for naming a missing target
/// is still read — its package and its path dependencies are used — so it is
/// no gap here. One that does not parse yields no package, and every path
/// dependency it declares is unknown, which is.
#[test]
fn only_a_cargo_manifest_that_yields_no_package_is_a_link_gap() {
    let missing_target = provider_scratch("cargo-missing-bin");
    put(
        &missing_target,
        "Cargo.toml",
        "[package]\nname = \"tool\"\n\n[[bin]]\nname = \"x\"\npath = \"src/absent.rs\"\n\n[dependencies]\nsib = { path = \"../sib\" }\n",
    );
    put(&missing_target, "src/lib.rs", "pub fn f() {}\n");
    let provided = provided_modules(&missing_target);
    assert!(provided.gaps.is_empty(), "{:?}", provided.gaps);
    let tool = provided
        .rust_crates
        .iter()
        .find(|krate| krate.dir.is_empty())
        .expect("the package is still read");
    assert!(
        tool.dependencies
            .iter()
            .any(|dependency| dependency.name == "sib" && dependency.path.is_some()),
        "{:?}",
        tool.dependencies
    );

    let unparseable = provider_scratch("cargo-broken");
    put(&unparseable, "crates/a/Cargo.toml", "[package\nname = ");
    let provided = provided_modules(&unparseable);
    assert!(
        provided
            .gaps
            .iter()
            .any(|gap| gap.starts_with("crates/a/Cargo.toml was refused")
                && gap.contains("may be missing")),
        "{:?}",
        provided.gaps
    );
    let _ = std::fs::remove_dir_all(&missing_target);
    let _ = std::fs::remove_dir_all(&unparseable);
}

/// What an import reaches inside the repository that provides it: a Go import
/// names one package directory and nothing beneath it, a Python import a module
/// or package subtree, a Rust path dependency its target crate.
#[test]
fn an_import_reaches_only_the_package_it_names() {
    let host = provider_scratch("reach");
    // Go: the module is declared below the root, as DevCouncil's is.
    put(
        &host,
        "lib/backend/go.mod",
        "module acme.dev/backend\n\ngo 1.22\n",
    );
    put(&host, "lib/src/pkg/__init__.py", "");
    put(
        &host,
        "lib/crates/core/Cargo.toml",
        "[package]\nname = \"core\"\n",
    );
    put(&host, "lib/crates/core/src/lib.rs", "pub fn f() {}\n");
    put(
        &host,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\n\n[dependencies]\ncore = { path = \"../lib/crates/core\" }\n",
    );
    let lib = host.join("lib");
    let app = host.join("app");
    let providers = ImportProviders::collect([("lib", lib.as_path()), ("app", app.as_path())]);

    let reach = |file: &str, specifier: &str| -> Reach {
        let found = providers.providers_of("app", file, specifier);
        assert_eq!(found.len(), 1, "{specifier}: {found:?}");
        assert_eq!(found[0].repo, "lib");
        found[0].reach.clone()
    };

    let go = reach("main.go", "acme.dev/backend/flags");
    assert_eq!(go, Reach::Package("backend/flags".to_string()));
    assert!(go.reaches("backend/flags/flags.go"));
    assert!(!go.reaches("backend/store/store.go"), "a sibling package");
    assert!(
        !go.reaches("backend/flags/sub/x.go"),
        "a Go package is one directory"
    );
    assert!(reach("main.go", "acme.dev/backend").reaches("backend/root.go"));

    let py = reach("main.py", "pkg.models");
    assert_eq!(py, Reach::Module("src/pkg/models".to_string()));
    assert!(py.reaches("src/pkg/models.py"));
    assert!(py.reaches("src/pkg/models/user.py"));
    assert!(!py.reaches("src/pkg/views.py"));
    assert!(!py.reaches("src/pkg/models_extra.py"));

    let rust = reach("src/main.rs", "core::thing");
    assert_eq!(rust, Reach::Subtree("crates/core".to_string()));
    assert!(rust.reaches("crates/core/src/lib.rs"));
    assert!(!rust.reaches("crates/core2/src/lib.rs"));
    let _ = std::fs::remove_dir_all(&host);
}

/// Python resolves a top-level package to the importing project's own copy
/// first. Two repositories that each have a `scripts/` package do not import
/// each other's: on the 21-repository registry, scholarlm's `scripts.eval`
/// was linked to binn's `scripts` and binn's `scripts.azure.launch` to
/// scholarlm's, every one of them a file importing its own repository.
#[test]
fn a_python_package_the_importer_also_declares_is_its_own() {
    let host = provider_scratch("py-shadow");
    put(&host, "a/scripts/__init__.py", "");
    put(&host, "a/scripts/eval/__init__.py", "");
    put(&host, "b/scripts/__init__.py", "");
    put(&host, "b/nanolab/__init__.py", "");
    let a = host.join("a");
    let b = host.join("b");
    let providers = ImportProviders::collect([("a", a.as_path()), ("b", b.as_path())]);

    let own = providers.providers_of("a", "run.py", "scripts.eval");
    assert!(
        own.is_empty(),
        "a's own `scripts` package was credited to {:?}",
        own.iter().map(|p| p.repo).collect::<Vec<_>>()
    );
    // A package only the other repository declares still reaches it.
    let theirs = providers.providers_of("a", "run.py", "nanolab.optim");
    assert_eq!(
        theirs.iter().map(|p| p.repo).collect::<Vec<_>>(),
        ["b"],
        "nanolab is b's alone"
    );
    let _ = std::fs::remove_dir_all(&host);
}
