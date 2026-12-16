//! In-app updater IPC commands (`cmd_updater_*`) backed by `desktop::updater`
//! and `tauri_plugin_updater`.
//!
//! All network checks are opt-in and carry zero PII (no device ID, username,
//! repo path, or local rollout seed is ever transmitted).

use super::*;
use crate::desktop::updater::{
    self, BusyWorkloadSnapshot, ChannelManifest, ReleaseChannel, UpdaterChannelStatus,
    UpdaterCheckResult, UpdaterError, UpdaterInstallResult, UpdaterPolicyOutcome,
    UpdaterRollbackStatus,
};
use tauri::{Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

/// Event emitted during in-app update download/verification progress.
pub const UPDATER_PROGRESS_EVENT: &str = "waylode-updater-progress";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdaterProgressPayload {
    version: String,
    stage: String,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    percent: Option<u8>,
}

fn current_workload_snapshot(app: &AppHandle) -> BusyWorkloadSnapshot {
    let active_agent_runs = app
        .try_state::<crate::mavi::MaviState>()
        .map(|_| 0usize)
        .unwrap_or(0);
    let ptyd_preserved_terminals = app
        .try_state::<crate::terminal::TerminalSessions>()
        .and_then(|s| crate::terminal::session_attachment_counts(&s))
        .map(|(attached, detached)| attached.saturating_add(detached))
        .unwrap_or(0);
    BusyWorkloadSnapshot {
        active_build_leases: 0,
        active_agent_runs,
        active_git_mutations: 0,
        ptyd_preserved_terminals,
    }
}

async fn fetch_manifest_json(url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent(format!("Waylode/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("failed to build updater HTTP client: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("failed to fetch update manifest: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "update manifest endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    resp.text()
        .await
        .map_err(|e| format!("failed to read update manifest body: {e}"))
}

#[tauri::command(async)]
pub async fn cmd_updater_channel_status() -> Result<UpdaterChannelStatus, IpcError> {
    off_thread(|| updater::channel_status().map_err(|e| CommandError::from(e.to_string()))).await
}

#[tauri::command(async)]
pub async fn cmd_updater_set_channel(channel: String) -> Result<UpdaterChannelStatus, IpcError> {
    off_thread(move || {
        updater::set_channel(&channel).map_err(|e| CommandError::from(e.to_string()))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_updater_rollback_status() -> Result<UpdaterRollbackStatus, IpcError> {
    off_thread(|| updater::rollback_status().map_err(|e| CommandError::from(e.to_string()))).await
}

#[tauri::command(async)]
pub async fn cmd_updater_check(
    channel: Option<String>,
    _manual: Option<bool>,
) -> UpdaterCheckResult {
    let install_method = crate::updates::detect_install_method().to_string();
    let in_app_supported = updater::supports_in_app_update(&install_method);
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let release_url = crate::updates::releases_url();

    let requested_override = channel;
    let prep = off_thread(move || {
        let state_path =
            updater::default_updater_state_path().map_err(|e| CommandError::from(e.to_string()))?;
        let state = updater::load_updater_state_from(&state_path)
            .map_err(|e| CommandError::from(e.to_string()))?;
        let policy = updater::load_updater_policy();
        let (effective_channel, _note) = if let Some(ref raw) = requested_override {
            let parsed =
                ReleaseChannel::parse(raw).map_err(|e| CommandError::from(e.to_string()))?;
            match updater::check_channel_eligibility(parsed) {
                updater::ChannelEligibilityDecision::Allowed => (parsed, None),
                updater::ChannelEligibilityDecision::FallbackToStable { reason } => {
                    (ReleaseChannel::Stable, Some(reason))
                }
            }
        } else {
            updater::resolve_effective_channel_with(
                &state_path,
                &policy,
                updater::check_channel_eligibility,
            )
            .map_err(|e| CommandError::from(e.to_string()))?
        };

        let custom_base = match &policy {
            UpdaterPolicyOutcome::Loaded { policy, .. } => policy.custom_update_base_url.as_deref(),
            _ => None,
        };
        let manifest_url = updater::channel_manifest_url(effective_channel, custom_base);
        Ok((state, policy, effective_channel, manifest_url))
    })
    .await;

    let (state, policy, effective_channel, manifest_url) = match prep {
        Ok(tuple) => tuple,
        Err(err) => {
            return UpdaterCheckResult {
                current_version,
                latest_version: String::new(),
                update_available: false,
                checked: false,
                channel: ReleaseChannel::Stable.as_str().to_string(),
                install_method,
                in_app_supported,
                critical: false,
                delta_available: false,
                halted: false,
                rollout_deferred: false,
                release_url,
                notes: None,
                pub_date: None,
                error: Some(err.message),
            };
        }
    };

    let manifest_raw = match fetch_manifest_json(&manifest_url).await {
        Ok(body) => body,
        Err(err) => {
            return UpdaterCheckResult {
                current_version,
                latest_version: String::new(),
                update_available: false,
                checked: false,
                channel: effective_channel.as_str().to_string(),
                install_method,
                in_app_supported,
                critical: false,
                delta_available: false,
                halted: false,
                rollout_deferred: false,
                release_url,
                notes: None,
                pub_date: None,
                error: Some(err),
            };
        }
    };

    let outcome = off_thread(move || {
        let manifest: ChannelManifest = serde_json::from_str(&manifest_raw)
            .map_err(|e| CommandError::from(format!("invalid channel manifest JSON: {e}")))?;
        let pubkey =
            updater::embedded_updater_pubkey().map_err(|e| CommandError::from(e.to_string()))?;
        let target = updater::current_platform_target();

        match updater::verify_channel_manifest(
            &manifest,
            &current_version,
            &state,
            effective_channel,
            target,
            &pubkey,
            &policy,
        ) {
            Ok(verified) => Ok(UpdaterCheckResult {
                current_version: current_version.clone(),
                latest_version: verified.version.clone(),
                update_available: true,
                checked: true,
                channel: effective_channel.as_str().to_string(),
                install_method: install_method.clone(),
                in_app_supported,
                critical: verified.critical,
                delta_available: verified.delta.is_some(),
                halted: false,
                rollout_deferred: false,
                release_url: crate::updates::release_tag_url(&format!("v{}", verified.version)),
                notes: verified.notes,
                pub_date: verified.pub_date,
                error: None,
            }),
            Err(UpdaterError::DowngradeRefused { .. }) => Ok(UpdaterCheckResult {
                current_version: current_version.clone(),
                latest_version: current_version.clone(),
                update_available: false,
                checked: true,
                channel: effective_channel.as_str().to_string(),
                install_method: install_method.clone(),
                in_app_supported,
                critical: false,
                delta_available: false,
                halted: false,
                rollout_deferred: false,
                release_url: release_url.clone(),
                notes: None,
                pub_date: None,
                error: None,
            }),
            Err(UpdaterError::ReleaseHalted(_)) => Ok(UpdaterCheckResult {
                current_version: current_version.clone(),
                latest_version: current_version.clone(),
                update_available: false,
                checked: true,
                channel: effective_channel.as_str().to_string(),
                install_method: install_method.clone(),
                in_app_supported,
                critical: false,
                delta_available: false,
                halted: true,
                rollout_deferred: false,
                release_url: release_url.clone(),
                notes: None,
                pub_date: None,
                error: None,
            }),
            Err(UpdaterError::RolloutDeferred { .. }) => Ok(UpdaterCheckResult {
                current_version: current_version.clone(),
                latest_version: current_version.clone(),
                update_available: false,
                checked: true,
                channel: effective_channel.as_str().to_string(),
                install_method: install_method.clone(),
                in_app_supported,
                critical: false,
                delta_available: false,
                halted: false,
                rollout_deferred: true,
                release_url: release_url.clone(),
                notes: None,
                pub_date: None,
                error: None,
            }),
            Err(err) => Err(CommandError::from(err.to_string())),
        }
    })
    .await;

    match outcome {
        Ok(res) => res,
        Err(err) => UpdaterCheckResult {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: String::new(),
            update_available: false,
            checked: false,
            channel: ReleaseChannel::Stable.as_str().to_string(),
            install_method: crate::updates::detect_install_method().to_string(),
            in_app_supported,
            critical: false,
            delta_available: false,
            halted: false,
            rollout_deferred: false,
            release_url: crate::updates::releases_url(),
            notes: None,
            pub_date: None,
            error: Some(err.message),
        },
    }
}

#[tauri::command(async)]
pub async fn cmd_updater_install(
    app: AppHandle,
    version: String,
    defer_if_busy: Option<bool>,
) -> Result<UpdaterInstallResult, IpcError> {
    let install_method = crate::updates::detect_install_method();
    if !updater::supports_in_app_update(install_method) {
        return Ok(UpdaterInstallResult {
            version,
            status: "manual_required".to_string(),
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: vec![format!(
                "in-app replacement is not supported for '{install_method}'"
            )],
            ptyd_note: "waylode-ptyd preserves terminal sessions across restart.".to_string(),
            fallback_reason: Some(format!(
                "Use your package manager or move Waylode.app to /Applications ({install_method})."
            )),
            error: None,
        });
    }

    let policy = updater::load_updater_policy();
    // Enforce enterprise policy unconditionally regardless of caller's defer_if_busy preference.
    match &policy {
        UpdaterPolicyOutcome::Loaded { policy: p, .. } if p.updates_disabled == Some(true) => {
            return Err(IpcError::from(
                "updates are disabled by enterprise policy".to_string(),
            ));
        }
        UpdaterPolicyOutcome::Rejected { reason, .. } => {
            return Err(IpcError::from(format!(
                "updates are disabled because enterprise policy failed validation: {reason}"
            )));
        }
        _ => {}
    }

    let state_path =
        updater::default_updater_state_path().map_err(|e| IpcError::from(e.to_string()))?;
    let state =
        updater::load_updater_state_from(&state_path).map_err(|e| IpcError::from(e.to_string()))?;
    let (channel, _) = updater::resolve_effective_channel_with(
        &state_path,
        &policy,
        updater::check_channel_eligibility,
    )
    .map_err(|e| IpcError::from(e.to_string()))?;

    let workload = current_workload_snapshot(&app);
    let readiness =
        updater::evaluate_update_readiness_with_policy(&version, channel, &workload, &policy);
    if defer_if_busy.unwrap_or(true) && !readiness.ready_to_restart {
        return Ok(UpdaterInstallResult {
            version,
            status: readiness.status,
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: readiness.defer_reasons,
            ptyd_note: readiness.ptyd_note,
            fallback_reason: None,
            error: None,
        });
    }

    let custom_base = match &policy {
        UpdaterPolicyOutcome::Loaded { policy, .. } => policy.custom_update_base_url.as_deref(),
        _ => None,
    };
    let manifest_url = updater::channel_manifest_url(channel, custom_base);

    // Fetch and verify the signed channel manifest BEFORE querying the plugin or staging rollback.
    let manifest_raw = fetch_manifest_json(&manifest_url)
        .await
        .map_err(IpcError::from)?;
    let manifest: ChannelManifest = serde_json::from_str(&manifest_raw)
        .map_err(|e| IpcError::from(format!("invalid channel manifest JSON: {e}")))?;
    let pubkey = updater::embedded_updater_pubkey().map_err(|e| IpcError::from(e.to_string()))?;
    let target = updater::current_platform_target();
    let verified = updater::verify_channel_manifest(
        &manifest,
        env!("CARGO_PKG_VERSION"),
        &state,
        channel,
        target,
        &pubkey,
        &policy,
    )
    .map_err(|e| IpcError::from(e.to_string()))?;

    if verified.version.trim_start_matches('v') != version.trim_start_matches('v') {
        return Err(IpcError::from(format!(
            "channel feed now serves {} instead of requested {}; re-check for updates before installing",
            verified.version, version
        )));
    }

    let endpoint = url::Url::parse(&manifest_url)
        .map_err(|e| IpcError::from(format!("invalid endpoint URL: {e}")))?;

    let updater_handle = app
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|e| IpcError::from(e.to_string()))?
        .build()
        .map_err(|e| IpcError::from(e.to_string()))?;

    let Some(update) = updater_handle
        .check()
        .await
        .map_err(|e| IpcError::from(e.to_string()))?
    else {
        return Ok(UpdaterInstallResult {
            version,
            status: "up_to_date".to_string(),
            used_delta: false,
            ready_to_restart: false,
            defer_reasons: Vec::new(),
            ptyd_note: readiness.ptyd_note,
            fallback_reason: None,
            error: None,
        });
    };

    if update.version.trim_start_matches('v') != verified.version.trim_start_matches('v') {
        return Err(IpcError::from(format!(
            "updater plugin resolved {} which does not match verified release {}",
            update.version, verified.version
        )));
    }

    // Snapshot known-good bundle & write pending-update state atomically only after
    // the exact verified release is confirmed ready for download/install.
    let exe = std::env::current_exe().map_err(|e| {
        IpcError::from(format!(
            "cannot locate current executable for rollback: {e}"
        ))
    })?;
    let cfg_dir =
        updater::default_updater_config_dir().map_err(|e| IpcError::from(e.to_string()))?;
    let backup_dir = cfg_dir.join("rollback-backups");
    updater::prepare_rollback_snapshot(
        &state_path,
        env!("CARGO_PKG_VERSION"),
        &verified.version,
        &exe,
        &backup_dir,
    )
    .map_err(|e| IpcError::from(format!("failed to snapshot bundle before update: {e}")))?;

    let progress_app = app.clone();
    let progress_ver = update.version.clone();
    let mut downloaded: u64 = 0;

    if let Err(err) = update
        .download_and_install(
            move |chunk_len, content_len| {
                downloaded = downloaded.saturating_add(chunk_len as u64);
                let percent = content_len
                    .filter(|&t| t > 0)
                    .map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as u8);
                let _ = progress_app.emit(
                    UPDATER_PROGRESS_EVENT,
                    UpdaterProgressPayload {
                        version: progress_ver.clone(),
                        stage: "downloading".to_string(),
                        downloaded_bytes: downloaded,
                        total_bytes: content_len,
                        percent,
                    },
                );
            },
            || {},
        )
        .await
    {
        let _ = updater::clear_pending_rollback(&state_path);
        return Err(IpcError::from(err.to_string()));
    }

    let _ = app.emit(
        UPDATER_PROGRESS_EVENT,
        UpdaterProgressPayload {
            version: update.version.clone(),
            stage: "installed".to_string(),
            downloaded_bytes: downloaded,
            total_bytes: Some(downloaded),
            percent: Some(100),
        },
    );

    Ok(UpdaterInstallResult {
        version: update.version,
        status: "installed_restart_required".to_string(),
        used_delta: false,
        ready_to_restart: readiness.ready_to_restart,
        defer_reasons: readiness.defer_reasons,
        ptyd_note: readiness.ptyd_note,
        fallback_reason: None,
        error: None,
    })
}
