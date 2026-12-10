//! Remote runner & Cloud VM commands (100% Primary, zero sign-in/paywall).

use super::*;
use crate::runner::bundle::SnapshotReview;
use crate::runner::provision::ProvisionRequest;
use crate::runner::service::RunnerService;
use crate::runner::types::{
    ApprovalList, ApprovalView, ProvisionBudgetView, RunnerProbe, RunnerSession, RunnerStarted,
    RunnerStatus, RunnerView, StopOutcome, TeardownOutcome,
};
use crate::terminal::{OutputChannel, TerminalSessions, TerminalSpawned};
use serde::{Deserialize, Serialize};

pub const RUNNER_SPAWNED_EVENT: &str = "terminal-runner-spawned";

/// Event payload emitted on [`RUNNER_SPAWNED_EVENT`]. Matches
/// `TerminalRunnerSpawnedPayload` in `src/lib/terminal/agentEvents.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRunnerSpawnedPayload {
    pub id: String,
    pub repo_path: String,
    pub launcher: String,
    pub runner_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub interactive: bool,
}

pub(crate) struct TauriSpawner<R: tauri::Runtime> {
    app: AppHandle<R>,
    state: TerminalSessions,
    rows: u16,
    cols: u16,
    output: std::sync::Mutex<Option<crate::terminal::OutputSink>>,
    /// When true, detaches the initial sink right after spawn so the adopting
    /// frontend tab can call `cmd_terminal_attach` without hitting "already
    /// shown in a tab" or accumulating unclaimed chunks in `ptyBus`.
    detach_for_attach: bool,
    /// When true, hints the frontend to reveal the terminal dock and focus the
    /// newly opened tab (interactive starts/reconnects from the Runners UI).
    interactive: bool,
}

impl<R: tauri::Runtime> TauriSpawner<R> {
    pub(crate) fn new(
        app: AppHandle<R>,
        state: TerminalSessions,
        rows: u16,
        cols: u16,
        output: crate::terminal::OutputSink,
        detach_for_attach: bool,
        interactive: bool,
    ) -> Self {
        Self {
            app,
            state,
            rows,
            cols,
            output: std::sync::Mutex::new(Some(output)),
            detach_for_attach,
            interactive,
        }
    }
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
        if self.detach_for_attach {
            let _ = crate::terminal::detach_session(&self.state, &spawned.id);
        }
        let payload = TerminalRunnerSpawnedPayload {
            id: spawned.id.clone(),
            repo_path: tab.repo_path.clone(),
            launcher: tab.launcher.clone(),
            runner_label: tab.runner_label.clone(),
            run_id: tab.run_id.clone(),
            interactive: self.interactive,
        };
        if let Err(error) =
            crate::desktop::deliver_to_main(&self.app, RUNNER_SPAWNED_EVENT, payload, false)
        {
            log::warn!(target: "runner", "could not announce spawned runner terminal: {error}");
        }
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

/// Moves the repository's work to the runner and starts `launcher` in a terminal tab.
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub async fn cmd_runner_start<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, TerminalSessions>,
    repo_path: String,
    runner_id: String,
    launcher: String,
    permission_mode: Option<String>,
    acknowledged: Option<bool>,
    prompt: Option<String>,
    signin_account: Option<String>,
    rows: u16,
    cols: u16,
    on_output: OutputChannel,
) -> Result<RunnerStarted, IpcError> {
    let spawner = TauriSpawner::new(
        app,
        state.inner().clone(),
        rows,
        cols,
        crate::terminal::OutputSink::channel(on_output),
        true,
        true,
    );
    off_thread(move || {
        RunnerService::global()
            .start(
                crate::runner::service::StartRequest {
                    repo_path: &repo_path,
                    runner_id: &runner_id,
                    launcher: &launcher,
                    permission_mode: permission_mode.as_deref(),
                    acknowledged: acknowledged.unwrap_or(false),
                    prompt: prompt.as_deref(),
                    attempt: None,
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
    let spawner = TauriSpawner::new(
        app,
        state.inner().clone(),
        rows,
        cols,
        crate::terminal::OutputSink::channel(on_output),
        true,
        true,
    );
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
        assert!(run(cmd_runner_sessions(None)).unwrap().is_empty());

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
    }

    #[test]
    fn terminal_runner_spawned_payload_serializes_expected_contract() {
        let interactive = TerminalRunnerSpawnedPayload {
            id: "term-1".into(),
            repo_path: "/repo".into(),
            launcher: "claude".into(),
            runner_label: "gpu-box".into(),
            run_id: None,
            interactive: true,
        };
        let v = serde_json::to_value(&interactive).unwrap();
        assert_eq!(RUNNER_SPAWNED_EVENT, "terminal-runner-spawned");
        assert_eq!(
            v,
            serde_json::json!({
                "id": "term-1",
                "repo_path": "/repo",
                "launcher": "claude",
                "runner_label": "gpu-box",
                "interactive": true
            })
        );
        assert!(v.get("run_id").is_none());

        let linked = TerminalRunnerSpawnedPayload {
            run_id: Some("run-42".into()),
            interactive: false,
            ..interactive
        };
        assert_eq!(
            serde_json::to_value(&linked).unwrap()["run_id"],
            serde_json::json!("run-42")
        );
    }
}
