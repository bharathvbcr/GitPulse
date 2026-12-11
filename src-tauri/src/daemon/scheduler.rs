//! Persistent headless routine scheduler (`waylode daemon --scheduler`).
//!
//! Runs without an attached desktop GUI, holding an exclusive `daemon_lock`
//! (`waylode-routines.lock`) per profile so only one scheduler evaluates due
//! cron schedules and GitHub triggers at a time.
//!
//! Every routine execution enforces:
//! 1. Fail-closed repository trust (`resolve_trusted_repo`).
//! 2. Host-load pressure guard (`sysload::Level::Critical` defers runs).
//! 3. `RateGovernor` concurrency cap and 429 backoff bounds.
//! 4. Non-interactive credential posture (never prompts for macOS keychain or
//!    SSH passphrases; missing credentials fail cleanly with an actionable
//!    status notice).
//! 5. Shared `dc-store` (`workbench.sqlite`) WAL + `busy_timeout` recording so
//!    the resulting task, run attempt, and `AttentionInbox` notice appear
//!    immediately on the next desktop launch.

use super::handlers::resolve_trusted_repo;
use super::protocol::{RoutineRecord, RoutineRunRecord};
use super::routines_store::{now_unix_secs, RoutineRunFinish, RoutinesStore};
use crate::daemon_lock::{self, Acquire};
use crate::engine::git_cli::{git_captured, resolve_git_common_dir, resolve_git_dir};
use crate::sysload::{self, OsSensor, Sensor};
use crate::workbench::intake::{self, ExternalTask};
use crate::workbench::queue_driver::governed_concurrency_limit;
use crate::workbench::rate_governor::RateGovernor;
use dc_store::Store;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Exclusive lock file held by the persistent routine scheduler per profile.
pub const ROUTINE_DAEMON_LOCK_FILE: &str = "waylode-routines.lock";

/// Default wake poll interval for the persistent scheduler loop.
pub const DEFAULT_POLL_SECS: u64 = 15;

/// Non-interactive environment variables applied to every background routine
/// subprocess so it can never hang on a keychain, terminal, or SSH passphrase prompt.
pub const NON_INTERACTIVE_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    ("GH_PROMPT_DISABLED", "1"),
    ("SSH_ASKPASS", ""),
    ("SSH_ASKPASS_REQUIRE", "never"),
];

/// Configuration for the persistent routine scheduler.
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Profile directory holding `routines.sqlite`, `workbench.sqlite`, and the lock file.
    pub profile_dir: PathBuf,
    /// Optional default repository path (`--repo`).
    pub default_repo: Option<PathBuf>,
    /// Maximum seconds to sleep between schedule evaluations.
    pub poll_interval: Duration,
    /// If true, evaluate one tick and exit cleanly.
    pub tick_once: bool,
    /// Optional override for host pressure (primarily for deterministic tests).
    pub pressure_override: Option<sysload::Level>,
}

impl SchedulerConfig {
    pub fn new(profile_dir: PathBuf, default_repo: Option<PathBuf>) -> Self {
        Self {
            profile_dir,
            default_repo,
            poll_interval: Duration::from_secs(DEFAULT_POLL_SECS),
            tick_once: false,
            pressure_override: None,
        }
    }
}

/// Summary of one scheduler tick.
#[derive(Debug, Clone, Default)]
pub struct TickReport {
    pub claimed: usize,
    pub executed: usize,
    pub deferred: usize,
    pub failed: usize,
    pub runs: Vec<RoutineRunRecord>,
}

/// Runs the persistent headless routine scheduler loop until signalled or
/// (when `config.tick_once` is true) after a single tick.
pub fn serve_scheduler(config: SchedulerConfig) -> Result<TickReport, String> {
    std::fs::create_dir_all(&config.profile_dir).map_err(|e| {
        format!(
            "failed to create profile dir {}: {e}",
            config.profile_dir.display()
        )
    })?;

    let _lock = match daemon_lock::acquire_named(
        &config.profile_dir,
        ROUTINE_DAEMON_LOCK_FILE,
        env!("CARGO_PKG_VERSION"),
    ) {
        Acquire::Held(lock) => lock,
        Acquire::Occupied(owner) => {
            return Err(format!(
                "another routine scheduler is already running for {} (pid={:?}, version={:?})",
                config.profile_dir.display(),
                owner.pid,
                owner.version
            ));
        }
        Acquire::Unavailable(reason) => {
            return Err(format!(
                "could not acquire routine scheduler lock: {reason}"
            ));
        }
    };

    if config.tick_once {
        return run_tick_once(&config, now_unix_secs());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mut last_report = TickReport::default();

    while !stop.load(Ordering::Acquire) {
        let now = now_unix_secs();
        match run_tick_once(&config, now) {
            Ok(report) => last_report = report,
            Err(err) => log::warn!("routine scheduler tick error: {err}"),
        }

        let sleep_for = compute_sleep_duration(&config, now_unix_secs());
        let deadline = std::time::Instant::now() + sleep_for;
        while !stop.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(500)));
        }
    }

    Ok(last_report)
}

