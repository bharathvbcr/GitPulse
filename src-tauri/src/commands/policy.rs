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
pub(super) fn strictest_verdict(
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
        governance: None,
        ops: Vec::new(),
        error,
        error_code: "unavailable".into(),
    }
}

/// Minimal RFC3339 UTC/offset timestamp parser returning Unix epoch seconds.
/// Returns `None` if the timestamp cannot be parsed.
fn parse_rfc3339_unix_secs(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: i64 = s[5..7].parse().ok()?;
    let day: i64 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = &after_dot[frac_len..];
    }
    let tz_offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6
        && (rest.starts_with('+') || rest.starts_with('-'))
        && rest.as_bytes()[3] == b':'
    {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz_h: i64 = rest[1..3].parse().ok()?;
        let tz_m: i64 = rest[4..6].parse().ok()?;
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };
    // Howard Hinnant's days_from_civil algorithm (Gregorian calendar -> days since 1970-01-01).
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hour * 3600 + min * 60 + sec - tz_offset_secs)
}

/// Counts active (non-consumed, non-expired) grants in `<repo>/.devcouncil/harness-grants.json`.
fn active_repo_grant_count(repo_path: Option<&str>) -> usize {
    let Some(repo) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    let view = crate::grants::view(repo);
    if !view.available {
        return 0;
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    view.grants
        .iter()
        .filter(|g| {
            if g.consumed {
                return false;
            }
            if g.expires_at.trim().is_empty() {
                return true;
            }
            parse_rfc3339_unix_secs(&g.expires_at)
                .map(|exp| exp > now_secs)
                .unwrap_or(true)
        })
        .count()
}

/// Queries the sidecar's authoritative `GovernanceSummary`, falling back cleanly
/// to legacy protocol v1 `hello.posture` + `grants::view` when talking to an
/// older `manvi` binary that omits `governance` and `governance.status`.
pub(crate) fn governance_status_for(
    repo_path: Option<&str>,
) -> Option<crate::harness::GovernanceSummary> {
    let (_, hello) = crate::harness::sidecar::handshake().ok()?;
    let repo_grants = active_repo_grant_count(repo_path);

    if hello
        .ops
        .iter()
        .any(|op| op == crate::harness::protocol::OP_GOVERNANCE_STATUS)
    {
        let params = repo_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|root| serde_json::json!({ "root": root }));
        if let Ok(summary) = crate::harness::sidecar::call_typed::<crate::harness::GovernanceSummary>(
            crate::harness::protocol::OP_GOVERNANCE_STATUS,
            params,
            crate::harness::DEFAULT_CALL_TIMEOUT,
        ) {
            return Some(summary.with_active_grants(repo_grants));
        }
    }

    let base = hello.governance.unwrap_or_else(|| {
        crate::harness::GovernanceSummary::from_legacy(&hello.posture, repo_grants)
    });
    Some(base.with_active_grants(repo_grants))
}

#[tauri::command(async)]
pub async fn cmd_governance_status(
    repo_path: Option<String>,
) -> Option<crate::harness::GovernanceSummary> {
    off_thread(move || {
        Ok::<_, String>(governance_status_for(repo_path.as_deref())).map_err(CommandError::from)
    })
    .await
    .ok()
    .flatten()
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
/// `<repo>/.waylode/capability-grants.json`.
#[tauri::command(async)]
pub async fn cmd_create_capability_grant(
    repo_path: String,
    ttl_secs: u64,
    path_globs: Vec<String>,
    argv_prefixes: Vec<String>,
    reason: String,
    granted_by: Option<String>,
) -> Result<crate::grants::CapabilityGrant, IpcError> {
    off_thread(move || {
        let canon = validate_repo(&repo_path)?;
        let req = crate::grants::CreateGrantRequest {
            ttl_secs,
            path_globs,
            argv_prefixes,
            reason,
            granted_by,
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
                granted_by: Some("ui-operator".into()),
            },
        )
        .unwrap();

        let listed = crate::grants::list_active_grants(repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);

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
}
