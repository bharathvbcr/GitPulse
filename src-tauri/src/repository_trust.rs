//! Repository trust facade re-exporting `waylode_core::repository_trust` with
//! desktop Tauri command wrappers and admission integration tests.

pub use waylode_core::repository_trust::*;

/// True in the build that has no desktop app to grant trust in.
pub(crate) const HEADLESS: bool = cfg!(not(feature = "gui"));

#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_list_trusted_repositories() -> Result<Vec<TrustedRepositoryEntry>, String> {
    let root = persistent_root().map_err(|e| e.message().to_string())?;
    let effective = if root.exists() {
        root
    } else if let Some(legacy) = legacy_persistent_root().filter(|p| p.is_dir()) {
        legacy
    } else {
        root
    };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    list_trusted_repositories_in(&effective, cfg!(not(test)), home.as_deref())
        .map_err(|e| e.message().to_string())
}

#[cfg(test)]
mod admission_tests;
