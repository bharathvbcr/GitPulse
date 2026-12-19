#[cfg(feature = "gui")]
#[path = "build_support/app_commands.rs"]
mod app_commands;

#[path = "build_support/sidecar_pins.rs"]
mod sidecar_pins;

fn main() {
    emit_engine_label();
    emit_contract_metadata();
    emit_sidecar_pins();
    emit_build_id();
    embed_test_manifest();
    compile_apple_intelligence();
    build_tauri();
}

/// Embeds the pinned `@bharathvbcr/shared-contracts` version and canonical
/// SHA-256 manifest digest at compile time so `verify_devmap` and
/// `verify_manvi` can validate binary compatibility offline at startup.
fn emit_contract_metadata() {
    let manifest_path = "../packages/shared-contracts/manifest.json";
    println!("cargo:rerun-if-changed={manifest_path}");
    let raw = std::fs::read_to_string(manifest_path).unwrap_or_else(|error| {
        panic!("cannot read shared contracts manifest at {manifest_path}: {error}")
    });
    let extract = |key: &str| -> Option<String> {
        let needle = format!("\"{key}\"");
        let (_, after_key) = raw.split_once(&needle)?;
        let (_, after_colon) = after_key.split_once(':')?;
        let rest = after_colon.trim_start().strip_prefix('"')?;
        let (value, _) = rest.split_once('"')?;
        (!value.trim().is_empty()).then(|| value.to_string())
    };
    let version = extract("version").unwrap_or_else(|| {
        panic!("shared contracts manifest {manifest_path} missing non-empty \"version\"")
    });
    let digest = extract("digest").unwrap_or_else(|| {
        panic!("shared contracts manifest {manifest_path} missing non-empty \"digest\"")
    });
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        panic!("shared contracts manifest {manifest_path} has invalid sha256 digest {digest:?}");
    }
    println!("cargo:rustc-env=WAYLODE_CONTRACT_PACKAGE_VERSION={version}");
    println!("cargo:rustc-env=WAYLODE_CONTRACT_MANIFEST_DIGEST={digest}");
}

/// Names the build for crash reports: `WAYLODE_BUILD_ID` is the short commit,
/// `-dirty` when the tree has uncommitted changes, and the target triple. It
/// never comes out empty: when git is missing, this is not a checkout, or the
/// command fails, the commit part is the word `unknown` (and a build made
/// that way is not "clean" for any purpose). `WAYLODE_BUILD_ID` in the
/// environment overrides it, for builds from an exported source tree.
fn emit_build_id() {
    println!("cargo:rerun-if-env-changed=WAYLODE_BUILD_ID");
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown-target".to_string());
    let git = |args: &[&str]| tool_output("git", args);
    // The files git moves when the commit or the index changes, so the id is
    // recomputed after a commit or an edit without a clean rebuild.
    for name in ["HEAD", "index"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            if std::path::Path::new(&path).exists() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }
    let id = std::env::var("WAYLODE_BUILD_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| {
            let commit = git(&["rev-parse", "--short=12", "HEAD"])
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
                .is_some_and(|status| !status.is_empty());
            format!("{commit}{} {target}", if dirty { "-dirty" } else { "" })
        });
    println!("cargo:rustc-env=WAYLODE_BUILD_ID={}", id.trim());
}

