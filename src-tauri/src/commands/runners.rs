//! Remote runner & Cloud VM commands (100% Primary, zero sign-in/paywall).

use super::*;
use crate::runner::bundle::{
    RunnerQuarantineAcceptOutcome, RunnerQuarantineEntry, SnapshotFilePage, SnapshotReview,
};
use crate::runner::provision::ProvisionRequest;
use crate::runner::service::{BootstrapRequest, RunnerService};
use crate::runner::transport::remote_ops::{BootstrapTool, BootstrapTrigger};
use crate::runner::types::{
    ApprovalList, ApprovalView, BootstrapOutcome, DiscoveredHosts, IncrementalSyncResult,
    ProvisionBudgetView, RunnerAliasPreflight, RunnerProbe, RunnerSession, RunnerStarted,
    RunnerStatus, RunnerView, StopOutcome, TeardownOutcome,
};
use crate::terminal::{OutputChannel, TerminalSessions, TerminalSpawned};

struct TauriSpawner<R: tauri::Runtime> {
    app: AppHandle<R>,
    state: TerminalSessions,
    rows: u16,
    cols: u16,
    output: std::sync::Mutex<Option<crate::terminal::OutputSink>>,
}

impl<R: tauri::Runtime> crate::runner::service::TabSpawner for TauriSpawner<R> {
    fn spawn(
        &self,
        tab: &crate::runner::service::TabSpec,
    ) -> Result<TerminalSpawned, CommandError> {
        let output = self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or_else(|| CommandError::plain("A runner tab opens once per call."))?;
        let spawned = crate::terminal::spawn_session_recorded(
            &self.app,
            &self.state,
            &tab.repo_path,
            None,
            self.rows,
            self.cols,
            Some(tab.program.clone()),
            Some(tab.args.clone()),
            None,
            output,
            crate::terminal::session_ledger::SpawnHints {
                mode: tab.mode.clone(),
                // The tab's program is `env … ssh …`; the session is the agent
                // the runner runs, and it runs on the host the tab names.
                launcher: crate::terminal::session_identity::Launcher::from_name(&tab.launcher),
                placement: Some(tab.placement.clone()),
                ..Default::default()
            },
        )?;
        // Hand the session off detached so the terminal dock tab can take it
        // over via `cmd_terminal_attach`, replay buffered output, and resize
        // the PTY to the real tab dimensions without hitting "already shown".
        let _ = crate::terminal::detach_session(&self.state, &spawned.id);
        Ok(spawned)
    }
}

/// Where remote runners stand on this machine; local state only, never an error.
#[tauri::command(async)]
pub async fn cmd_runner_status() -> Result<RunnerStatus, IpcError> {
    off_thread(|| Ok(RunnerService::global().status())).await
}

/// The registered runners.
#[tauri::command(async)]
pub async fn cmd_runner_list() -> Result<Vec<RunnerView>, IpcError> {
    off_thread(|| RunnerService::global().list().map_err(CommandError::from)).await
}

/// Discovers Include-aware `~/.ssh/config` hosts and read-only Tailscale peers.
#[tauri::command(async)]
pub async fn cmd_runner_discover_hosts() -> Result<DiscoveredHosts, IpcError> {
    off_thread(|| {
        RunnerService::global()
            .discover_hosts()
            .map_err(CommandError::from)
    })
    .await
}

/// Local, read-only preflight of an `~/.ssh/config` host alias before adding a runner.
#[tauri::command(async)]
pub async fn cmd_runner_preflight_alias(alias: String) -> Result<RunnerAliasPreflight, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .preflight_alias(&alias)
            .map_err(CommandError::from)
    })
    .await
}

/// Registers an `~/.ssh/config` host alias as a runner with strict known_hosts pinning (no TOFU).
#[tauri::command(async)]
pub async fn cmd_runner_add(
    alias: String,
    label: Option<String>,
    host_public_key: Option<String>,
    host_ca_line: Option<String>,
) -> Result<RunnerView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .add_with_pins(
                &alias,
                label.as_deref(),
                crate::runner::AddPins {
                    host_public_key: host_public_key.as_deref(),
                    host_ca_line: host_ca_line.as_deref(),
                },
            )
            .map_err(CommandError::from)
    })
    .await
}

