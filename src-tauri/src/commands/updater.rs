//! Tauri IPC commands for the custom Rust updater engine.

use super::*;
use crate::desktop::labs_entitlement::resolve_oss_labs_entitlement as resolve_stored_oss_labs_entitlement;
use crate::desktop::updater::{
    apply_staged_update_with_health_check, channel_status,
    check_channel_manifest_under_policy_with_target_async, compiled_updater_keyring,
    configured_broker_config, default_channel_path, default_staging_dir, detect_install_method,
    download_and_stage_update_with_keyring, evaluate_update_readiness, load_channel,
    load_channel_with_policy, load_staged_update, query_broker_entitlement,
    resolve_oss_labs_entitlement, rollback_last_swap, set_channel_with_policy_and_entitlement,
    updates_disabled_by_policy, ApplySwapOutcome, BusyWorkloadSnapshot, DowngradePolicy,
    DowngradeReason, InstallKind, LabsEntitlementState, ReleaseChannel, RollbackOutcome,
    StagedUpdate, UpdateCheck, UpdateReadiness, UpdaterBrokerConfig, UpdaterChannelStatus,
    UpdaterError, UpdaterSessionPhase, UpdaterSessionState, UpdaterStatusEvent, ValidatedUpdate,
    VerifiedUpdaterTarget, UPDATER_STATUS_EVENT,
};
use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use std::path::PathBuf;
use std::sync::OnceLock;
use tauri::Emitter;

static UPDATER_SESSION: OnceLock<UpdaterSessionState> = OnceLock::new();

/// Process-wide Rust updater session state machine owning the last verified
/// [`VerifiedUpdaterTarget`] so frontend IPC callers cannot inject download
/// URLs, digests, or signatures.
pub fn updater_session() -> &'static UpdaterSessionState {
    UPDATER_SESSION.get_or_init(UpdaterSessionState::new)
}

fn emit_updater_status(app: &tauri::AppHandle, event: &UpdaterStatusEvent) {
    let _ = app.emit(UPDATER_STATUS_EVENT, event);
}

/// Refuses an install that is not updated in place, before a command changes the
/// session or a file. Only the headless Linux suite is.
fn require_in_place_updates(install_kind: InstallKind) -> Result<(), IpcError> {
    install_kind
        .require_self_swap()
        .map_err(|e| IpcError::from(e.to_string()))
}

fn current_install_kind() -> InstallKind {
    InstallKind::from_install_method(detect_install_method())
}

/// Computes the live [`BusyWorkloadSnapshot`] inside Rust from active build
/// leases, agent runs, in-process Git mutation guards, and `waylode-ptyd`
/// sessions instead of trusting frontend IPC arguments.
pub(crate) fn collect_busy_workload_snapshot(
    terminal_sessions: Option<&crate::terminal::TerminalSessions>,
) -> BusyWorkloadSnapshot {
    let config_dir = crate::path_layout::config_dir();

    #[cfg(unix)]
    let active_build_leases = config_dir.as_deref().map_or(0, |dir| {
        crate::sysload::lease::Dir::open(&crate::sysload::lease::lease_dir(dir)).map_or(
            0,
            |lease_dir| {
                lease_dir
                    .board(&crate::sysload::lease::Own::default())
                    .occupied()
            },
        )
    });
    #[cfg(not(unix))]
    let active_build_leases = 0;

    let active_agent_runs = config_dir.as_deref().map_or(0, |dir| {
        usize::from(crate::sysload::sampler::active_agent_work_present(dir))
    });

    let active_git_mutations = crate::engine::git_writer::active_git_mutation_count();

    let ptyd_preserved_terminals = terminal_sessions
        .and_then(|sessions| crate::terminal::list_sessions(sessions).ok())
        .map_or(0, |list| list.len());

    BusyWorkloadSnapshot {
        active_build_leases,
        active_agent_runs,
        active_git_mutations,
        ptyd_preserved_terminals,
    }
}

fn resolve_cached_staging_target(
    session: &UpdaterSessionState,
) -> Result<(VerifiedUpdaterTarget, bool), IpcError> {
    session.cached_verified_target().ok_or_else(|| {
        IpcError::from(
            "no verified update target cached; run cmd_updater_check before staging".to_string(),
        )
    })
}

