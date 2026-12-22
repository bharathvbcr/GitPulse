//! Tauri IPC commands for the custom Rust updater engine.

use super::*;
use crate::desktop::labs_entitlement::resolve_oss_labs_entitlement as resolve_stored_oss_labs_entitlement;
use crate::desktop::updater::{
    apply_staged_update_with_health_check, channel_status,
    check_channel_manifest_under_policy_async, compiled_updater_keyring, configured_broker_config,
    default_channel_path, default_staging_dir, detect_install_method,
    download_and_stage_update_with_keyring, evaluate_update_readiness, load_channel_with_policy,
    load_staged_update, query_broker_entitlement, resolve_oss_labs_entitlement, rollback_last_swap,
    set_channel_with_policy_and_entitlement, updates_disabled_by_policy, ApplySwapOutcome,
    BusyWorkloadSnapshot, DowngradePolicy, DowngradeReason, InstallKind, LabsEntitlementState,
    ReleaseChannel, RollbackOutcome, StagedUpdate, UpdateCheck, UpdateReadiness,
    UpdaterBrokerConfig, UpdaterChannelStatus, UpdaterError, ValidatedUpdate,
    VerifiedUpdaterTarget,
};
use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use std::path::PathBuf;

/// What a command reads from this machine before it may ask the network.
struct UpdaterContext {
    policy: PolicyLoadOutcome,
    /// The entitlement broker and session token, when both are configured.
    broker: Option<UpdaterBrokerConfig>,
    channel_path: PathBuf,
}

impl UpdaterContext {
    fn load() -> Result<Self, IpcError> {
        Ok(Self {
            policy: load_enterprise_policy(),
            broker: configured_broker_config(),
            channel_path: default_channel_path().map_err(|e| IpcError::from(e.to_string()))?,
        })
    }

    /// The Labs entitlement, asked for only when `needed`. The broker is sent
    /// the account session token, so an install whose policy disables updates
    /// is refused before that, and an OSS channel never gets that far.
    async fn entitlement(
        &self,
        needed: bool,
        entitlement_token: Option<&str>,
    ) -> Result<(LabsEntitlementState, Option<&UpdaterBrokerConfig>), UpdaterError> {
        if let Some(err) = updates_disabled_by_policy(&self.policy) {
            return Err(err);
        }
        if !needed {
            return Ok((
                LabsEntitlementState::NotEntitled {
                    reason: "OSS channel does not require Labs entitlement".to_string(),
                },
                None,
            ));
        }
        let state = resolve_oss_entitlement(self.broker.as_ref(), entitlement_token).await;
        Ok((state, self.broker.as_ref()))
    }
}

async fn resolve_oss_entitlement(
    broker: Option<&UpdaterBrokerConfig>,
    entitlement_token: Option<&str>,
) -> LabsEntitlementState {
    let broker_state = match broker {
        Some(broker) => Some(query_broker_entitlement(broker).await),
        None => None,
    };
    if let Some(state) = &broker_state {
        if !matches!(state, LabsEntitlementState::NotEntitled { .. }) {
            return state.clone();
        }
    }
    let token_state = resolve_oss_labs_entitlement(entitlement_token);
    if !matches!(token_state, LabsEntitlementState::NotEntitled { .. }) {
        return token_state;
    }
    if entitlement_token.is_none() {
        let stored_state = resolve_stored_oss_labs_entitlement();
        if !matches!(stored_state, LabsEntitlementState::NotEntitled { .. }) {
            return stored_state;
        }
    }
    broker_state.unwrap_or(token_state)
}

async fn set_channel_in(
    context: &UpdaterContext,
    channel: ReleaseChannel,
    entitlement_token: Option<&str>,
) -> Result<(), UpdaterError> {
    let (entitlement, _broker) = context
        .entitlement(channel.requires_labs_entitlement(), entitlement_token)
        .await?;
    set_channel_with_policy_and_entitlement(
        &context.channel_path,
        channel,
        &context.policy,
        &entitlement,
    )
}

async fn check_in(
    context: &UpdaterContext,
    channel: Option<ReleaseChannel>,
    manual: bool,
    confirm_labs_to_oss_downgrade: bool,
    entitlement_token: Option<&str>,
) -> UpdateCheck {
    let current_channel = load_channel_with_policy(&context.channel_path, &context.policy)
        .unwrap_or(ReleaseChannel::OssStable);
    let requested = channel.unwrap_or(current_channel);
    // An install on a Labs channel asks even when it requests an OSS one: a
    // revoked entitlement is what lets it go back without a confirmation.
    let needed =
        requested.requires_labs_entitlement() || current_channel.requires_labs_entitlement();
    let (entitlement, broker) = match context.entitlement(needed, entitlement_token).await {
        Ok(resolved) => resolved,
        Err(err) => return UpdateCheck::failed_on(requested, err.to_string()),
    };
    let revoked = matches!(entitlement, LabsEntitlementState::Revoked { .. });
    let downgrade_policy = if confirm_labs_to_oss_downgrade {
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::UserConfirmed,
        }
    } else if revoked {
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::EntitlementRevoked,
        }
    } else {
        DowngradePolicy::Disallow
    };
    let effective_requested = if revoked && requested.requires_labs_entitlement() {
        ReleaseChannel::OssStable
    } else {
        requested
    };
    check_channel_manifest_under_policy_async(
        &context.policy,
        current_channel,
        effective_requested,
        manual,
        &entitlement,
        downgrade_policy,
        broker,
    )
    .await
}

async fn download_and_stage_in(
    context: &UpdaterContext,
    staging_dir: &std::path::Path,
    target: &VerifiedUpdaterTarget,
    is_downgrade: bool,
    entitlement_token: Option<&str>,
) -> Result<StagedUpdate, UpdaterError> {
    let (entitlement, _broker) = context
        .entitlement(
            target.channel.requires_labs_entitlement(),
            entitlement_token,
        )
        .await?;
    download_and_stage_update_with_keyring(
        staging_dir,
        target,
        &compiled_updater_keyring()?,
        &context.policy,
        &entitlement,
        is_downgrade,
    )
    .await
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
    set_channel_in(
        &UpdaterContext::load()?,
        parsed,
        entitlement_token.as_deref(),
    )
    .await
    .map_err(|e| IpcError::from(e.to_string()))?;
    off_thread(|| channel_status().map_err(|e| CommandError::from(e.to_string()))).await
}

#[tauri::command(async)]
pub async fn cmd_updater_check(
    channel: Option<String>,
    manual: Option<bool>,
    confirm_labs_to_oss_downgrade: Option<bool>,
    entitlement_token: Option<String>,
) -> Result<UpdateCheck, IpcError> {
    let requested = channel
        .map(|raw| ReleaseChannel::parse(&raw).map_err(|e| IpcError::from(e.to_string())))
        .transpose()?;
    Ok(check_in(
        &UpdaterContext::load()?,
        requested,
        manual.unwrap_or(true),
        confirm_labs_to_oss_downgrade.unwrap_or(false),
        entitlement_token.as_deref(),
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
    download_and_stage_in(
        &UpdaterContext::load()?,
        &staging_dir,
        &target,
        is_downgrade.unwrap_or(false),
        entitlement_token.as_deref(),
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

#[cfg(test)]
#[path = "updater_tests.rs"]
mod tests;