/// Probes a runner again and stores what it found.
#[tauri::command(async)]
pub async fn cmd_runner_probe(runner_id: String) -> Result<RunnerProbe, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .probe(&runner_id)
            .map_err(CommandError::from)
    })
    .await
}

/// The approvals of one runner, or of all of them, after ending those whose host
/// is no longer the approved one. Needs no confirmation: it only reads.
#[tauri::command(async)]
pub async fn cmd_runner_approval_list(runner_id: Option<String>) -> Result<ApprovalList, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .approval_list(runner_id.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

/// Approves a host (`host`) or a folder on it (`folder`) after the person
/// confirms it in a native dialog the page cannot answer. Only this command
/// grants an approval: the MCP server, an agent, a repository file and the
/// environment have no way to.
#[tauri::command(async)]
pub async fn cmd_runner_approval_grant(
    runner_id: String,
    tier: crate::runner::approval::Tier,
    remote_path: Option<String>,
) -> Result<ApprovalView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .approval_grant(&runner_id, tier, remote_path.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

/// Takes an approval back, and the Mac sign-in with it.
#[tauri::command(async)]
pub async fn cmd_runner_approval_revoke(approval_id: String) -> Result<(), IpcError> {
    off_thread(move || {
        RunnerService::global()
            .approval_revoke(&approval_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Turns "use my Mac's Claude sign-in" on or off for an approved host, with the
/// named sign-in account it hands over (`None`: the unnamed token). Turning it
/// on, or moving it to another account, needs a native confirmation and that
/// account's saved token.
#[tauri::command(async)]
pub async fn cmd_runner_approval_set_mac_signin(
    approval_id: String,
    enabled: bool,
    account: Option<String>,
) -> Result<ApprovalView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .approval_set_mac_signin(&approval_id, enabled, account.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

/// Saves the `claude setup-token` token the person typed in the macOS Keychain,
/// under a named sign-in account or (`None`) as the unnamed token. The page
/// can save it and remove it, and never read it back.
#[tauri::command(async)]
pub async fn cmd_runner_mac_signin_token_save(
    token: String,
    account: Option<String>,
) -> Result<(), IpcError> {
    off_thread(move || crate::runner::mac_signin::save(account.as_deref(), &token)).await
}

/// Removes a sign-in account's token from the Keychain (`None`: the unnamed one).
#[tauri::command(async)]
pub async fn cmd_runner_mac_signin_token_remove(account: Option<String>) -> Result<(), IpcError> {
    off_thread(move || crate::runner::mac_signin::remove(account.as_deref())).await
}

/// Forgets a runner after a native confirmation. Refused while a session is running.
#[tauri::command(async)]
pub async fn cmd_runner_remove(runner_id: String) -> Result<(), IpcError> {
    off_thread(move || {
        RunnerService::global()
            .remove(&runner_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Checks whether a task attempt may be prepared to run on `runner_id` and
/// returns the runner's label if ready.
#[tauri::command(async)]
pub async fn cmd_runner_check_target(
    runner_id: String,
    launcher: String,
    permission_mode: String,
) -> Result<String, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .check_target(&runner_id, &launcher, &permission_mode)
            .map_err(CommandError::from)
    })
    .await
}

/// Moves the repository's work to the runner and starts `launcher` in a terminal tab.
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub async fn cmd_runner_start<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, TerminalSessions>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
    repo_path: String,
    runner_id: String,
    launcher: String,
    permission_mode: Option<String>,
    acknowledged: Option<bool>,
    prompt: Option<String>,
    signin_account: Option<String>,
    attempt_id: Option<String>,
    rows: u16,
    cols: u16,
    on_output: OutputChannel,
) -> Result<RunnerStarted, IpcError> {
    let attempt_link = attempt_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| {
            crate::workbench::runner_attempt::WorkbenchAttemptLink::new_with_app(
                &app,
                workbench.inner().clone(),
                id,
            )
        });
    let spawner = TauriSpawner {
        app,
        state: state.inner().clone(),
        rows,
        cols,
        output: std::sync::Mutex::new(Some(crate::terminal::OutputSink::channel(on_output))),
    };
    off_thread(move || {
        let attempt = attempt_link
            .as_ref()
            .map(|link| link as &dyn crate::runner::service::AttemptLink);
        RunnerService::global()
            .start(
                crate::runner::service::StartRequest {
                    repo_path: &repo_path,
                    runner_id: &runner_id,
                    launcher: &launcher,
                    permission_mode: permission_mode.as_deref(),
                    acknowledged: acknowledged.unwrap_or(false),
                    prompt: prompt.as_deref(),
                    attempt,
                    signin_account: signin_account.as_deref(),
                },
                &spawner,
            )
            .map_err(CommandError::from)
    })
    .await
}

/// Attaches a new terminal tab to a session that is still running on its runner.
#[tauri::command(async)]
pub async fn cmd_runner_reconnect<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, TerminalSessions>,
    session_id: String,
    rows: u16,
    cols: u16,
    on_output: OutputChannel,
) -> Result<TerminalSpawned, IpcError> {
    let spawner = TauriSpawner {
        app,
        state: state.inner().clone(),
        rows,
        cols,
        output: std::sync::Mutex::new(Some(crate::terminal::OutputSink::channel(on_output))),
    };
    off_thread(move || {
        RunnerService::global()
            .reconnect(&session_id, &spawner)
            .map_err(CommandError::from)
    })
    .await
}

/// The tracked sessions, filtered to `repo_path` when given.
#[tauri::command(async)]
pub async fn cmd_runner_sessions(
    repo_path: Option<String>,
) -> Result<Vec<RunnerSession>, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .sessions(repo_path.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

/// Connection supervisor snapshots and remote posture badges for tracked runners.
#[tauri::command(async)]
pub async fn cmd_runner_machine_statuses(
) -> Result<Vec<crate::runner::transport::supervisor::MachineStatusSnapshot>, IpcError> {
    off_thread(|| Ok(RunnerService::global().machine_snapshots())).await
}

/// Stops a session on its runner.
#[tauri::command(async)]
pub async fn cmd_runner_stop(session_id: String) -> Result<StopOutcome, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .stop(&session_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Brings a session's work back into local quarantine for review.
#[tauri::command(async)]
pub async fn cmd_runner_bring_back(session_id: String) -> Result<SnapshotReview, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .bring_back(&session_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Peeks at live remote changes mid-session and optionally fetches an incremental
/// checkpoint into local quarantine without stopping or mutating the remote session.
#[tauri::command(async)]
pub async fn cmd_runner_sync_incremental(
    session_id: String,
    pull_checkpoint: Option<bool>,
) -> Result<IncrementalSyncResult, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .sync_incremental(&session_id, pull_checkpoint.unwrap_or(false))
            .map_err(CommandError::from)
    })
    .await
}

/// Lists a page of changed files for an imported quarantine ref without truncation.
#[tauri::command(async)]
pub async fn cmd_runner_review_files_page(
    repo_path: String,
    merge_base: String,
    quarantine_ref: String,
    offset: usize,
    limit: usize,
) -> Result<SnapshotFilePage, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .review_files_page(&repo_path, &quarantine_ref, &merge_base, offset, limit)
            .map_err(CommandError::from)
    })
    .await
}

/// Consent-gated installation of a static Linux helper (`waylode-ptyd` or `devmap`)
/// with SHA-256 verification and `tmux` fallback preserved on decline.
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub async fn cmd_runner_bootstrap_helper(
    runner_id: String,
    tool: BootstrapTool,
    version: String,
    expected_sha256: String,
    binary_path: String,
    install_dir: Option<String>,
    trigger: BootstrapTrigger,
) -> Result<BootstrapOutcome, IpcError> {
    off_thread(move || {
        let bin = std::path::PathBuf::from(&binary_path);
        RunnerService::global()
            .bootstrap_helper(BootstrapRequest {
                runner_id: &runner_id,
                tool,
                version: &version,
                expected_sha256: &expected_sha256,
                binary_path: &bin,
                install_dir: install_dir.as_deref(),
                trigger,
            })
            .map_err(CommandError::from)
    })
    .await
}

/// Lists persisted runner quarantine entries for a local repository.
#[tauri::command(async)]
pub async fn cmd_runner_quarantine_list(
    repo_path: String,
) -> Result<Vec<RunnerQuarantineEntry>, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .quarantine_list(&repo_path)
            .map_err(CommandError::from)
    })
    .await
}