fn evaluate_session_readiness(
    session: &UpdaterSessionState,
    staging_dir: &std::path::Path,
    workload: &BusyWorkloadSnapshot,
) -> Result<UpdateReadiness, CommandError> {
    let validated = if let Some(staged) =
        load_staged_update(staging_dir).map_err(|e| CommandError::from(e.to_string()))?
    {
        ValidatedUpdate {
            version: staged.version,
            channel: staged.channel,
            sha256: staged.sha256,
            url: String::new(),
            signature_verified: true,
        }
    } else if let Some((target, _)) = session.cached_verified_target() {
        ValidatedUpdate {
            version: target.version,
            channel: target.channel,
            sha256: target.sha256,
            url: target.url,
            signature_verified: true,
        }
    } else {
        let channel = load_channel().unwrap_or(ReleaseChannel::OssStable);
        return Ok(UpdateReadiness {
            version: String::new(),
            channel,
            ready_to_restart: false,
            status: "no_update_staged".to_string(),
            defer_reasons: vec!["no staged or verified update available".to_string()],
            terminals_preserved_by_ptyd: true,
            ptyd_note: "waylode-ptyd preserves terminal sessions across restart.".to_string(),
        });
    };

    Ok(evaluate_update_readiness(&validated, workload))
}

/// How an update check request was made: `(manual, downgrade_confirmed)`.
/// Only an explicit `manual: true` is a manual check, and only a manual check
/// can carry the person's confirmation of a Labs-to-OSS downgrade. A missing
/// flag is a background check, which may only notify.
pub fn updater_check_intent(
    manual: Option<bool>,
    confirm_labs_to_oss_downgrade: Option<bool>,
) -> (bool, bool) {
    let manual = manual == Some(true);
    (
        manual,
        manual && confirm_labs_to_oss_downgrade == Some(true),
    )
}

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

/// One update check, recorded in `session`. Every check, background or manual,
/// goes through the policy gate here before anything is sent.
async fn check_in(
    context: &UpdaterContext,
    session: &UpdaterSessionState,
    emit: impl Fn(&UpdaterStatusEvent),
    channel: Option<ReleaseChannel>,
    manual: bool,
    downgrade_confirmed: bool,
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
        Err(err) => {
            let check = UpdateCheck::failed_on(requested, err.to_string());
            emit(&session.record_check_result(requested, &check, None, false, false));
            return check;
        }
    };
    let revoked = matches!(entitlement, LabsEntitlementState::Revoked { .. });
    let downgrade_policy = if downgrade_confirmed {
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
    emit(&session.transition(
        UpdaterSessionPhase::Checking,
        effective_requested,
        None,
        None,
        Vec::new(),
        None,
    ));
    let (check, verified_target, is_downgrade) =
        check_channel_manifest_under_policy_with_target_async(
            &context.policy,
            current_channel,
            effective_requested,
            manual,
            &entitlement,
            downgrade_policy,
            broker,
        )
        .await;
    let result_channel = ReleaseChannel::parse(&check.channel).unwrap_or(effective_requested);
    emit(&session.record_check_result(
        result_channel,
        &check,
        verified_target,
        is_downgrade,
        downgrade_confirmed,
    ));
    check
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
    app: tauri::AppHandle,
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
    let status =
        off_thread(|| channel_status().map_err(|e| CommandError::from(e.to_string()))).await?;
    let event = updater_session().clear_for_channel_change(status.channel);
    emit_updater_status(&app, &event);
    Ok(status)
}

#[tauri::command(async)]
pub async fn cmd_updater_check(
    app: tauri::AppHandle,
    channel: Option<String>,
    manual: Option<bool>,
    confirm_labs_to_oss_downgrade: Option<bool>,
    entitlement_token: Option<String>,
) -> Result<UpdateCheck, IpcError> {
    let requested = channel
        .map(|raw| ReleaseChannel::parse(&raw).map_err(|e| IpcError::from(e.to_string())))
        .transpose()?;
    let (manual, downgrade_confirmed) = updater_check_intent(manual, confirm_labs_to_oss_downgrade);
    Ok(check_in(
        &UpdaterContext::load()?,
        updater_session(),
        |event| emit_updater_status(&app, event),
        requested,
        manual,
        downgrade_confirmed,
        entitlement_token.as_deref(),
    )
    .await)
}