/// Derives `leak_scan::ENGINE` from the vendored tree, so the label cannot be
/// a hand copy that drifts when `scripts/vendor-crates.mjs` moves the commit.
///
/// The version comes from `vendored/dc-redact/Cargo.toml` and the commit from
/// the dc-redact entry of `vendored/VENDOR.json`. It runs in every build,
/// headless included, because the headless binaries scan too. A tree this
/// cannot read fails the build: an engine label that quietly said "unknown"
/// would be a report naming no rules.
fn emit_engine_label() {
    println!("cargo:rerun-if-changed=vendored/VENDOR.json");
    println!("cargo:rerun-if-changed=vendored/dc-redact/Cargo.toml");
    let manifest = std::fs::read_to_string("vendored/dc-redact/Cargo.toml")
        .unwrap_or_else(|error| panic!("cannot read vendored/dc-redact/Cargo.toml: {error}"));
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("vendored/dc-redact/Cargo.toml has no `version = \"...\"` line"));
    let vendor = std::fs::read_to_string("vendored/VENDOR.json")
        .unwrap_or_else(|error| panic!("cannot read vendored/VENDOR.json: {error}"));
    let entry = vendor
        .split_once("\"name\": \"dc-redact\"")
        .unwrap_or_else(|| panic!("vendored/VENDOR.json has no dc-redact entry"))
        .1;
    let commit = entry
        .split_once("\"commit\": \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(commit, _)| commit)
        .unwrap_or_else(|| panic!("vendored/VENDOR.json's dc-redact entry has no commit"));
    if commit.len() < 8 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        panic!("vendored/VENDOR.json's dc-redact commit {commit:?} is not a commit hash");
    }
    println!(
        "cargo:rustc-env=WAYLODE_DC_REDACT_ENGINE=dc-redact {version} (devcouncil@{})",
        &commit[..8]
    );
}

/// Derives the Rung 3 remote-install commit pins at compile time so
/// `src/tool_install/mod.rs` never carries hand-copied SHAs that drift from
/// the vendored crates or CI workflows.
///
/// - `WAYLODE_DEVMAP_REV` comes from the vendored `devmap-*` crates in
///   `vendored/VENDOR.json` (updated automatically by `scripts/vendor-crates.mjs`).
/// - `WAYLODE_MANVI_REV` and `WAYLODE_MANVI_GO_INSTALL` come from the shared
///   `../sidecar-pins.json` manifest.
///
/// Runs in every build (headless included). Missing manifests, malformed JSON,
/// mismatched `devmap-*` commits, or non-40-hex SHAs fail the build immediately.
fn emit_sidecar_pins() {
    println!("cargo:rerun-if-changed=vendored/VENDOR.json");
    println!("cargo:rerun-if-changed=../sidecar-pins.json");

    let vendor = std::fs::read_to_string("vendored/VENDOR.json")
        .unwrap_or_else(|error| panic!("cannot read vendored/VENDOR.json: {error}"));
    let devmap_rev = sidecar_pins::extract_devmap_rev(&vendor)
        .unwrap_or_else(|error| panic!("invalid DevCouncil pin in vendored/VENDOR.json: {error}"));

    let sidecar_pins_json = std::fs::read_to_string("../sidecar-pins.json")
        .unwrap_or_else(|error| panic!("cannot read ../sidecar-pins.json: {error}"));
    let manvi_rev = sidecar_pins::extract_manvi_rev(&sidecar_pins_json)
        .unwrap_or_else(|error| panic!("invalid MANVI pin in ../sidecar-pins.json: {error}"));
    let manvi_go_install = sidecar_pins::manvi_go_install_spec(&manvi_rev);

    println!("cargo:rustc-env=WAYLODE_DEVMAP_REV={devmap_rev}");
    println!("cargo:rustc-env=WAYLODE_MANVI_REV={manvi_rev}");
    println!("cargo:rustc-env=WAYLODE_MANVI_GO_INSTALL={manvi_go_install}");
}

/// Tauri codegen is the desktop shell's, so a headless build (`--no-default-features`,
/// spec 004 T-25) skips it, including the scan of `src/lib.rs` for the ACL command list.
/// `CARGO_FEATURE_GUI` is the documented signal; the `cfg` gate keeps `tauri_build` out
/// of the headless build script, where the crate is not even a dependency.
#[cfg(not(feature = "gui"))]
fn build_tauri() {}

