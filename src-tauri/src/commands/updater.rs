//! Tauri IPC commands for the custom Rust updater engine.

use super::*;
use crate::desktop::labs_entitlement::resolve_oss_labs_entitlement as resolve_stored_oss_labs_entitlement;
use crate::desktop::updater::{
    apply_staged_update_with_health_check, channel_status,
    check_channel_manifest_with_broker_async, compiled_updater_keyring, configured_broker_config,
    default_staging_dir, detect_install_method, download_and_stage_update_with_keyring,
    evaluate_update_readiness, load_channel, load_staged_update, query_broker_entitlement,
    resolve_oss_labs_entitlement, rollback_last_swap, set_channel_with_entitlement,
    ApplySwapOutcome, BusyWorkloadSnapshot, DowngradePolicy, DowngradeReason, InstallKind,
    LabsEntitlementState, ReleaseChannel, RollbackOutcome, StagedUpdate, UpdateCheck,
    UpdateReadiness, UpdaterBrokerConfig, UpdaterChannelStatus, ValidatedUpdate,
    VerifiedUpdaterTarget,
};
use crate::enterprise_policy::load_enterprise_policy;
use std::path::PathBuf;

async fn resolve_oss_entitlement(
    entitlement_token: Option<&str>,
) -> (LabsEntitlementState, Option<UpdaterBrokerConfig>) {
    if let Some(broker) = configured_broker_config() {
        let state = query_broker_entitlement(&broker).await;
        if !matches!(state, LabsEntitlementState::NotEntitled { .. }) {
            return (state, Some(broker));
        }
        let token_state = resolve_oss_labs_entitlement(entitlement_token);
        if !matches!(token_state, LabsEntitlementState::NotEntitled { .. }) {
            return (token_state, Some(broker));
        }
        if entitlement_token.is_none() {
            let stored_state = resolve_stored_oss_labs_entitlement();
            if !matches!(stored_state, LabsEntitlementState::NotEntitled { .. }) {
                return (stored_state, Some(broker));
            }
        }
        return (state, Some(broker));
    }
    let token_state = resolve_oss_labs_entitlement(entitlement_token);
    if !matches!(token_state, LabsEntitlementState::NotEntitled { .. })
        || entitlement_token.is_some()
    {
        return (token_state, None);
    }
    let stored_state = resolve_stored_oss_labs_entitlement();
    if !matches!(stored_state, LabsEntitlementState::NotEntitled { .. }) {
        return (stored_state, None);
    }
    (token_state, None)
}

#[tauri::command(async)]
pub async fn cmd_updater_channel_status() -> Result<UpdaterChannelStatus, IpcError> {
    off_thread(|| channel_status().map_err(|e| CommandError::from(e.to_string()))).await
}

