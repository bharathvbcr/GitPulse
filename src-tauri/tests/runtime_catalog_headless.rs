//! Integration tests for `RuntimeDependencyCatalog` that run under both default
//! and `--no-default-features` (headless) builds.

use waylode_lib::tool_install::runtime_catalog::{RuntimeDepId, RuntimeDependencyCatalog};

#[test]
fn catalog_includes_bwrap_only_on_linux() {
    let mac = RuntimeDepId::catalog_for_os("macos");
    assert_eq!(mac.len(), 7);
    assert!(!mac.contains(&RuntimeDepId::Bwrap));

    let win = RuntimeDepId::catalog_for_os("windows");
    assert_eq!(win.len(), 7);
    assert!(!win.contains(&RuntimeDepId::Bwrap));

    let linux = RuntimeDepId::catalog_for_os("linux");
    assert_eq!(linux.len(), 8);
    assert!(linux.contains(&RuntimeDepId::Bwrap));
}

#[test]
fn plans_resolve_across_macos_windows_and_linux_with_no_shell_rc_edits() {
    let all = |_: &str| true;
    let mac_go = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "macos", &all);
    assert!(mac_go.can_execute);
    assert_eq!(mac_go.display_command, "brew install go");
    assert!(!mac_go.modifies_shell_rc);

    let mac_cargo = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Cargo, "macos", &all);
    assert!(mac_cargo.display_command.contains("--no-modify-path"));
    assert!(!mac_cargo.modifies_shell_rc);

    let win_go = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "windows", &all);
    assert!(win_go.can_execute);
    assert_eq!(
        win_go.display_command,
        "winget install --id GoLang.Go -e --source winget"
    );

    let apt = |t: &str| matches!(t, "apt-get" | "sudo");
    let linux_go = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "linux", &apt);
    assert!(linux_go.can_execute);
    assert_eq!(linux_go.copy_command, "sudo apt-get install -y golang-go");
    assert!(linux_go.requires_elevation);

    let linux_bwrap = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Bwrap, "linux", &apt);
    assert!(linux_bwrap.can_execute);
    assert_eq!(
        linux_bwrap.argv,
        vec!["sudo", "apt-get", "install", "-y", "bubblewrap"]
    );

    let none = |_: &str| false;
    let missing_brew = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Git, "macos", &none);
    assert!(!missing_brew.can_execute);
    assert!(missing_brew.unavailable_reason.is_some());
    assert_eq!(missing_brew.copy_command, "brew install git");
}

#[test]
fn run_install_enforces_explicit_confirmation_gate() {
    let err = RuntimeDependencyCatalog::run_install(RuntimeDepId::Go, false)
        .expect_err("unconfirmed install must fail closed");
    assert!(err.contains("explicit user confirmation"));
}

#[test]
fn preflight_probes_live_host_dependencies_without_panicking() {
    let report = RuntimeDependencyCatalog::preflight();
    assert_eq!(report.host_os, std::env::consts::OS);
    let ids: Vec<RuntimeDepId> = report.dependencies.iter().map(|d| d.id).collect();
    assert!(ids.contains(&RuntimeDepId::Git));
    assert!(ids.contains(&RuntimeDepId::Gh));
    assert!(ids.contains(&RuntimeDepId::Cargo));
    assert!(ids.contains(&RuntimeDepId::CCompiler));
    assert!(ids.contains(&RuntimeDepId::Go));
    assert!(ids.contains(&RuntimeDepId::Claude));
    assert!(ids.contains(&RuntimeDepId::Codex));
    if cfg!(target_os = "linux") {
        assert!(ids.contains(&RuntimeDepId::Bwrap));
    }
}