#[cfg(feature = "gui")]
fn build_tauri() {
    if std::env::var_os("CARGO_FEATURE_GUI").is_none() {
        return;
    }
    // tauri-winres links its .res only as `rustc-link-arg-bins`. That .res
    // also carries RT_MANIFEST when the default app manifest is included, so
    // a second `/MANIFEST:EMBED` on bins is CVT1100 (duplicate resource).
    // Omit the default from the .res and embed comctl32 once via catch-all
    // link args, which is the only cargo instruction that reaches
    // `unittests src/lib.rs`.
    //
    // An app manifest is what makes Tauri enforce capabilities on the app's
    // own commands. Without one every local window could call every command;
    // with one, a command is callable only from a window whose capability
    // names its `allow-<command>` permission. The list is read from the
    // handler registration so a new command cannot be forgotten here, and
    // arrives denied until a capability grants it.
    println!("cargo:rerun-if-changed=src/lib.rs");
    let lib_rs = std::fs::read_to_string("src/lib.rs")
        .unwrap_or_else(|error| panic!("cannot read src/lib.rs for the app ACL: {error}"));
    let commands: Vec<&'static str> = app_commands::handler_commands(&lib_rs)
        .into_iter()
        .map(|name| &*Box::leak(name.into_boxed_str()))
        .collect();
    let commands: &'static [&'static str] = Box::leak(commands.into_boxed_slice());
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(commands))
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
    )
    .unwrap_or_else(|error| panic!("error found during tauri-build: {error}"));
}

/// Gives every Windows MSVC artifact of this crate an application manifest
/// declaring the comctl32 version 6 dependency.
///
/// Without it, two integration suites died on Windows with
/// STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139) before `main` ran, so nothing in
/// them was ever checked. Only those two reach the window code in `muda` and
/// `wry`, which is why only they failed.
///
/// What was verified on the runner: the failing binaries import comctl32
/// alongside the rest of the GUI stack, and every DLL they import resolves in
/// System32 -- so the loader was failing on a missing EXPORT, not a missing
/// DLL. Embedding this manifest makes both suites load and pass.
///
/// What was NOT pinned down: which single import was unresolvable. The
/// manifest decides which comctl32 the loader binds -- the 5.82 copy in
/// System32, or the version 6 assembly in the side-by-side store -- and the
/// three subclassing functions those crates call by name (`SetWindowSubclass`,
/// `RemoveWindowSubclass`, `DefSubclassProc`) are exported by the System32
/// copy too, so the unresolved import is something else. Naming it would take
/// another run against a Windows host; the fix is the same either way.
///
/// `rustc-link-arg-tests` covers integration binaries only. `tauri-winres`
/// covers named bins only. The lib unit-test harness is a third executable
/// (`unittests src/lib.rs`) and still died at load with 0xc0000139 after
/// those suites passed. Catch-all `rustc-link-arg` reaches that harness.
/// Do not also pass `/MANIFEST:EMBED` as `-bins` while tauri-winres still
/// ships RT_MANIFEST: that is CVT1100 on `gitpulse.exe`.
fn embed_test_manifest() {
    println!("cargo:rerun-if-changed=tests.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests.manifest");
    let path = manifest.display();
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{path}");
}