#[tauri::command(async)]
pub async fn cmd_updater_set_channel(
    channel: String,
    entitlement_token: Option<String>,
) -> Result<UpdaterChannelStatus, IpcError> {
    let parsed = ReleaseChannel::parse(&channel).map_err(|e| IpcError::from(e.to_string()))?;
    let (entitlement, _broker) = resolve_oss_entitlement(entitlement_token.as_deref()).await;
    off_thread(move || {
        set_channel_with_entitlement(parsed, &entitlement)
            .map_err(|e| CommandError::from(e.to_string()))?;
        channel_status().map_err(|e| CommandError::from(e.to_string()))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_updater_check(
    channel: Option<String>,
    manual: Option<bool>,
    confirm_labs_to_oss_downgrade: Option<bool>,
    entitlement_token: Option<String>,
) -> Result<UpdateCheck, IpcError> {
    let current_channel = load_channel().unwrap_or(ReleaseChannel::OssStable);
    let requested = match channel {
        Some(raw) => ReleaseChannel::parse(&raw).map_err(|e| IpcError::from(e.to_string()))?,
        None => current_channel,
    };
    let (entitlement, broker) =
        if requested.requires_labs_entitlement() || current_channel.requires_labs_entitlement() {
            resolve_oss_entitlement(entitlement_token.as_deref()).await
        } else {
            (
                LabsEntitlementState::NotEntitled {
                    reason: "OSS channel does not require Labs entitlement".to_string(),
                },
                None,
            )
        };
    let downgrade_policy = if confirm_labs_to_oss_downgrade.unwrap_or(false) {
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::UserConfirmed,
        }
    } else if matches!(entitlement, LabsEntitlementState::Revoked { .. }) {
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::EntitlementRevoked,
        }
    } else {
        DowngradePolicy::Disallow
    };
    let effective_requested = if matches!(entitlement, LabsEntitlementState::Revoked { .. })
        && requested.requires_labs_entitlement()
    {
        ReleaseChannel::OssStable
    } else {
        requested
    };
    Ok(check_channel_manifest_with_broker_async(
        current_channel,
        effective_requested,
        manual.unwrap_or(true),
        &entitlement,
        downgrade_policy,
        broker.as_ref(),
    )
    .await)
}

#[tauri::command(async)]
pub async fn cmd_updater_download_and_stage(
    target: VerifiedUpdaterTarget,
    is_downgrade: Option<bool>,
    entitlement_token: Option<String>,
) -> Result<StagedUpdate, IpcError> {
    let staging_dir = default_staging_dir().map_err(|e| IpcError::from(e.to_string()))?;
    let keyring = compiled_updater_keyring().map_err(|e| IpcError::from(e.to_string()))?;
    let policy = load_enterprise_policy();
    let (entitlement, _broker) = if target.channel.requires_labs_entitlement() {
        resolve_oss_entitlement(entitlement_token.as_deref()).await
    } else {
        (
            LabsEntitlementState::NotEntitled {
                reason: "OSS channel does not require Labs entitlement".to_string(),
            },
            None,
        )
    };
    download_and_stage_update_with_keyring(
        &staging_dir,
        &target,
        &keyring,
        &policy,
        &entitlement,
        is_downgrade.unwrap_or(false),
    )
    .await
    .map_err(|e| IpcError::from(e.to_string()))
}

#[tauri::command(async)]
pub async fn cmd_updater_readiness(
    version: String,
    channel: String,
    workload: Option<BusyWorkloadSnapshot>,
) -> Result<UpdateReadiness, IpcError> {
    off_thread(move || {
        let parsed =
            ReleaseChannel::parse(&channel).map_err(|e| CommandError::from(e.to_string()))?;
        let update = ValidatedUpdate {
            version,
            channel: parsed,
            sha256: String::new(),
            url: String::new(),
            signature_verified: true,
        };
        Ok(evaluate_update_readiness(
            &update,
            &workload.unwrap_or_default(),
        ))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_updater_apply(
    install_target: Option<String>,
    workload: Option<BusyWorkloadSnapshot>,
) -> Result<ApplySwapOutcome, IpcError> {
    off_thread(move || {
        let staging_dir = default_staging_dir().map_err(|e| CommandError::from(e.to_string()))?;
        let staged = load_staged_update(&staging_dir)
            .map_err(|e| CommandError::from(e.to_string()))?
            .ok_or_else(|| CommandError::from("no staged update found".to_string()))?;
        let keyring = compiled_updater_keyring().map_err(|e| CommandError::from(e.to_string()))?;
        let install_kind = InstallKind::from_install_method(detect_install_method());
        let target_path = match install_target {
            Some(p) => PathBuf::from(p),
            None => std::env::current_exe()
                .map_err(|e| CommandError::from(format!("cannot resolve current_exe: {e}")))?,
        };
        let policy = load_enterprise_policy();
        apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            install_kind,
            &target_path,
            crate::desktop::updater::CURRENT_VERSION,
            &keyring,
            &workload.unwrap_or_default(),
            &policy,
            |swapped| {
                if swapped.exists() {
                    Ok(())
                } else {
                    Err("swapped binary missing after atomic rename".to_string())
                }
            },
        )
        .map_err(|e| CommandError::from(e.to_string()))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_updater_rollback() -> Result<RollbackOutcome, IpcError> {
    off_thread(|| {
        let staging_dir = default_staging_dir().map_err(|e| CommandError::from(e.to_string()))?;
        rollback_last_swap(&staging_dir).map_err(|e| CommandError::from(e.to_string()))
    })
    .await
}