/// Loads the diff, secret scan findings, and metadata for a runner quarantine entry.
#[tauri::command(async)]
pub async fn cmd_runner_quarantine_review(
    repo_path: String,
    id: String,
) -> Result<SnapshotReview, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .quarantine_review(&repo_path, &id)
            .map_err(CommandError::from)
    })
    .await
}

/// Accepts a runner quarantine entry onto a local branch after native confirmation.
#[tauri::command(async)]
pub async fn cmd_runner_quarantine_accept(
    repo_path: String,
    id: String,
    branch: String,
) -> Result<RunnerQuarantineAcceptOutcome, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .quarantine_accept(&repo_path, &id, &branch)
            .map_err(CommandError::from)
    })
    .await
}

/// Discards a runner quarantine entry and deletes its quarantine refs.
#[tauri::command(async)]
pub async fn cmd_runner_quarantine_reject(repo_path: String, id: String) -> Result<(), IpcError> {
    off_thread(move || {
        RunnerService::global()
            .quarantine_reject(&repo_path, &id)
            .map_err(CommandError::from)
    })
    .await
}

/// Removes a session's files from its runner.
#[tauri::command(async)]
pub async fn cmd_runner_cleanup(session_id: String) -> Result<(), IpcError> {
    off_thread(move || {
        RunnerService::global()
            .cleanup(&session_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Reads the Cloud VM monthly budget status and provisioned VM list (`cloud_vms`).
#[tauri::command(async)]
pub async fn cmd_provision_status() -> Result<ProvisionBudgetView, IpcError> {
    off_thread(|| {
        RunnerService::global()
            .provision_budget_status()
            .map_err(CommandError::from)
    })
    .await
}

/// Sets the explicit monthly Cloud VM budget cap in cents (`cloud_vms`).
#[tauri::command(async)]
pub async fn cmd_provision_budget_set(
    monthly_cap_cents: u64,
) -> Result<ProvisionBudgetView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .set_provision_budget(monthly_cap_cents)
            .map_err(CommandError::from)
    })
    .await
}

/// Provisions a new Cloud VM after checking budget cap and out-of-band pinned host key.
#[tauri::command(async)]
pub async fn cmd_provision_create(req: ProvisionRequest) -> Result<RunnerView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .provision_vm(req)
            .map_err(CommandError::from)
    })
    .await
}