/// Compiles the Swift Apple Intelligence bridge, when this host can.
///
/// Three things have to be true, and each failure is reported rather than
/// worked around: the target is macOS, `swiftc` exists, and the selected SDK
/// actually contains `FoundationModels.framework`. Command Line Tools alone
/// ships a Swift compiler but an SDK that may predate the framework, and a
/// build that silently produced a binary claiming "Apple Intelligence
/// unavailable" would be saying something about the *user's Mac* that is
/// really about the *build machine*. So the cfg is only set when the bridge is
/// genuinely linked in, and `ai::apple` says "not compiled in" otherwise.
///
/// `GITPULSE_DISABLE_APPLE_INTELLIGENCE=1` forces that second path on a host
/// that could compile it, which is how the fallback is tested.
fn compile_apple_intelligence() {
    // Declared unconditionally so `--cfg` checking knows the name on every
    // platform; without this, clippy's `unexpected_cfgs` fires on Linux.
    println!("cargo:rustc-check-cfg=cfg(apple_intelligence)");
    println!("cargo:rerun-if-changed=swift/AppleIntelligence.swift");
    println!("cargo:rerun-if-env-changed=WAYLODE_DISABLE_APPLE_INTELLIGENCE");
    println!("cargo:rerun-if-env-changed=GITPULSE_DISABLE_APPLE_INTELLIGENCE");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if std::env::var("WAYLODE_DISABLE_APPLE_INTELLIGENCE").as_deref() == Ok("1") {
        println!("cargo:warning=Apple Intelligence bridge disabled by WAYLODE_DISABLE_APPLE_INTELLIGENCE=1");
        return;
    }
    if std::env::var("GITPULSE_DISABLE_APPLE_INTELLIGENCE").as_deref() == Ok("1") {
        println!("cargo:warning=Apple Intelligence bridge disabled by GITPULSE_DISABLE_APPLE_INTELLIGENCE=1");
        return;
    }
    let Some(sdk) = xcrun(&["--sdk", "macosx", "--show-sdk-path"]) else {
        println!("cargo:warning=Apple Intelligence bridge skipped: no macOS SDK from xcrun");
        return;
    };
    let framework =
        std::path::Path::new(&sdk).join("System/Library/Frameworks/FoundationModels.framework");
    if !framework.exists() {
        println!(
            "cargo:warning=Apple Intelligence bridge skipped: {} has no FoundationModels.framework",
            sdk
        );
        return;
    }
    let Some(swiftc) = xcrun(&["--find", "swiftc"]) else {
        println!("cargo:warning=Apple Intelligence bridge skipped: swiftc not found");
        return;
    };
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => {
            println!("cargo:warning=Apple Intelligence bridge skipped: unsupported arch {other:?}");
            return;
        }
    };
    // macOS 26, not the crate's own floor, and this is load-bearing.
    //
    // Every entry point in the shim is `@available(macOS 26.0, *)` guarded, so
    // it genuinely cannot run below that. Building it for an older target
    // instead force-links Swift's back-deployment shims
    // (`swiftCompatibilityConcurrency` and friends), which install their own
    // global-executor hooks into the *whole process* — and that measurably
    // broke an unrelated PTY reader: `terminal_pty_stress`'s
    // `close_wakes_a_reader_blocked_on_a_full_output_window` stopped receiving
    // its 252 KiB flood inside five seconds. Same tree, bridge linked out:
    // 10/10 pass. At target 26 the shims are unnecessary and not linked.
    let deployment = "26.0";
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let library = out.join("libgitpulse_apple_intelligence.a");
    // A build script is its own single-threaded process, which cannot link
    // the crate it builds and has no other thread to inherit a pipe from.
    #[allow(clippy::disallowed_methods)]
    let status = std::process::Command::new(&swiftc)
        .args(["-sdk", &sdk])
        .args(["-target", &format!("{arch}-apple-macosx{deployment}")])
        .args(["-module-name", "GitPulseAppleIntelligence"])
        .args(["-parse-as-library", "-emit-library", "-static", "-O"])
        .arg("-o")
        .arg(&library)
        .arg("swift/AppleIntelligence.swift")
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            println!("cargo:warning=Apple Intelligence bridge skipped: swiftc exited {status}");
            return;
        }
        Err(error) => {
            println!("cargo:warning=Apple Intelligence bridge skipped: swiftc failed: {error}");
            return;
        }
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    println!("cargo:rustc-link-lib=static=gitpulse_apple_intelligence");
    // Weak, because the framework itself only exists from macOS 26. A hard
    // `-framework` reference is a dyld load command, so every GitPulse user on
    // an older macOS would fail to launch at all — for a feature they cannot
    // use. Weak-linking leaves the symbols null there, and every call site is
    // behind `#available(macOS 26.0, *)`.
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-cfg=apple_intelligence");
}

/// Runs a build-host tool and returns its trimmed stdout, or None when it
/// cannot be started, exits non-zero or prints non-UTF-8. The one place this
/// script captures a child's output (the other spawn is the swiftc compile).
fn tool_output(program: &str, args: &[&str]) -> Option<String> {
    // A build script is its own single-threaded process, which cannot link
    // the crate it builds and has no other thread to inherit a pipe from.
    #[allow(clippy::disallowed_methods)]
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_string())
}

/// One `xcrun` lookup, or None when the toolchain cannot answer.
fn xcrun(args: &[&str]) -> Option<String> {
    tool_output("xcrun", args).filter(|value| !value.is_empty())
}
