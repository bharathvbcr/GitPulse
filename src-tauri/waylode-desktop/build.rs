#[path = "../build_support/app_commands.rs"]
mod app_commands;

fn main() {
    emit_tauri_root();
    embed_test_manifest();
    build_tauri();
}

fn emit_tauri_root() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tauri_root = manifest_dir
        .parent()
        .expect("waylode-desktop must live directly under src-tauri");
    println!(
        "cargo:rustc-env=WAYLODE_TAURI_ROOT={}",
        tauri_root.display()
    );
}

fn build_tauri() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let lib_rs_path = manifest_dir
        .parent()
        .expect("waylode-desktop must live directly under src-tauri")
        .join("src/lib.rs");
    println!("cargo:rerun-if-changed={}", lib_rs_path.display());
    let lib_rs = std::fs::read_to_string(&lib_rs_path)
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

fn embed_test_manifest() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest = manifest_dir
        .parent()
        .expect("waylode-desktop must live directly under src-tauri")
        .join("tests.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let path = manifest.display();
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{path}");
}