/// Tears down a provisioned Cloud VM.
#[tauri::command(async)]
pub async fn cmd_provision_teardown(
    runner_id: String,
    confirmed: Option<bool>,
) -> Result<TeardownOutcome, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .teardown_vm(&runner_id, confirmed.unwrap_or(false))
            .map_err(CommandError::from)
    })
    .await
}

/// Reads the BYOK AWS `cloud-vms.json` configuration (`cloud_vms`).
#[tauri::command(async)]
pub async fn cmd_get_cloud_vms_config(
) -> Result<crate::runner::provision::CloudVmsConfigView, IpcError> {
    off_thread(|| {
        RunnerService::global()
            .get_cloud_vms_config()
            .map_err(CommandError::from)
    })
    .await
}

/// Validates and saves the BYOK AWS `cloud-vms.json` configuration (`cloud_vms`).
#[tauri::command(async)]
pub async fn cmd_save_cloud_vms_config(
    config: crate::runner::provision::CloudVmsConfigInput,
) -> Result<crate::runner::provision::CloudVmsConfigView, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .save_cloud_vms_config(config)
            .map_err(CommandError::from)
    })
    .await
}

#[cfg(test)]
mod runner_command_tests {
    use super::*;
    use crate::runner::service::{Deps, RunnerService};
    use crate::runner::ssh::SshEnv;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn stub_service(dir: &std::path::Path) -> RunnerService {
        RunnerService::new(Deps {
            state_path: Some(dir.join("runners.json")),
            ssh: SshEnv {
                ssh: PathBuf::from("/usr/bin/false"),
                config_file: Some(dir.join("ssh_config")),
                known_hosts_file: None,
                control_dir: None,
            },
            multiplexing_note: None,
            confirm: Arc::new(|_, _| false),
            clock: Arc::new(|| 1_700_000_000_000),
            max_bundle_bytes: 1024 * 1024,
            provisioner: None,
            tokens: Arc::new(crate::runner::mac_signin::NoTokens),
        })
    }

