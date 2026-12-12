fn main() {
    emit_engine_label();
    emit_build_id();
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
    let vendor_dir = std::path::Path::new("../../src-tauri/vendored");
    let vendor_json = vendor_dir.join("VENDOR.json");
    let redact_toml = vendor_dir.join("dc-redact/Cargo.toml");
    println!("cargo:rerun-if-changed={}", vendor_json.display());
    println!("cargo:rerun-if-changed={}", redact_toml.display());
    let manifest = std::fs::read_to_string(&redact_toml)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", redact_toml.display()));
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("dc-redact/Cargo.toml has no `version = \"...\"` line"));
    let vendor = std::fs::read_to_string(&vendor_json)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", vendor_json.display()));
    let entry = vendor
        .split_once("\"name\": \"dc-redact\"")
        .unwrap_or_else(|| panic!("VENDOR.json has no dc-redact entry"))
        .1;
    let commit = entry
        .split_once("\"commit\": \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(commit, _)| commit)
        .unwrap_or_else(|| panic!("VENDOR.json's dc-redact entry has no commit"));
    if commit.len() < 8 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        panic!("VENDOR.json's dc-redact commit {commit:?} is not a commit hash");
    }
    println!(
        "cargo:rustc-env=WAYLODE_DC_REDACT_ENGINE=dc-redact {version} (devcouncil@{})",
        &commit[..8]
    );
}

fn tool_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(text.trim().to_string())
}
