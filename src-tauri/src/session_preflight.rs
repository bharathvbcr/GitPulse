//! Unified local session preflight for Mavi and Terminal Dock.
//!
//! Advisory UX only: never grants trust and never weakens backend enforcement
//! in [`crate::repository_trust`] or [`crate::mavi`]. Reports the repository's
//! current trust preview alongside `PATH` availability for local coding agent
//! runtimes (`claude`, `codex`, `agy`, and ACP custom launchers from
//! `tools.json`). Remote SSH targets remain on `cmd_mavi_ssh_probe`.

use crate::repository_trust::{TrustPreview, TrustScope};
use crate::tool_config::{CustomLauncherMode, CustomLauncherProfile};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightLauncher {
    pub id: String,
    pub label: String,
    /// `"claude"`, `"codex"`, `"agy"`, or `"acp"`.
    pub backend: String,
    pub binary: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    /// Custom BYO ACP launcher profile id in `tools.json` when `backend == "acp"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionPreflight {
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<TrustPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_error: Option<String>,
    /// True only when an explicit approval covers this checkout (`checkout`, `repository`, or `folder`).
    pub trusted: bool,
    pub launchers: Vec<PreflightLauncher>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_id: Option<String>,
}

fn is_fully_trusted_scope(scope: TrustScope) -> bool {
    matches!(
        scope,
        TrustScope::Checkout | TrustScope::Repository | TrustScope::Folder
    )
}

fn resolve_on_path(
    program: &str,
    path_env: Option<&OsStr>,
    home_env: Option<&OsStr>,
) -> Option<String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved = crate::engine::process::resolve_spawn_program_with(trimmed, path_env, home_env);
    let candidate = Path::new(&resolved);
    if candidate.is_absolute() && candidate.is_file() {
        Some(resolved)
    } else {
        None
    }
}

fn missing_reason(id: &str, label: &str, binary: &str) -> String {
    match id {
        "claude" => "Claude Code is not installed, or not on the PATH Waylode sees.".to_owned(),
        "codex" => "Codex is not installed, or not on the PATH Waylode sees.".to_owned(),
        "agy" => "Antigravity (agy) is not installed, or not on the PATH Waylode sees.".to_owned(),
        _ => format!("{label} ({binary}) was not found on PATH."),
    }
}

fn probe_launchers(
    path_env: Option<&OsStr>,
    home_env: Option<&OsStr>,
    custom_profiles: &[CustomLauncherProfile],
) -> Vec<PreflightLauncher> {
    let extended_path = crate::engine::process::extended_child_path(path_env, home_env);
    let effective_path = extended_path.as_deref().or(path_env);

    let builtins: [(&str, &str, &str, &str); 3] = [
        ("claude", "Claude Code", "claude", "claude"),
        ("codex", "Codex", "codex", "codex"),
        ("agy", "Antigravity", "agy", "agy"),
    ];

    let mut launchers = Vec::with_capacity(builtins.len() + custom_profiles.len());
    for (id, label, backend, binary) in builtins {
        let resolved_path = resolve_on_path(binary, effective_path, home_env);
        let installed = resolved_path.is_some();
        launchers.push(PreflightLauncher {
            id: id.to_owned(),
            label: label.to_owned(),
            backend: backend.to_owned(),
            binary: binary.to_owned(),
            installed,
            resolved_path,
            launcher_id: None,
            reason: if installed {
                None
            } else {
                Some(missing_reason(id, label, binary))
            },
        });
    }

    for profile in custom_profiles {
        if profile.mode != CustomLauncherMode::Acp {
            continue;
        }
        let resolved_path = resolve_on_path(&profile.binary, effective_path, home_env);
        let installed = resolved_path.is_some();
        launchers.push(PreflightLauncher {
            id: format!("acp:{}", profile.id),
            label: profile.label.clone(),
            backend: "acp".to_owned(),
            binary: profile.binary.clone(),
            installed,
            resolved_path,
            launcher_id: Some(profile.id.clone()),
            reason: if installed {
                None
            } else {
                Some(missing_reason(&profile.id, &profile.label, &profile.binary))
            },
        });
    }

    launchers
}

/// Inspects trust status for `repo_path` and `PATH` availability for local
/// agent CLIs (`claude`, `codex`, `agy`, and ACP custom launchers).
pub fn inspect(repo_path: &str) -> SessionPreflight {
    let path_env = std::env::var_os("PATH");
    let home_env = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let custom_profiles = crate::tool_config::custom_launchers();
    inspect_with_env(
        repo_path,
        path_env.as_deref(),
        home_env.as_deref(),
        &custom_profiles,
    )
}