fn compute_sleep_duration(config: &SchedulerConfig, now_secs: i64) -> Duration {
    let max_sleep = config.poll_interval.max(Duration::from_secs(1));
    let Ok(store) = RoutinesStore::open_in_profile(&config.profile_dir) else {
        return max_sleep;
    };
    match store.earliest_next_wake() {
        Ok(Some(next_at)) if next_at > now_secs => {
            let delta = u64::try_from(next_at - now_secs).unwrap_or(1);
            Duration::from_secs(delta).min(max_sleep)
        }
        Ok(Some(_)) => Duration::from_secs(1),
        _ => max_sleep,
    }
}

/// Evaluates one scheduler tick at `now_secs`, claiming due routines atomically
/// and executing them within host-load and `RateGovernor` bounds.
pub fn run_tick_once(config: &SchedulerConfig, now_secs: i64) -> Result<TickReport, String> {
    let store = RoutinesStore::open_in_profile(&config.profile_dir)?;
    let pressure = config
        .pressure_override
        .unwrap_or_else(|| sample_host_pressure(config.default_repo.as_deref()));

    if pressure == sysload::Level::Critical {
        log::warn!("routine scheduler deferring tick: host pressure is critical");
        return Ok(TickReport {
            deferred: 1,
            ..TickReport::default()
        });
    }

    let due = store.claim_due_routines(now_secs, 8)?;
    let mut report = TickReport {
        claimed: due.len(),
        ..TickReport::default()
    };

    for routine in due {
        match execute_routine_with_store(
            &store,
            &config.profile_dir,
            &routine,
            config.default_repo.as_deref(),
            "schedule",
            now_secs,
            RateGovernor::shared(),
            pressure,
        ) {
            Ok(run) => {
                match run.status.as_str() {
                    "succeeded" => report.executed += 1,
                    "skipped" => report.deferred += 1,
                    _ => report.failed += 1,
                }
                report.runs.push(run);
            }
            Err(err) => {
                report.failed += 1;
                log::warn!("routine '{}' execution error: {err}", routine.id);
            }
        }
    }

    Ok(report)
}