/// Downloads, cryptographically verifies, and privately stages the last
/// Rust-verified update target cached by [`cmd_updater_check`]. Accepts zero
/// target URLs, digests, or signatures from frontend IPC callers.
#[tauri::command(async)]
pub async fn cmd_updater_download_and_stage(
    app: tauri::AppHandle,
) -> Result<StagedUpdate, IpcError> {
    require_in_place_updates(current_install_kind())?;
    let (target, is_downgrade) = resolve_cached_staging_target(updater_session())?;
    let channel = target.channel;
    let staging_dir = default_staging_dir().map_err(|e| IpcError::from(e.to_string()))?;
    let context = UpdaterContext::load()?;
    let staging_event = updater_session().transition(
        UpdaterSessionPhase::Staging,
        channel,
        None,
        None,
        Vec::new(),
        Some(format!("Staging Waylode {}", target.version)),
    );
    emit_updater_status(&app, &staging_event);

    // No entitlement token crosses IPC here: the gate falls back to the stored one.
    match download_and_stage_in(&context, &staging_dir, &target, is_downgrade, None).await {
        Ok(staged) => {
            let staged_event = updater_session().transition(
                UpdaterSessionPhase::Staged,
                staged.channel,
                Some(staged.version.clone()),
                None,
                Vec::new(),
                Some(format!("Staged Waylode {}", staged.version)),
            );
            emit_updater_status(&app, &staged_event);
            Ok(staged)
        }
        Err(err) => {
            let msg = err.to_string();
            let err_event = updater_session().transition(
                UpdaterSessionPhase::Error,
                channel,
                None,
                Some(false),
                Vec::new(),
                Some(msg.clone()),
            );
            emit_updater_status(&app, &err_event);
            Err(IpcError::from(msg))
        }
    }
}

/// Evaluates restart readiness for the staged (or cached verified) update
/// using a [`BusyWorkloadSnapshot`] computed directly inside Rust from live
/// build leases, agent runs, Git mutation guards, and `waylode-ptyd` sessions.
#[tauri::command(async)]
pub async fn cmd_updater_readiness(
    app: tauri::AppHandle,
    terminals: tauri::State<'_, crate::terminal::TerminalSessions>,
) -> Result<UpdateReadiness, IpcError> {
    let workload = collect_busy_workload_snapshot(Some(&terminals));
    let readiness = off_thread(move || {
        let staging_dir = default_staging_dir().map_err(|e| CommandError::from(e.to_string()))?;
        evaluate_session_readiness(updater_session(), &staging_dir, &workload)
    })
    .await?;

    let phase = if readiness.version.is_empty() {
        UpdaterSessionPhase::Idle
    } else {
        UpdaterSessionPhase::Staged
    };
    let event = updater_session().transition(
        phase,
        readiness.channel,
        (!readiness.version.is_empty()).then(|| readiness.version.clone()),
        Some(readiness.ready_to_restart),
        readiness.defer_reasons.clone(),
        Some(readiness.status.clone()),
    );
    emit_updater_status(&app, &event);
    Ok(readiness)
}

/// Applies the privately staged update to the headless Linux suite this program
/// runs from, using a Rust-computed [`BusyWorkloadSnapshot`]. Every other
/// install is refused first. Accepts zero target paths or workload overrides
/// from frontend IPC callers.
#[tauri::command(async)]
pub async fn cmd_updater_apply(
    app: tauri::AppHandle,
    terminals: tauri::State<'_, crate::terminal::TerminalSessions>,
) -> Result<ApplySwapOutcome, IpcError> {
    let install_kind = current_install_kind();
    require_in_place_updates(install_kind)?;
    let current_channel = load_channel().unwrap_or(ReleaseChannel::OssStable);
    let applying_event = updater_session().transition(
        UpdaterSessionPhase::Applying,
        current_channel,
        None,
        None,
        Vec::new(),
        Some("Applying staged update".to_string()),
    );
    emit_updater_status(&app, &applying_event);

    let workload = collect_busy_workload_snapshot(Some(&terminals));
    let result = off_thread(move || {
        let staging_dir = default_staging_dir().map_err(|e| CommandError::from(e.to_string()))?;
        let staged = load_staged_update(&staging_dir)
            .map_err(|e| CommandError::from(e.to_string()))?
            .ok_or_else(|| CommandError::from("no staged update found".to_string()))?;
        let keyring = compiled_updater_keyring().map_err(|e| CommandError::from(e.to_string()))?;
        // The suite is the folder its programs are in.
        let bin_dir = std::env::current_exe()
            .map_err(|e| CommandError::from(format!("cannot resolve current_exe: {e}")))?
            .parent()
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| CommandError::from("the running program has no folder".to_string()))?;
        let policy = load_enterprise_policy();
        apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            install_kind,
            &bin_dir,
            crate::desktop::updater::CURRENT_VERSION,
            &keyring,
            &workload,
            &policy,
            crate::cli::update::verify_swapped_suite_health,
        )
        .map_err(|e| CommandError::from(e.to_string()))
    })
    .await;

    match result {
        Ok(outcome) => {
            let applied_event = updater_session().transition(
                UpdaterSessionPhase::Applied,
                outcome.channel,
                None,
                Some(true),
                Vec::new(),
                Some(format!("Applied Waylode {}", outcome.version)),
            );
            emit_updater_status(&app, &applied_event);
            Ok(outcome)
        }
        Err(err) => {
            let msg = err.to_string();
            let err_event = updater_session().transition(
                UpdaterSessionPhase::Error,
                current_channel,
                None,
                Some(false),
                Vec::new(),
                Some(msg),
            );
            emit_updater_status(&app, &err_event);
            Err(err)
        }
    }
}