pub(crate) fn inspect_with_env(
    repo_path: &str,
    path_env: Option<&OsStr>,
    home_env: Option<&OsStr>,
    custom_profiles: &[CustomLauncherProfile],
) -> SessionPreflight {
    let (trust, trust_error) = match crate::repository_trust::inspect(repo_path) {
        Ok(preview) => (Some(preview), None),
        Err(err) => (None, Some(err.message().to_string())),
    };
    let trusted = trust
        .as_ref()
        .is_some_and(|preview| is_fully_trusted_scope(preview.scope));
    let launchers = probe_launchers(path_env, home_env, custom_profiles);
    let recommended_id = launchers
        .iter()
        .find(|launcher| launcher.installed)
        .map(|launcher| launcher.id.clone());

    SessionPreflight {
        repo_path: trust
            .as_ref()
            .map(|preview| preview.path.clone())
            .unwrap_or_else(|| repo_path.to_owned()),
        trust,
        trust_error,
        trusted,
        launchers,
        recommended_id,
    }
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_session_preflight(
    repo_path: String,
) -> Result<SessionPreflight, crate::ipc_error::IpcError> {
    crate::commands::off_thread(move || Ok(inspect(&repo_path))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "waylode-preflight-{prefix}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_fake_bin(dir: &Path, name: &str) -> std::path::PathBuf {
        let bin_name = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let path = dir.join(bin_name);
        fs::write(&path, b"#!/bin/sh\nexit 0\n").expect("write fake binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("chmod fake binary");
        }
        path
    }

    fn make_inert_repo(dir: &Path) {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).expect("create objects");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("create refs");
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n",
        )
        .expect("write config");
    }

    #[test]
    fn reports_inert_repo_as_untrusted_and_detects_installed_launchers() {
        let root = unique_temp_dir("inert");
        let repo = root.join("repo");
        let bin_dir = root.join("bin");
        let home_dir = root.join("home");
        fs::create_dir_all(&repo).expect("create repo");
        fs::create_dir_all(&bin_dir).expect("create bin");
        fs::create_dir_all(&home_dir).expect("create home");
        make_inert_repo(&repo);

        let codex_bin = write_fake_bin(&bin_dir, "codex");
        let acp_bin = write_fake_bin(&bin_dir, "my-acp");

        let custom = vec![
            CustomLauncherProfile {
                id: "my-acp".to_owned(),
                label: "My ACP Agent".to_owned(),
                binary: "my-acp".to_owned(),
                args: vec![],
                env: BTreeMap::new(),
                mode: CustomLauncherMode::Acp,
                ready_pattern: None,
            },
            CustomLauncherProfile {
                id: "term-only".to_owned(),
                label: "Terminal Only".to_owned(),
                binary: "codex".to_owned(),
                args: vec![],
                env: BTreeMap::new(),
                mode: CustomLauncherMode::Terminal,
                ready_pattern: None,
            },
        ];

        let report = inspect_with_env(
            &repo.to_string_lossy(),
            Some(bin_dir.as_os_str()),
            Some(home_dir.as_os_str()),
            &custom,
        );

        assert!(!report.trusted, "inert repo must not be treated as trusted");
        assert!(report.trust.is_some());
        assert_eq!(report.trust_error, None);

        let by_id: BTreeMap<&str, &PreflightLauncher> = report
            .launchers
            .iter()
            .map(|l| (l.id.as_str(), l))
            .collect();

        assert!(by_id.contains_key("claude"));
        assert!(by_id.contains_key("codex"));
        assert!(by_id.contains_key("agy"));
        assert!(by_id.contains_key("acp:my-acp"));
        assert!(
            !by_id.contains_key("acp:term-only"),
            "Terminal-mode custom launchers should not be listed as ACP launchers"
        );

        assert!(by_id["codex"].installed);
        assert_eq!(
            by_id["codex"].resolved_path.as_deref(),
            Some(codex_bin.to_string_lossy().as_ref())
        );
        assert!(by_id["acp:my-acp"].installed);
        assert_eq!(by_id["acp:my-acp"].launcher_id.as_deref(), Some("my-acp"));
        assert_eq!(
            by_id["acp:my-acp"].resolved_path.as_deref(),
            Some(acp_bin.to_string_lossy().as_ref())
        );

        // Recommended id should point to an installed launcher.
        assert!(report.recommended_id.is_some());
        let rec = report.recommended_id.as_deref().unwrap();
        assert!(by_id[rec].installed);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn non_repo_path_surfaces_trust_error_without_failing_launcher_probe() {
        let root = unique_temp_dir("nonrepo");
        let bin_dir = root.join("bin");
        let home_dir = root.join("home");
        fs::create_dir_all(&bin_dir).expect("create bin");
        fs::create_dir_all(&home_dir).expect("create home");

        let report = inspect_with_env(
            &root.to_string_lossy(),
            Some(bin_dir.as_os_str()),
            Some(home_dir.as_os_str()),
            &[],
        );

        assert!(!report.trusted);
        assert!(report.trust.is_none());
        assert!(report.trust_error.is_some());
        assert_eq!(report.launchers.len(), 3);

        let _ = fs::remove_dir_all(&root);
    }
}