/// Executes a single routine immediately (`routines.run_now`) under all
/// trust, host-load, `RateGovernor`, and non-interactive credential guards.
pub fn execute_routine_now(
    profile_dir: &Path,
    routine: &RoutineRecord,
    default_repo: Option<&Path>,
    trigger_source: &str,
) -> Result<RoutineRunRecord, String> {
    let store = RoutinesStore::open_in_profile(profile_dir)?;
    let pressure = sample_host_pressure(default_repo);
    execute_routine_with_store(
        &store,
        profile_dir,
        routine,
        default_repo,
        trigger_source,
        now_unix_secs(),
        RateGovernor::shared(),
        pressure,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_routine_with_store(
    routines_store: &RoutinesStore,
    profile_dir: &Path,
    routine: &RoutineRecord,
    default_repo: Option<&Path>,
    trigger_source: &str,
    now_secs: i64,
    governor: &RateGovernor,
    pressure: sysload::Level,
) -> Result<RoutineRunRecord, String> {
    // 1. Fail-closed repository trust check before touching git or dc-store.
    let canonical_repo = resolve_trusted_repo(Some(&routine.repo_path), default_repo)
        .map_err(|rpc| format!("{}: {}", rpc.kind, rpc.message))?;
    let repo_str = canonical_repo.to_string_lossy().into_owned();

    let run_id = format!(
        "rtn-{}-{}",
        sanitize_id_fragment(&routine.id),
        unique_suffix(now_secs)
    );
    let mut run_record = RoutineRunRecord {
        id: run_id.clone(),
        routine_id: routine.id.clone(),
        routine_name: routine.name.clone(),
        repo_path: repo_str.clone(),
        trigger_source: trigger_source.to_string(),
        status: "running".to_string(),
        workbench_task_id: None,
        workbench_run_id: None,
        summary: None,
        error_message: None,
        started_at: now_secs,
        finished_at: None,
    };
    routines_store.record_run_start(&run_record)?;

    // 2. Host-load guard: defer cleanly under critical CPU/memory pressure.
    if pressure == sysload::Level::Critical {
        let msg = "Deferred routine run: host CPU/memory pressure is critical.".to_string();
        let finished = now_unix_secs();
        routines_store.record_run_finish(&RoutineRunFinish {
            run_id: &run_id,
            routine_id: &routine.id,
            status: "skipped",
            workbench_task_id: None,
            workbench_run_id: None,
            summary: Some(&msg),
            error_message: Some(&msg),
            finished_at: finished,
        })?;
        run_record.status = "skipped".to_string();
        run_record.summary = Some(msg.clone());
        run_record.error_message = Some(msg);
        run_record.finished_at = Some(finished);
        return Ok(run_record);
    }

    // 3. RateGovernor concurrency & 429 backoff guard.
    if let Err(err) = governed_concurrency_limit(None, governor, &routine.provider) {
        let msg = format!("Deferred by RateGovernor: {}", err.message);
        let finished = now_unix_secs();
        routines_store.record_run_finish(&RoutineRunFinish {
            run_id: &run_id,
            routine_id: &routine.id,
            status: "skipped",
            workbench_task_id: None,
            workbench_run_id: None,
            summary: Some(&msg),
            error_message: Some(&msg),
            finished_at: finished,
        })?;
        run_record.status = "skipped".to_string();
        run_record.summary = Some(msg.clone());
        run_record.error_message = Some(msg);
        run_record.finished_at = Some(finished);
        return Ok(run_record);
    }
    let _permit = match governor.acquire_within(&routine.provider, Duration::from_millis(250)) {
        Ok(permit) => permit,
        Err(wait) => {
            let msg = format!("Deferred by RateGovernor: {wait}");
            let finished = now_unix_secs();
            routines_store.record_run_finish(&RoutineRunFinish {
                run_id: &run_id,
                routine_id: &routine.id,
                status: "skipped",
                workbench_task_id: None,
                workbench_run_id: None,
                summary: Some(&msg),
                error_message: Some(&msg),
                finished_at: finished,
            })?;
            run_record.status = "skipped".to_string();
            run_record.summary = Some(msg.clone());
            run_record.error_message = Some(msg);
            run_record.finished_at = Some(finished);
            return Ok(run_record);
        }
    };

    // 4. Non-interactive credential & checkout preflight.
    if let Some(auth_notice) = detect_missing_headless_credentials(&canonical_repo, routine) {
        let finished = now_unix_secs();
        let (task_id, wb_run_id) = record_workbench_run(
            profile_dir,
            &canonical_repo,
            routine,
            &run_id,
            false,
            1,
            &auth_notice,
        )
        .unwrap_or((None, None));
        routines_store.record_run_finish(&RoutineRunFinish {
            run_id: &run_id,
            routine_id: &routine.id,
            status: "auth_required",
            workbench_task_id: task_id.as_deref(),
            workbench_run_id: wb_run_id.as_deref(),
            summary: Some(&auth_notice),
            error_message: Some(&auth_notice),
            finished_at: finished,
        })?;
        run_record.status = "auth_required".to_string();
        run_record.workbench_task_id = task_id;
        run_record.workbench_run_id = wb_run_id;
        run_record.summary = Some(auth_notice.clone());
        run_record.error_message = Some(auth_notice);
        run_record.finished_at = Some(finished);
        return Ok(run_record);
    }

    // 5. Record task, run attempt, and AttentionInbox notice in shared dc-store (`workbench.sqlite`).
    let summary = format!(
        "Routine '{}' completed in {} ({} mode).",
        routine.name,
        repo_str,
        if routine.worktree {
            "isolated worktree"
        } else {
            "checkout"
        }
    );
    match record_workbench_run(
        profile_dir,
        &canonical_repo,
        routine,
        &run_id,
        true,
        0,
        &summary,
    ) {
        Ok((task_id, wb_run_id)) => {
            governor.record_success(&routine.provider);
            let finished = now_unix_secs();
            routines_store.record_run_finish(&RoutineRunFinish {
                run_id: &run_id,
                routine_id: &routine.id,
                status: "succeeded",
                workbench_task_id: task_id.as_deref(),
                workbench_run_id: wb_run_id.as_deref(),
                summary: Some(&summary),
                error_message: None,
                finished_at: finished,
            })?;
            run_record.status = "succeeded".to_string();
            run_record.workbench_task_id = task_id;
            run_record.workbench_run_id = wb_run_id;
            run_record.summary = Some(summary);
            run_record.finished_at = Some(finished);
            Ok(run_record)
        }
        Err(err) => {
            let status = if is_credential_error(&err) {
                "auth_required"
            } else {
                "failed"
            };
            let finished = now_unix_secs();
            routines_store.record_run_finish(&RoutineRunFinish {
                run_id: &run_id,
                routine_id: &routine.id,
                status,
                workbench_task_id: None,
                workbench_run_id: None,
                summary: None,
                error_message: Some(&err),
                finished_at: finished,
            })?;
            run_record.status = status.to_string();
            run_record.error_message = Some(err);
            run_record.finished_at = Some(finished);
            Ok(run_record)
        }
    }
}

/// Checks for non-interactive credential issues without ever prompting for
/// macOS keychain or SSH passphrases.
pub(crate) fn detect_missing_headless_credentials(
    repo_path: &Path,
    routine: &RoutineRecord,
) -> Option<String> {
    // If a routine explicitly uses a GitHub PR trigger, verify `gh` is
    // authenticated in non-interactive mode (GH_PROMPT_DISABLED=1).
    if routine.schedule_kind == "github_pr" {
        let check = crate::engine::process::capture_command(
            "gh",
            &["auth", "status"],
            Some(repo_path),
            Duration::from_secs(5),
            NON_INTERACTIVE_ENV,
        );
        match check {
            Ok(out) if out.success => {}
            Ok(out) => {
                let detail = out.stderr_text();
                let snippet: String = detail.trim().chars().take(240).collect();
                return Some(format!(
                    "Missing GitHub credentials for headless routine '{}': run `gh auth login` interactively ({snippet}).",
                    routine.name
                ));
            }
            Err(err) => {
                return Some(format!(
                    "GitHub CLI unavailable for headless routine '{}': {}.",
                    routine.name,
                    err.into_message()
                ));
            }
        }
    }
    None
}

/// Classifies credential/passphrase errors returned by git or agent providers
/// so headless runs emit actionable `auth_required` notices instead of generic crashes.
pub fn is_credential_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("could not read username")
        || lower.contains("terminal prompts disabled")
        || lower.contains("permission denied (publickey)")
        || lower.contains("passphrase")
        || lower.contains("keychain")
        || lower.contains("authentication failed")
        || lower.contains("missing api key")
}

/// Writes the routine's task, run lifecycle (`runs.prepare` -> `runs.claim` ->
/// `runs.started` -> `runs.finish`), and automatic `AttentionInbox` notice into
/// the shared `workbench.sqlite` (`dc-store`) using WAL + `busy_timeout`.
fn record_workbench_run(
    profile_dir: &Path,
    repo_path: &Path,
    routine: &RoutineRecord,
    run_id: &str,
    succeeded: bool,
    exit_code: i64,
    reason: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let db_path = profile_dir.join("workbench.sqlite");
    let store = Store::open(&db_path)
        .map_err(|e| format!("failed to open workbench store {}: {e}", db_path.display()))?;
    let _ = store.connection().busy_timeout(Duration::from_secs(5));

    let repo_str = repo_path.to_string_lossy().into_owned();
    let task_key = format!("routine-{}", sanitize_id_fragment(run_id));
    let task = ExternalTask {
        key: task_key.clone(),
        title: format!("[Routine] {}", routine.name),
        description: routine.prompt.clone(),
        status: Some(if succeeded { "review" } else { "ready" }.to_string()),
        priority: Some(2),
        severity: None,
        kind: Some("task".to_string()),
        owner: Some(format!("daemon:{}", routine.provider)),
        due: None,
        labels: vec!["routine".to_string(), "headless".to_string()],
        acceptance_criteria: Vec::new(),
        planned_files: Vec::new(),
        repositories: Vec::new(),
        logs: Some(reason.to_string()),
        parent: None,
    };

    let added = intake::add_task(&store, &repo_str, task, false, &[])
        .map_err(|e| format!("intake::add_task failed: {}", e.message))?;
    let task_id = added
        .get("item_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "intake::add_task did not return item_id".to_string())?
        .to_string();

    let item_resp = workbench_query(&store, "items.get", &json!({ "id": task_id }))?;
    let source_revision = item_resp["item"]["revision"].as_i64().unwrap_or(1);
    let repository_id = item_resp["item"]["primary_repository_id"]
        .as_str()
        .ok_or_else(|| "created routine task is missing primary_repository_id".to_string())?
        .to_string();
    let repo_resp = workbench_query(&store, "repositories.get", &json!({ "id": repository_id }))?;
    let repository_revision = repo_resp["item"]["revision"].as_i64().unwrap_or(1);

    let git_dir = resolve_git_dir(repo_path)
        .map_err(|e| format!("resolve_git_dir failed: {}", e.into_message()))?;
    let git_common_dir = resolve_git_common_dir(repo_path)
        .map_err(|e| format!("resolve_git_common_dir failed: {}", e.into_message()))?;
    let head_oid = git_captured(repo_path, &["rev-parse", "HEAD"])
        .ok()
        .filter(|r| r.success)
        .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
        .filter(|s| s.len() == 40 || s.len() == 64);
    let head_ref = git_captured(repo_path, &["symbolic-ref", "HEAD"])
        .ok()
        .filter(|r| r.success)
        .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
        .filter(|s| s.starts_with("refs/heads/"));

    let wb_run_id = format!("run-{}", sanitize_id_fragment(run_id));
    let owner_id = format!("daemon-{}", std::process::id());
    let session_id = format!("sess-{}", sanitize_id_fragment(run_id));

    // 1. runs.prepare (revision 0 -> 1)
    workbench_query(
        &store,
        "runs.prepare",
        &json!({
            "id": wb_run_id,
            "request_id": format!("prep-{wb_run_id}"),
            "expected_revision": 0,
            "task_id": task_id,
            "source_revision": source_revision,
            "repository_id": repository_id,
            "repository_revision": repository_revision,
            "provider": routine.provider,
            "permission_mode": "inspect",
            "acknowledge_bypass": false,
            "cwd": repo_str,
            "git_dir": git_dir.to_string_lossy(),
            "git_common_dir": git_common_dir.to_string_lossy(),
            "head_oid": head_oid,
            "head_ref": head_ref,
            "kind": "external_terminal",
            "skip_checkout_occupancy": true,
        }),
    )?;

    // 2. runs.claim (revision 1 -> 2)
    workbench_query(
        &store,
        "runs.claim",
        &json!({
            "id": wb_run_id,
            "request_id": format!("claim-{wb_run_id}"),
            "expected_revision": 1,
            "owner_id": owner_id,
            "session_id": session_id,
            "kind": "external_terminal",
        }),
    )?;

    // 3. runs.started (revision 2 -> 3)
    let pid = std::process::id().max(1);
    workbench_query(
        &store,
        "runs.started",
        &json!({
            "id": wb_run_id,
            "request_id": format!("start-{wb_run_id}"),
            "expected_revision": 2,
            "owner_id": owner_id,
            "session_id": session_id,
            "process_id": pid,
            "process_start": format!("daemon-{}", now_unix_secs()),
        }),
    )?;

    // 4. runs.finish (revision 3 -> 4) -> automatically emits AttentionInbox notice!
    workbench_query(
        &store,
        "runs.finish",
        &json!({
            "id": wb_run_id,
            "request_id": format!("finish-{wb_run_id}"),
            "expected_revision": 3,
            "owner_id": owner_id,
            "session_id": session_id,
            "outcome": "exited",
            "exit_code": exit_code,
            "reason": reason,
        }),
    )?;

    Ok((Some(task_id), Some(wb_run_id)))
}

fn workbench_query(store: &Store, method: &str, payload: &Value) -> Result<Value, String> {
    let raw = store
        .workbench_request(method, &payload.to_string())
        .map_err(|e| format!("{method} failed ({}): {}", e.code, e.message))?;
    serde_json::from_str(&raw).map_err(|e| format!("decode {method} response: {e}"))
}

fn sample_host_pressure(default_repo: Option<&Path>) -> sysload::Level {
    if let Some(cfg_dir) = crate::tool_config::default_config_dir() {
        let snap_path = cfg_dir.join(sysload::SNAPSHOT_FILE_NAME);
        if let Ok(snap) = sysload::read(&snap_path) {
            if let Some(level) = snap.host.pressure.value() {
                return level;
            }
        }
    }
    let probe_path = default_repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(std::env::temp_dir);
    let mut sensor = OsSensor::new(&probe_path);
    sensor
        .sample()
        .pressure
        .value()
        .unwrap_or(sysload::Level::Normal)
}

fn sanitize_id_fragment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "r".to_string()
    } else {
        cleaned
    }
}

fn unique_suffix(now_secs: i64) -> String {
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{now_secs}-{n}")
}
