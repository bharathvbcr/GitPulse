//! Gate verdict machinery shared by every mutating command, plus harness and policy commands.

use super::*;
use crate::ipc_error::CommandError;

// ---------------------------------------------------------------------------
// MANVI harness: policy-gated Git actions, and the AI features (loopback, or Claude through Manvi).
// ---------------------------------------------------------------------------

/// A Git action's result together with the policy decision it ran under.
///
/// The verdict travels with every guarded action so the UI can distinguish an
/// action the gate approved from one that ran with no gate available. They are
/// not the same event and are never rendered the same way.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: crate::harness::PolicyVerdict,
    pub output: T,
}

/// Evaluates one command line, refusing the action when a rule fires.
///
/// Thin delegate to the harness's canonical owner (`crate::harness::
/// guard_command`), so this file keeps no second copy of render→check→refuse.
pub(super) fn guard(
    repo_path: &str,
    argv: &[&str],
) -> Result<crate::harness::PolicyVerdict, String> {
    // Every mutation passes here, and only mutations: the user clicked
    // something, so the spawn gate must not defer it behind refresh traffic.
    crate::engine::process::mark_user_action(repo_path);
    crate::harness::guard_command(repo_path, argv)
}

/// [`guard`] for a human-initiated desktop UI push (`cmd_push`), passing
/// explicit user-initiated context so `command.remote_push` does not block
/// human UI pushes while `command.force_push` remains strictly enforced.
pub(super) fn guard_user_initiated(
    repo_path: &str,
    argv: &[&str],
) -> Result<crate::harness::PolicyVerdict, String> {
    crate::engine::process::mark_user_action(repo_path);
    crate::harness::guard_command_user_initiated(repo_path, argv)
}

/// [`guard`] for a file write the user clicked: a save, a discard, a conflict
/// resolution, a move or a cleanup. The harness's file check resolves the
/// worktree's task binding with git, so the promotion comes first: as a
/// deferrable read that lookup is shed under memory pressure
/// (`sysload::governor`), and the click it guards would be refused with it.
pub(super) fn guard_file(
    repo_path: &str,
    file_path: &str,
    op: &str,
) -> Result<crate::harness::PolicyVerdict, String> {
    crate::engine::process::mark_user_action(repo_path);
    crate::harness::guard_file(repo_path, file_path, op)
}

/// [`guard_file`] for a click that writes many files: one verdict per file, in
/// order, with the scope resolved once. The promotion is made here, on the
/// calling thread, before the harness resolves that scope.
pub(super) fn guard_files(
    repo_path: &str,
    file_paths: &[&str],
    op: &str,
) -> Result<Vec<crate::harness::PolicyVerdict>, String> {
    crate::engine::process::mark_user_action(repo_path);
    crate::harness::guard_files(repo_path, file_paths, op)
}

/// [`guard`] for a mutation nobody clicked (the auto-fetch timer): the same
/// write gate, without promoting the command to a user action, so the spawn
/// gate can still defer or shed it behind the user's own work.
pub(super) fn guard_background(
    repo_path: &str,
    argv: &[&str],
) -> Result<crate::harness::PolicyVerdict, String> {
    crate::harness::guard_command(repo_path, argv)
}

/// A guarded action that selected no git command. The gate did not run
/// because there was nothing to judge; `checked` stays false so that is
/// not reported as an allow.
pub(super) fn no_git_verdict() -> crate::harness::PolicyVerdict {
    crate::harness::PolicyVerdict {
        status: crate::harness::PolicyStatus::Unchecked,
        checked: false,
        target: "no git command".to_string(),
        rule: String::new(),
        severity: String::new(),
        reason: String::new(),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: "no git command was required".to_string(),
        detail_code: "no_mutation".to_string(),
    }
}

