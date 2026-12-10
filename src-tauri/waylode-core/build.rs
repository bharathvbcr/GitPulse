fn main() {
    emit_tauri_root();
    emit_engine_label();
    emit_build_id();
    compile_apple_intelligence();
}

/// Exposes the parent `src-tauri/` directory so core tests that inspect
/// `src/`, `vendored/`, or `../plugins/waylode/` resolve identically whether
/// built from `waylode-core` or `waylode-desktop`.
fn emit_tauri_root() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tauri_root = manifest_dir
        .parent()
        .expect("waylode-core must live directly under src-tauri");
    println!(
        "cargo:rustc-env=WAYLODE_TAURI_ROOT={}",
        tauri_root.display()
    );
}

fn emit_build_id() {
    println!("cargo:rerun-if-env-changed=WAYLODE_BUILD_ID");
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown-target".to_string());
    let git = |args: &[&str]| tool_output("git", args);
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

fn emit_engine_label() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tauri_root = manifest_dir
        .parent()
        .expect("waylode-core must live directly under src-tauri");
    let vendor_json = tauri_root.join("vendored/VENDOR.json");
    let redact_toml = tauri_root.join("vendored/dc-redact/Cargo.toml");
    println!("cargo:rerun-if-changed={}", vendor_json.display());
    println!("cargo:rerun-if-changed={}", redact_toml.display());
    let manifest = std::fs::read_to_string(&redact_toml)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", redact_toml.display()));
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("vendored/dc-redact/Cargo.toml has no `version = \"...\"` line"));
    let vendor = std::fs::read_to_string(&vendor_json)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", vendor_json.display()));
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

fn compile_apple_intelligence() {
    println!("cargo:rustc-check-cfg=cfg(apple_intelligence)");
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let swift_file = manifest_dir
        .parent()
        .expect("waylode-core must live directly under src-tauri")
        .join("swift/AppleIntelligence.swift");
    println!("cargo:rerun-if-changed={}", swift_file.display());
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
    let deployment = "26.0";
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let library = out.join("libgitpulse_apple_intelligence.a");
    #[allow(clippy::disallowed_methods)]
    let status = std::process::Command::new(&swiftc)
        .args(["-sdk", &sdk])
        .args(["-target", &format!("{arch}-apple-macosx{deployment}")])
        .args(["-module-name", "GitPulseAppleIntelligence"])
        .args(["-parse-as-library", "-emit-library", "-static", "-O"])
        .arg("-o")
        .arg(&library)
        .arg(&swift_file)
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
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-cfg=apple_intelligence");
}

fn tool_output(program: &str, args: &[&str]) -> Option<String> {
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

fn xcrun(args: &[&str]) -> Option<String> {
    tool_output("xcrun", args).filter(|value| !value.is_empty())
}