    #[test]
    fn primary_runner_and_cloud_vm_commands_work_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let svc = stub_service(dir.path());
        let _guard = RunnerService::override_global(&svc);

        let status = run(cmd_runner_status()).unwrap();
        assert_eq!(status.build, "present");
        assert!(status.primary);
        assert!(status.problem.is_none());

        assert!(run(cmd_runner_list()).unwrap().is_empty());
        assert!(run(cmd_runner_discover_hosts())
            .unwrap()
            .ssh_hosts
            .is_empty());
        assert!(run(cmd_runner_sessions(None)).unwrap().is_empty());
        assert!(run(cmd_runner_machine_statuses()).unwrap().is_empty());

        let budget = run(cmd_provision_budget_set(2500)).unwrap();
        assert!(budget.cap_set);
        assert_eq!(budget.monthly_cap_cents, 2500);

        let cfg = run(cmd_save_cloud_vms_config(
            crate::runner::provision::CloudVmsConfigInput {
                provider: "aws".into(),
                region: "us-east-1".into(),
                profile: "byok".into(),
                owner_tag: "solo".into(),
                monthly_budget_cap_cents: 5000,
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(cfg.configured);
        assert_eq!(cfg.monthly_budget_cap_cents, 5000);
        assert!(run(cmd_get_cloud_vms_config()).unwrap().configured);
    }

    /// `platform_supported` as the Runners panel reads it: through
    /// `cmd_runner_status` and the JSON key the webview gets, not the constant.
    fn status_wire_platform_supported() -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let svc = stub_service(dir.path());
        let _guard = RunnerService::override_global(&svc);
        let status = run(cmd_runner_status()).unwrap();
        serde_json::to_value(&status).unwrap()["platform_supported"].clone()
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_the_runner_status_command_reports_the_platform_supported() {
        assert_eq!(status_wire_platform_supported(), serde_json::json!(true));
    }

    // What the panel's "SSH transport unsupported on this OS" chip reads on a
    // Windows CI run, where the 110 `#[cfg(unix)]` runner tests do not run.
    #[cfg(not(unix))]
    #[test]
    fn off_unix_the_runner_status_command_reports_the_platform_unsupported() {
        assert_eq!(status_wire_platform_supported(), serde_json::json!(false));
    }

    /// The status the command answers and the refusal of the entry points have
    /// one owner: forcing the platform off flips both, across `off_thread`.
    #[test]
    fn the_runner_status_command_and_the_entry_points_share_the_platform_answer() {
        let dir = tempfile::tempdir().unwrap();
        let svc = stub_service(dir.path());
        svc.force_platform_unsupported();
        let _guard = RunnerService::override_global(&svc);
        let status = run(cmd_runner_status()).unwrap();
        assert_eq!(
            serde_json::to_value(&status).unwrap()["platform_supported"],
            serde_json::json!(false)
        );
        let refused = run(cmd_runner_probe("r-000000000000".into()))
            .expect_err("a probe off platform is refused");
        assert!(
            refused.message.contains("[platform_unsupported]"),
            "{}",
            refused.message
        );
        let preflight_refused = run(cmd_runner_preflight_alias("mini".into()))
            .expect_err("a preflight off platform is refused");
        assert!(
            preflight_refused.message.contains("[platform_unsupported]"),
            "{}",
            preflight_refused.message
        );
    }

    #[test]
    fn cmd_runner_check_target_refuses_unknown_runner_and_disallowed_mode() {
        let dir = tempfile::tempdir().unwrap();
        let svc = stub_service(dir.path());
        let _guard = RunnerService::override_global(&svc);

        let mode_err = run(cmd_runner_check_target(
            "r-000000000000".into(),
            "claude".into(),
            "bypass".into(),
        ))
        .expect_err("bypass mode must be refused on remote runners");
        assert!(
            mode_err.message.contains("[mode_not_allowed_remotely]"),
            "{}",
            mode_err.message
        );

        let unknown_err = run(cmd_runner_check_target(
            "r-000000000000".into(),
            "claude".into(),
            "ask".into(),
        ))
        .expect_err("unknown runner must be refused");
        assert!(
            unknown_err.message.contains("[unknown_runner]"),
            "{}",
            unknown_err.message
        );
    }
}