/// Picks the verdict a multi-command action should report.
///
/// Ranking, strictest first:
/// Blocked > Warned > Widened > Granted > Degraded > Demoted > Unchecked > Allowed.
///
/// Blocked never actually reaches here as a survivor — `guard` refuses on it —
/// but the ranking still documents intent. A warning is an explicit rule
/// firing, a demotion is posture noise, an unchecked gate is an absence of a
/// check, and a clean allow carries nothing worth surfacing over its peers.
///
/// The three middle rungs are all "a rule fired and something waived it", and
/// they are ordered by who did the waiving and how long it lasts. `Widened`
/// outranks `Granted` because a grant expires and appended scope does not: the
/// widening is still there in the next run with no grant beside it, so it is
/// the one worth surfacing when a multi-command action produced both.
/// `Degraded` sits below them because no rule fired at all — some simply could
/// not be asked — but above `Demoted`, which is a posture the user chose.
pub(crate) fn strictest_verdict(
    a: crate::harness::PolicyVerdict,
    b: crate::harness::PolicyVerdict,
) -> crate::harness::PolicyVerdict {
    use crate::harness::PolicyStatus::*;
    let rank = |v: &crate::harness::PolicyVerdict| match v.status {
        Blocked => 8,
        Warned => 7,
        Widened => 6,
        Granted => 5,
        Degraded => 4,
        Demoted => 3,
        Unchecked => 2,
        Allowed => 1,
    };
    if rank(&a) >= rank(&b) {
        a
    } else {
        b
    }
}

/// Accumulates the verdicts of every command and file check one handler judges
/// and yields the strictest, so a warning on an early line is not overwritten
/// by a later clean pass. Interior mutability because the gate closures the
/// engines take are `Fn`, and two closures (command and file) feed one fold.
#[derive(Default)]
pub(super) struct VerdictFold(std::cell::RefCell<Option<crate::harness::PolicyVerdict>>);

impl VerdictFold {
    pub(super) fn record(&self, verdict: crate::harness::PolicyVerdict) {
        let mut slot = self.0.borrow_mut();
        *slot = Some(match slot.take() {
            Some(previous) => strictest_verdict(previous, verdict),
            None => verdict,
        });
    }

    /// Judges nothing yet: `None`, never a fabricated allow.
    pub(super) fn finish(self) -> Option<crate::harness::PolicyVerdict> {
        self.0.into_inner()
    }
}

/// Degraded status used when the probe task itself failed to run (pool join
/// error). Mirrors the shape `HarnessStatus::probe` produces for a dead
/// sidecar, so the UI cannot tell the two apart by structure.
pub(super) fn harness_join_failure(error: String) -> crate::harness::HarnessStatus {
    crate::harness::HarnessStatus {
        available: false,
        binary: String::new(),
        protocol: 0,
        posture: String::new(),
        ops: Vec::new(),
        error,
        error_code: "unavailable".into(),
    }
}

#[tauri::command(async)]
pub async fn cmd_harness_status() -> crate::harness::HarnessStatus {
    // Probing can spawn the sidecar and wait out a 20s handshake; keep that
    // off the async workers.
    off_thread(|| {
        Ok::<_, String>(crate::harness::HarnessStatus::probe()).map_err(CommandError::from)
    })
    .await
    .unwrap_or_else(|e| harness_join_failure(e.to_string()))
}

/// Drops the current sidecar and clears its backoff, so the next call starts a
/// fresh one. The UI's "reconnect" affordance after installing MANVI.
#[tauri::command(async)]
pub async fn cmd_harness_reconnect() -> crate::harness::HarnessStatus {
    off_thread(|| {
        crate::harness::sidecar::reset();
        Ok::<_, String>(crate::harness::HarnessStatus::probe()).map_err(CommandError::from)
    })
    .await
    .unwrap_or_else(|e| harness_join_failure(e.to_string()))
}

/// Where a Claude-selected Manvi gets its credential, for the Manvi card.
/// Neither key crosses into the webview; the account name, its workspace id
/// and the reason it was chosen are not secrets.
#[derive(Debug, serde::Serialize)]
pub struct ClaudeCredentialStatus {
    /// Whether GitPulse's own Keychain entry holds a key.
    pub key_saved: bool,
    /// The `~/.anthropic-accounts` account Manvi will bill. When set it is
    /// used instead of the saved key.
    pub account: Option<crate::harness::anthropic_account::Account>,
    /// Why a registry that exists could not be read. Manvi will not start on
    /// Claude until it is fixed, rather than fall back to the saved key.
    pub account_error: Option<String>,
}