#[tauri::command(async)]
pub async fn cmd_updater_rollback(app: tauri::AppHandle) -> Result<RollbackOutcome, IpcError> {
    require_in_place_updates(current_install_kind())?;
    let current_channel = load_channel().unwrap_or(ReleaseChannel::OssStable);
    let rolling_event = updater_session().transition(
        UpdaterSessionPhase::RollingBack,
        current_channel,
        None,
        None,
        Vec::new(),
        Some("Rolling back last update swap".to_string()),
    );
    emit_updater_status(&app, &rolling_event);

    let result = off_thread(|| {
        let staging_dir = default_staging_dir().map_err(|e| CommandError::from(e.to_string()))?;
        rollback_last_swap(&staging_dir).map_err(|e| CommandError::from(e.to_string()))
    })
    .await;

    match result {
        Ok(outcome) => {
            let done_event = updater_session().transition(
                UpdaterSessionPhase::RolledBack,
                current_channel,
                None,
                None,
                Vec::new(),
                Some(format!("Restored Waylode {}", outcome.restored_version)),
            );
            emit_updater_status(&app, &done_event);
            Ok(outcome)
        }
        Err(err) => {
            let msg = err.to_string();
            let err_event = updater_session().transition(
                UpdaterSessionPhase::Error,
                current_channel,
                None,
                None,
                Vec::new(),
                Some(msg),
            );
            emit_updater_status(&app, &err_event);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_verified_target(channel: ReleaseChannel) -> VerifiedUpdaterTarget {
        VerifiedUpdaterTarget {
            version: "0.9.0".to_string(),
            channel,
            platform: "linux-x86_64-appimage".to_string(),
            url: "https://github.com/bharathvbcr/GitPulse/releases/download/v0.9.0/Waylode_0.9.0_amd64.AppImage".to_string(),
            signature: "dW50cnVzdGVkIGNvbW1lbnQ6IGZha2UK".to_string(),
            sha256: "a".repeat(64),
            file_name: "Waylode_0.9.0_amd64.AppImage".to_string(),
            notes_url: "https://github.com/bharathvbcr/GitPulse/releases/tag/v0.9.0".to_string(),
            critical: false,
        }
    }

    #[test]
    fn updater_session_caches_verified_target_and_refuses_uncached_staging() {
        let session = UpdaterSessionState::new();
        assert!(resolve_cached_staging_target(&session).is_err());

        let target = sample_verified_target(ReleaseChannel::OssStable);
        let check = UpdateCheck {
            current_version: "0.8.0".to_string(),
            latest_version: target.version.clone(),
            update_available: true,
            release_url: target.notes_url.clone(),
            checked: true,
            error: None,
            channel: ReleaseChannel::OssStable.as_str().to_string(),
            arch: "x86_64".to_string(),
            install_method: "linux_appimage".to_string(),
            recommended_asset: Some(target.file_name.clone()),
            checksums_url: None,
        };
        let event = session.record_check_result(
            ReleaseChannel::OssStable,
            &check,
            Some(target.clone()),
            false,
            false,
        );
        assert_eq!(event.phase, UpdaterSessionPhase::UpdateAvailable);
        assert_eq!(event.latest_version.as_deref(), Some("0.9.0"));

        let (cached, is_downgrade) =
            resolve_cached_staging_target(&session).expect("verified target must be cached");
        assert_eq!(cached, target);
        assert!(!is_downgrade);

        let cleared = session.clear_for_channel_change(ReleaseChannel::OssBeta);
        assert_eq!(cleared.phase, UpdaterSessionPhase::Idle);
        assert!(resolve_cached_staging_target(&session).is_err());
    }

    /// Re-runs itself in a process of its own: the mutation count is
    /// process-wide, as the updater needs it, so other tests' guards move it.
    /// Alone, the real counter must read exactly one, then zero.
    #[test]
    fn busy_backend_git_mutation_blocks_updater_readiness_until_released() {
        const CHILD: &str = "GITPULSE_UPDATER_GIT_MUTATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            use crate::procguard::LockedSpawn;
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "commands::updater::tests::busy_backend_git_mutation_blocks_updater_readiness_until_released",
            );
            let run = command.env(CHILD, "1").output_locked().expect("run child");
            let stdout = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.status.success(),
                "{stdout}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            assert!(
                stdout.contains("1 passed"),
                "the child ran no test: {stdout}"
            );
            return;
        }

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let session = UpdaterSessionState::new();
        let target = sample_verified_target(ReleaseChannel::OssBeta);
        let check = UpdateCheck {
            current_version: "0.8.0".to_string(),
            latest_version: target.version.clone(),
            update_available: true,
            release_url: target.notes_url.clone(),
            checked: true,
            error: None,
            channel: ReleaseChannel::OssBeta.as_str().to_string(),
            arch: "x86_64".to_string(),
            install_method: "linux_appimage".to_string(),
            recommended_asset: Some(target.file_name.clone()),
            checksums_url: None,
        };
        session.record_check_result(ReleaseChannel::OssBeta, &check, Some(target), false, false);

        let lock = crate::engine::git_writer::repo_mutation_lock(tmp.path());
        let guard = lock.lock().expect("acquire git mutation lock");
        let busy_snapshot = BusyWorkloadSnapshot {
            active_build_leases: 0,
            active_agent_runs: 0,
            active_git_mutations: crate::engine::git_writer::active_git_mutation_count(),
            ptyd_preserved_terminals: 2,
        };
        assert_eq!(busy_snapshot.active_git_mutations, 1);
        let busy_readiness =
            evaluate_session_readiness(&session, tmp.path(), &busy_snapshot).expect("readiness");
        assert!(!busy_readiness.ready_to_restart);
        assert!(busy_readiness
            .defer_reasons
            .iter()
            .any(|r| r.contains("git mutation")));
        assert!(busy_readiness.terminals_preserved_by_ptyd);

        drop(guard);
        let idle_snapshot = BusyWorkloadSnapshot {
            active_build_leases: 0,
            active_agent_runs: 0,
            active_git_mutations: crate::engine::git_writer::active_git_mutation_count(),
            ptyd_preserved_terminals: 2,
        };
        assert_eq!(idle_snapshot.active_git_mutations, 0);
        let ready =
            evaluate_session_readiness(&session, tmp.path(), &idle_snapshot).expect("readiness");
        assert!(ready.ready_to_restart);
        assert!(ready.defer_reasons.is_empty());
    }

    #[test]
    fn staging_and_applying_are_refused_for_every_install_but_the_headless_suite() {
        for method in [
            "macos_app",
            "macos_translocated",
            "windows_installer",
            "windows_msi",
            "linux_appimage",
            "linux_deb",
            "linux_rpm",
            "unknown",
        ] {
            let kind = InstallKind::from_install_method(method);
            assert!(require_in_place_updates(kind).is_err(), "{method}");
        }
        assert!(require_in_place_updates(InstallKind::LinuxHeadlessSuite).is_ok());
    }

    /// The kinds are above; this is that each command which changes installed
    /// files asks, before it reports a phase or reads the staging folder.
    #[test]
    fn staging_applying_and_rolling_back_ask_for_the_install_kind_first() {
        let source = include_str!("updater.rs");
        for command in [
            "cmd_updater_download_and_stage",
            "cmd_updater_apply",
            "cmd_updater_rollback",
        ] {
            let (_, body) = source
                .split_once(&format!("pub async fn {command}("))
                .expect(command);
            let body = body.split("\n}\n").next().unwrap();
            let asked = body.find("require_in_place_updates(").expect(command);
            for later in ["transition(", "default_staging_dir(", "off_thread("] {
                let at = body.find(later).unwrap_or(body.len());
                assert!(asked < at, "{command}: {later} comes first");
            }
        }
    }

    #[test]
    fn updater_check_intent_requires_explicit_manual_for_downgrade_confirmation() {
        assert_eq!(updater_check_intent(None, Some(true)), (false, false));
        assert_eq!(
            updater_check_intent(Some(false), Some(true)),
            (false, false)
        );
        assert_eq!(updater_check_intent(Some(true), None), (true, false));
        assert_eq!(updater_check_intent(Some(true), Some(true)), (true, true));
    }
}

#[cfg(test)]
#[path = "updater_tests.rs"]
mod broker_tests;
