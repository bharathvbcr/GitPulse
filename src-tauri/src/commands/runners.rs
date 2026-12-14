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
        crate::terminal::spawn_session_recorded(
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
        )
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
    let spawner = TauriSpawner {
        app,
        state: state.inner().clone(),
        rows,
        cols,
        output: std::sync::Mutex::new(Some(crate::terminal::OutputSink::channel(on_output))),
    };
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

/// Resolves a brought-back session's base commit and local quarantine ref for
/// in-app diff inspection.
#[tauri::command(async)]
pub async fn cmd_runner_quarantine_review(session_id: String) -> Result<SnapshotReview, IpcError> {
    off_thread(move || {
        RunnerService::global()
            .quarantine_review(&session_id)
            .map_err(CommandError::from)
    })
    .await
}

/// Lands a brought-back session's quarantine ref into the checked-out branch
/// under full repository trust, the repository mutation lock, and the command
/// policy/review gate.
#[tauri::command(async)]
pub async fn cmd_runner_land_quarantine(
    session_id: String,
    expected_tip: String,
    mode: Option<MergeMode>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let output = RunnerService::global()
            .land_quarantine(
                &session_id,
                &expected_tip,
                mode.unwrap_or_default(),
                &mut |repo_path, args| {
                    let argv: Vec<&str> =
                        std::iter::once("git").chain(args.iter().copied()).collect();
                    fold.record(guard(repo_path, &argv)?);
                    Ok(())
                },
            )
            .map_err(CommandError::from)?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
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

    fn git_out(repo: &std::path::Path, args: &[&str]) -> String {
        crate::engine::git_cli::git_text(repo, args)
            .unwrap()
            .trim()
            .to_string()
    }

    fn seed_quarantine_fixture(
        state_dir: &std::path::Path,
        trusted: bool,
        with_hook: bool,
    ) -> (
        tempfile::TempDir,
        RunnerService,
        String,
        String,
        String,
        String,
    ) {
        let repo = crate::test_support::git_repo();
        if with_hook {
            // Setting a hook path makes the repository non-inert so
            // `validate_repo_git_safe` refuses it while untrusted.
            crate::test_support::git_in(repo.path(), &["config", "core.hooksPath", ".githooks"]);
        }
        std::fs::write(repo.path().join("shared.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "shared.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "base"]);
        let base = git_out(repo.path(), &["rev-parse", "HEAD"]);
        let repo_key = crate::runner::bundle::repo_key(repo.path()).unwrap();

        crate::test_support::git_in(repo.path(), &["checkout", "-q", "--detach", &base]);
        std::fs::write(repo.path().join("remote.txt"), "from runner\n").unwrap();
        std::fs::write(repo.path().join("shared.txt"), "runner change\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "remote.txt", "shared.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "remote work"]);
        let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);
        let tree = git_out(repo.path(), &["rev-parse", "HEAD^{tree}"]);

        let sid = "0123456789abcdef".to_string();
        let qref = format!("refs/gitpulse/quarantine/runners/box/{sid}");
        crate::test_support::git_in(repo.path(), &["update-ref", &qref, &tip]);
        crate::test_support::git_in(repo.path(), &["switch", "-q", "main"]);
        if !trusted {
            let _ = crate::repository_trust::revoke(repo.path().to_str().unwrap());
        }

        let svc = stub_service(state_dir);
        let runners_file = crate::runner::registry::RunnersFile {
            version: crate::runner::registry::VERSION,
            runners: vec![crate::runner::registry::Runner {
                id: "r-000000000001".into(),
                alias: "box".into(),
                label: "Box".into(),
                added_at: 1_700_000_000_000,
                origin: crate::runner::registry::Origin::User,
                ssh: crate::runner::registry::SshRef::user(),
                target: "dev@box:22".into(),
                provisioner: None,
                last_probe: None,
                tools: None,
                last_used_at: None,
                sessions: vec![crate::runner::registry::Session {
                    id: sid.clone(),
                    repo_path: repo.path().to_string_lossy().into_owned(),
                    repo_key,
                    head: base.clone(),
                    launcher: "claude".into(),
                    mode: Some("ask".into()),
                    created_at: 1_700_000_000_000,
                    state: crate::runner::registry::SessionState::Ended,
                    brought_back_tree: Some(tree),
                    run_id: None,
                    active_since: None,
                    missed: 0,
                    last_missed_at: None,
                }],
                unsupported: Vec::new(),
            }],
            provision_budget: None,
        };
        crate::runner::registry::save(Some(&state_dir.join("runners.json")), &runners_file)
            .unwrap();
        (repo, svc, sid, base, tip, qref)
    }

    #[test]
    fn quarantine_review_enforces_trust_and_handles_missing_ref() {
        let state_dir = tempfile::tempdir().unwrap();
        let (repo, svc, sid, base, tip, qref) =
            seed_quarantine_fixture(state_dir.path(), false, true);
        let _guard = RunnerService::override_global(&svc);

        let err = run(cmd_runner_quarantine_review(sid.clone()))
            .expect_err("untrusted non-inert repo must be refused");
        assert!(
            err.message.contains(crate::repository_trust::REQUIRED),
            "expected repository trust refusal"
        );

        crate::test_support::trust_repo(repo.path());
        let review = run(cmd_runner_quarantine_review(sid.clone())).unwrap();
        assert_eq!(review.merge_base, base);
        assert_eq!(review.manifest.tip_oid, tip);
        assert_eq!(review.quarantine_ref, qref);
        assert_eq!(review.files_total, 2);

        crate::test_support::git_in(repo.path(), &["update-ref", "-d", &qref]);
        let missing = run(cmd_runner_quarantine_review(sid))
            .expect_err("pruned quarantine ref must be refused");
        assert!(
            missing.message.contains("[snapshot_refused]"),
            "expected snapshot_refused code"
        );
        assert!(
            missing.message.contains("Bring the session back again"),
            "expected fresh bring-back guidance"
        );
    }

    #[test]
    fn land_quarantine_refuses_untrusted_repo() {
        let state_dir = tempfile::tempdir().unwrap();
        let (_repo, svc, sid, _base, tip, _qref) =
            seed_quarantine_fixture(state_dir.path(), false, false);
        let _guard = RunnerService::override_global(&svc);

        let err = run(cmd_runner_land_quarantine(
            sid,
            tip,
            Some(MergeMode::Default),
        ))
        .expect_err("untrusted repo must be refused for landing");
        assert!(
            err.message.contains(crate::repository_trust::REQUIRED),
            "expected repository trust refusal"
        );
    }

    #[test]
    fn land_quarantine_is_blocked_by_review_gate() {
        let state_dir = tempfile::tempdir().unwrap();
        let (repo, svc, sid, base, tip, qref) =
            seed_quarantine_fixture(state_dir.path(), true, false);
        let _guard = RunnerService::override_global(&svc);

        let common = crate::harness::review::common_dir(repo.path()).unwrap();
        crate::tool_config::set_review_gate(Some(&common), Some(true)).unwrap();
        let result = run(cmd_runner_land_quarantine(
            sid,
            tip.clone(),
            Some(MergeMode::Default),
        ));
        let _ = crate::tool_config::set_review_gate(Some(&common), None);

        let err = result.expect_err("review gate must block unreviewed quarantine ref");
        assert!(
            err.message.contains("review gate") || err.message.contains("no task run recorded"),
            "expected review gate block"
        );
        assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), base);
        assert_eq!(git_out(repo.path(), &["rev-parse", &qref]), tip);
    }

    #[test]
    fn land_quarantine_clean_modes_dirty_tree_and_conflict_abort() {
        for mode in [
            MergeMode::Default,
            MergeMode::FfOnly,
            MergeMode::NoFf,
            MergeMode::Squash,
        ] {
            let state_dir = tempfile::tempdir().unwrap();
            let (repo, svc, sid, base, tip, _qref) =
                seed_quarantine_fixture(state_dir.path(), true, false);
            let _guard = RunnerService::override_global(&svc);

            let landed = run(cmd_runner_land_quarantine(sid, tip.clone(), Some(mode))).unwrap();
            assert!(!landed.output.is_empty());
            assert!(repo.path().join("remote.txt").exists());
            let head = git_out(repo.path(), &["rev-parse", "HEAD"]);
            assert_ne!(head, base);
            if matches!(mode, MergeMode::Default | MergeMode::FfOnly) {
                assert_eq!(head, tip);
            }
        }

        // Dirty working tree refuses and preserves quarantine ref.
        {
            let state_dir = tempfile::tempdir().unwrap();
            let (repo, svc, sid, base, tip, qref) =
                seed_quarantine_fixture(state_dir.path(), true, false);
            let _guard = RunnerService::override_global(&svc);

            std::fs::write(repo.path().join("dirty.txt"), "untracked").unwrap();
            let err = run(cmd_runner_land_quarantine(
                sid,
                tip.clone(),
                Some(MergeMode::Default),
            ))
            .expect_err("dirty working tree must be refused");
            assert!(
                err.message.contains("uncommitted changes"),
                "expected dirty working tree refusal"
            );
            assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), base);
            assert_eq!(git_out(repo.path(), &["rev-parse", &qref]), tip);
        }

        // Merge conflict aborts cleanly without deleting quarantine ref.
        for mode in [MergeMode::Default, MergeMode::Squash] {
            let state_dir = tempfile::tempdir().unwrap();
            let (repo, svc, sid, _base, tip, qref) =
                seed_quarantine_fixture(state_dir.path(), true, false);
            let _guard = RunnerService::override_global(&svc);

            std::fs::write(repo.path().join("shared.txt"), "local conflicting edit\n").unwrap();
            crate::test_support::git_in(repo.path(), &["add", "shared.txt"]);
            crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "local conflict"]);
            let pre_head = git_out(repo.path(), &["rev-parse", "HEAD"]);

            let err = run(cmd_runner_land_quarantine(sid, tip.clone(), Some(mode)))
                .expect_err("conflicting merge must be refused");
            assert!(
                err.message.contains("aborted cleanly"),
                "expected clean abort message"
            );
            assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), pre_head);
            assert!(
                git_out(repo.path(), &["status", "--porcelain"]).is_empty(),
                "working tree must be clean after conflict abort"
            );
            assert_eq!(git_out(repo.path(), &["rev-parse", &qref]), tip);
        }
    }
}