/// Which credential Manvi would use for Claude: the machine's
/// `anthropic-account` registry when there is one, else GitPulse's saved key.
#[tauri::command(async)]
pub async fn cmd_claude_key_status() -> Result<ClaudeCredentialStatus, IpcError> {
    off_thread(|| {
        use crate::harness::anthropic_account::{detect, Detection};
        let (account, account_error) = match detect() {
            Detection::Absent => (None, None),
            Detection::Found { account, .. } => (Some(account), None),
            Detection::Broken(why) => (None, Some(why)),
        };
        let key_saved = crate::harness::claude_key::Keychain::system()?.present()?;
        Ok(ClaudeCredentialStatus {
            key_saved,
            account,
            account_error,
        })
    })
    .await
}

/// Saves the Claude API key Manvi uses when Claude is its model, replacing
/// any saved one, and stops a worker still holding the old key.
#[tauri::command(async)]
pub async fn cmd_claude_key_save(
    key: String,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<(), IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::harness::claude_key::Keychain::system()?.save(&key)?;
        workbench.retire_claude_worker();
        crate::harness::steward::note_claude_credential_changed();
        Ok(())
    })
    .await
}

/// Removes the saved Claude API key and stops a worker holding it.
#[tauri::command(async)]
pub async fn cmd_claude_key_delete(
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<(), IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::harness::claude_key::Keychain::system()?.delete()?;
        workbench.retire_claude_worker();
        crate::harness::steward::note_claude_credential_changed();
        Ok(())
    })
    .await
}

/// Judges `command` for `repo_path` on the calling thread.
///
/// `root` crosses a process boundary into the harness sidecar, so it is
/// resolved as a repository here instead of being forwarded as an arbitrary
/// string. Filesystem-only on purpose — judging a command starts nothing in
/// the checkout, so this asks for identity, not execution authority.
///
/// A path that is not a repository comes back unchecked, carrying the
/// resolution failure as its detail, rather than as a verdict for a root the
/// gate was never given.
#[cfg(test)]
pub(super) fn policy_verdict_for(repo_path: &str, command: &str) -> crate::harness::PolicyVerdict {
    match crate::engine::git_cli::validate_repo_path(repo_path) {
        Ok(repo) => crate::harness::check_command(&repo.to_string_lossy(), command, None),
        Err(reason) => crate::harness::PolicyVerdict::unchecked(
            command,
            &crate::harness::HarnessError::Unavailable(reason),
        ),
    }
}

/// Evaluates policy, active capability grants, and sandbox eligibility for a
/// command without executing it.
#[tauri::command(async)]
pub async fn cmd_policy_dry_run(
    repo_path: String,
    command: String,
    working_dir: Option<String>,
) -> Result<crate::harness::policy::PolicyDryRunResult, IpcError> {
    off_thread(move || {
        Ok(crate::harness::policy::evaluate_policy_dry_run(
            &repo_path,
            &command,
            working_dir.as_deref(),
        ))
    })
    .await
}

/// Creates a scoped capability grant (`TTL + path-glob + argv-prefix`) in
/// Waylode's host-local capability grant store.
///
/// Untrusted `granted_by` input is removed; personal offline repositories
/// continue to work without an IdP sign-in.
#[tauri::command(async)]
pub async fn cmd_create_capability_grant(
    repo_path: String,
    ttl_secs: u64,
    path_globs: Vec<String>,
    argv_prefixes: Vec<String>,
    reason: String,
    oidc_token: Option<String>,
    grant_assertion_jwt: Option<String>,
) -> Result<crate::grants::CapabilityGrant, IpcError> {
    let _ = (oidc_token, grant_assertion_jwt);
    off_thread(move || {
        let canon = validate_repo(&repo_path)?;
        let req = crate::grants::CreateGrantRequest {
            ttl_secs,
            path_globs,
            argv_prefixes,
            reason,
            granted_by: None,
        };
        crate::grants::create_grant(&canon.to_string_lossy(), req).map_err(CommandError::from)
    })
    .await
}

/// Revokes a scoped capability grant by `grant_id`.
#[tauri::command(async)]
pub async fn cmd_revoke_capability_grant(
    repo_path: String,
    grant_id: String,
) -> Result<bool, IpcError> {
    off_thread(move || {
        let canon = validate_repo(&repo_path)?;
        crate::grants::revoke_grant(&canon.to_string_lossy(), &grant_id).map_err(CommandError::from)
    })
    .await
}

/// Lists all active (non-expired) scoped capability grants for `repo_path`.
#[tauri::command(async)]
pub async fn cmd_list_capability_grants(
    repo_path: String,
) -> Result<Vec<crate::grants::CapabilityGrant>, IpcError> {
    off_thread(move || {
        let canon =
            crate::engine::git_cli::validate_repo_path(&repo_path).map_err(CommandError::from)?;
        crate::grants::list_active_grants(&canon.to_string_lossy()).map_err(CommandError::from)
    })
    .await
}

/// Generates a redacted local ledger audit export payload with SHA-256 digest (`audit_export`).
/// Runs completely offline in Waylode Primary without sign-in or network calls.
#[tauri::command(async)]
pub async fn cmd_audit_export_generate(
    req: crate::ledger::audit_export::AuditExportRequest,
) -> Result<crate::ledger::audit_export::AuditExportReport, IpcError> {
    off_thread(move || crate::ledger::audit_export::build_audit_export(&req)).await
}

/// Execution-policy manifest rules loaded from `policy-bundles.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePolicyBundleSpec {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    #[serde(default)]
    pub forbidden_changes: Vec<String>,
    #[serde(default)]
    pub sample_commands: Vec<String>,
    #[serde(default)]
    pub sample_paths: Vec<String>,
}

/// Signer & org metadata assembled from `policy-bundle-state.json` and
/// `remote-control.json` (when present).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActiveBundleSignerMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_approval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// Read-only snapshot rendered by `PolicyActivity.svelte`'s active bundle rule
/// inspector drawer. Usable in Primary Free without sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePolicyBundleInspector {
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<ActivePolicyBundleSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<ActiveBundleSignerMeta>,
}

#[derive(Debug, Deserialize)]
struct StoredBundleDiskFile {
    #[serde(default)]
    active: Option<ActivePolicyBundleSpec>,
}

#[derive(Debug, Deserialize)]
struct BundleStateVersionRecord {
    version: i64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct BundleAntiRollbackDiskFile {
    #[serde(default)]
    spaces: std::collections::BTreeMap<String, BundleStateVersionRecord>,
}

pub(crate) fn read_active_policy_bundle_in_dir(
    config_dir: Option<&std::path::Path>,
) -> ActivePolicyBundleInspector {
    use sha2::{Digest as _, Sha256};
    let Some(dir) = config_dir else {
        return ActivePolicyBundleInspector {
            active: false,
            sha256: None,
            bundle: None,
            signer: None,
        };
    };

    let bundle = std::fs::read(dir.join("policy-bundles.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<StoredBundleDiskFile>(&bytes).ok())
        .and_then(|file| file.active);

    let sha256 = bundle.as_ref().and_then(|spec| {
        serde_json::to_vec(spec).ok().map(|encoded| {
            let digest = Sha256::digest(&encoded);
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        })
    });

    let mut signer = ActiveBundleSignerMeta::default();
    let mut has_signer = false;

    if let Ok(state_bytes) = std::fs::read(dir.join("policy-bundle-state.json")) {
        if let Ok(state) = serde_json::from_slice::<BundleAntiRollbackDiskFile>(&state_bytes) {
            if let Some((space_id, rec)) = state.spaces.into_iter().next() {
                signer.space_id = Some(space_id);
                signer.bundle_version = Some(rec.version);
                signer.state_sha256 = Some(rec.sha256);
                has_signer = true;
            }
        }
    }

    if let Ok(remote_cfg) = crate::remote::config::RemoteControlConfig::load_from_dir(dir) {
        if let Some(org_bundle) = remote_cfg.org_policy_bundle {
            signer.org_id = Some(org_bundle.org_id);
            signer.key_id = Some(org_bundle.key_id);
            signer.remote_approval = Some(
                match org_bundle.remote_approval {
                    crate::remote::config::RemoteApprovalPolicy::Allow => "allow",
                    crate::remote::config::RemoteApprovalPolicy::StepUp => "step_up",
                    crate::remote::config::RemoteApprovalPolicy::Deny => "deny",
                }
                .to_string(),
            );
            signer.relay_url = org_bundle.relay_url;
            signer.expires_at = Some(org_bundle.expires_at);
            has_signer = true;
        }
    }

    ActivePolicyBundleInspector {
        active: bundle.is_some() || has_signer,
        sha256,
        bundle,
        signer: if has_signer { Some(signer) } else { None },
    }
}

/// Returns the active loaded policy bundle rules and signer metadata for the
/// `PolicyActivity.svelte` inspector drawer.
#[tauri::command(async)]
pub async fn cmd_active_policy_bundle() -> Result<ActivePolicyBundleInspector, IpcError> {
    off_thread(|| {
        let dir = crate::tool_config::default_config_dir();
        Ok::<_, CommandError>(read_active_policy_bundle_in_dir(dir.as_deref()))
    })
    .await
}

#[cfg(test)]
mod policy_command_tests {
    use crate::procguard::LockedSpawn;

    #[test]
    fn dry_run_and_capability_grant_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let repo = dir.path().to_str().unwrap();

        let created = crate::grants::create_grant(
            repo,
            crate::grants::CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["cargo check".into()],
                reason: "verify build".into(),
                granted_by: None,
            },
        )
        .unwrap();

        let listed = crate::grants::list_active_grants(repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
        assert!(!dir
            .path()
            .join(".waylode")
            .join("capability-grants.json")
            .exists());

        // Outside `src/**` working_dir, the path-scoped grant does not match.
        let dry_root = crate::harness::policy::evaluate_policy_dry_run(repo, "cargo check", None);
        assert!(dry_root.active_grant.is_none());

        // Inside `src`, both `src/**` and `cargo check` match.
        let dry_src =
            crate::harness::policy::evaluate_policy_dry_run(repo, "cargo check", Some("src"));
        assert_eq!(
            dry_src.active_grant.as_ref().map(|g| g.grant_id.as_str()),
            Some(created.id.as_str())
        );

        assert!(crate::grants::revoke_grant(repo, &created.id).unwrap());
        assert!(crate::grants::list_active_grants(repo).unwrap().is_empty());
    }

    #[test]
    fn active_policy_bundle_inspector_reads_manifest_and_signer_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let empty = super::read_active_policy_bundle_in_dir(Some(dir.path()));
        assert!(!empty.active);
        assert!(empty.bundle.is_none());

        std::fs::write(
            dir.path().join("policy-bundles.json"),
            r#"{"active":{"id":"org-sec","name":"Org Security","version":"2.0.0","allowed_commands":["git status"],"forbidden_changes":[".env*"]}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("policy-bundle-state.json"),
            r#"{"spaces":{"sp_1":{"version":7,"sha256":"abcdef"}}}"#,
        )
        .unwrap();

        let snap = super::read_active_policy_bundle_in_dir(Some(dir.path()));
        assert!(snap.active);
        assert_eq!(snap.bundle.as_ref().unwrap().id, "org-sec");
        assert_eq!(
            snap.bundle.as_ref().unwrap().forbidden_changes,
            vec![".env*"]
        );
        assert!(snap.sha256.as_ref().unwrap().len() == 64);
        assert_eq!(
            snap.signer.as_ref().unwrap().space_id.as_deref(),
            Some("sp_1")
        );
        assert_eq!(snap.signer.as_ref().unwrap().bundle_version, Some(7));
    }
}
