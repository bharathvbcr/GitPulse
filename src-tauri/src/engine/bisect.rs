//! Typed `git bisect` operations with repository mutation locking, policy write
//! gate integration, per-step timeout enforcement, and process-group
//! cancellation for automated `git bisect run`.

use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::{repo_mutation_lock, validate_oid_or_revision};
use crate::engine::process::{
    byte_tail, is_run_timeout, is_timed_out, run_observed, OutputStream, ProcessObserver,
};
use crate::engine::repo_op::{self, OperationKind, RepoOperation};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default per-step timeout for automated `git bisect run` commands.
pub const DEFAULT_BISECT_STEP_TIMEOUT_SECS: u64 = 120;
/// Minimum configurable per-step timeout (seconds).
pub const MIN_BISECT_STEP_TIMEOUT_SECS: u64 = 1;
/// Maximum configurable per-step timeout (seconds).
pub const MAX_BISECT_STEP_TIMEOUT_SECS: u64 = 3600;
/// Upper bound on automated bisect steps to prevent infinite loops.
const MAX_BISECT_RUN_STEPS: usize = 256;
/// Maximum captured stdout/stderr bytes per test step.
const MAX_STEP_OUTPUT_BYTES: usize = 64 * 1024;
/// Maximum bytes streamed in a single progress event chunk.
const MAX_EVENT_CHUNK_BYTES: usize = 4 * 1024;
/// Maximum accumulated output returned in `BisectRunOutcome`.
const MAX_TOTAL_RUN_OUTPUT_BYTES: usize = 128 * 1024;
/// Lifetime of a pre-registration cancel intent.
const STOP_INTENT_LIFETIME: Duration = Duration::from_secs(5);

/// Verdict passed to `git bisect good|bad|skip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BisectVerdict {
    Good,
    Bad,
    Skip,
}

impl BisectVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            BisectVerdict::Good => "good",
            BisectVerdict::Bad => "bad",
            BisectVerdict::Skip => "skip",
        }
    }
}

/// Result of a single bisect command (`start`, `mark`, `reset`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectOutcome {
    pub output: String,
    pub culprit_oid: Option<String>,
    pub culprit_summary: Option<String>,
    pub operation: Option<RepoOperation>,
}

/// Result of an automated `git bisect run` execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectRunOutcome {
    pub output: String,
    pub steps_run: usize,
    pub culprit_oid: Option<String>,
    pub culprit_summary: Option<String>,
    pub cancelled: bool,
    pub timed_out: bool,
    pub operation: Option<RepoOperation>,
}

/// Streaming progress payload emitted while `cmd_bisect_run` executes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectRunProgress {
    pub repo_path: String,
    pub run_id: Option<String>,
    pub step: usize,
    pub commit_oid: Option<String>,
    pub commit_summary: Option<String>,
    pub remaining_steps: Option<usize>,
    pub remaining_commits: Option<usize>,
    /// One of `"running"`, `"output"`, `"step"`, `"finished"`, `"cancelled"`, `"failed"`.
    pub status: String,
    pub verdict: Option<String>,
    pub exit_code: Option<i32>,
    pub output_chunk: String,
}

fn active_cancels() -> &'static Mutex<HashMap<PathBuf, Arc<AtomicBool>>> {
    static CANCELS: OnceLock<Mutex<HashMap<PathBuf, Arc<AtomicBool>>>> = OnceLock::new();
    CANCELS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stop_intents() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static INTENTS: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    INTENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct CancelRegistration {
    key: PathBuf,
    flag: Arc<AtomicBool>,
}

impl CancelRegistration {
    fn register(private_dir: PathBuf) -> Result<Self, CommandError> {
        let mut cancels = active_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cancels.contains_key(&private_dir) {
            return Err(
                "An automated bisect run is already in progress in this repository.".into(),
            );
        }
        let flag = Arc::new(AtomicBool::new(false));
        let mut intents = stop_intents()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(requested_at) = intents.remove(&private_dir) {
            if requested_at.elapsed() <= STOP_INTENT_LIFETIME {
                flag.store(true, Ordering::SeqCst);
            }
        }
        cancels.insert(private_dir.clone(), Arc::clone(&flag));
        Ok(Self {
            key: private_dir,
            flag,
        })
    }

    fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        let mut cancels = active_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cancels.remove(&self.key);
    }
}

/// Requests cancellation of an in-flight automated bisect run for `repo_path`.
///
/// Returns `Ok(true)` if an active run was signalled, `Ok(false)` if none was
/// registered yet (in which case a short-lived stop intent is recorded).
pub fn bisect_run_cancel(repo_path: &str) -> Result<bool, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (private, _) = crate::repository_trust::git_directories(&repo)?;
    let cancels = active_cancels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(flag) = cancels.get(&private) {
        flag.store(true, Ordering::SeqCst);
        return Ok(true);
    }
    stop_intents()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(private, Instant::now());
    Ok(false)
}

/// Parses `<oid> is the first bad commit` from `git bisect` stdout/stderr.
pub(crate) fn parse_culprit_from_output(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(prefix) = trimmed.strip_suffix(" is the first bad commit") {
            let oid = prefix.trim();
            if oid.len() >= 7 && oid.len() <= 64 && oid.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(oid.to_string());
            }
        }
    }
    None
}

fn describe_commit(repo: &Path, oid: &str) -> Option<String> {
    git_text(repo, &["log", "-1", "--format=%h %s", oid])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn combined_git_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    match (out.is_empty(), err.is_empty()) {
        (false, false) => format!("{out}\n{err}"),
        (false, true) => out,
        (true, false) => err,
        (true, true) => String::new(),
    }
}

fn run_git_bisect_step(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    let run = git_captured(repo, args)?;
    let combined = combined_git_output(&run.stdout, &run.stderr);
    if !run.success {
        let msg = if combined.is_empty() {
            format!("git {} failed (exit {})", args.join(" "), run.status_code)
        } else {
            combined
        };
        return Err(msg.into());
    }
    Ok(combined)
}

fn build_outcome(repo: &Path, output: String) -> Result<BisectOutcome, CommandError> {
    let operation = repo_op::detect(repo)?;
    let culprit_oid = parse_culprit_from_output(&output).or_else(|| {
        operation
            .as_ref()
            .and_then(|op| op.bisect.as_ref())
            .and_then(|info| info.culprit.clone())
    });
    let culprit_summary = culprit_oid
        .as_deref()
        .and_then(|oid| describe_commit(repo, oid));
    Ok(BisectOutcome {
        output,
        culprit_oid,
        culprit_summary,
        operation,
    })
}

/// Starts a `git bisect` session, optionally marking initial `bad_rev` and `good_rev`.
pub fn bisect_start_with<J, V>(
    repo_path: &str,
    bad_rev: Option<&str>,
    good_rev: Option<&str>,
    mut judge: J,
) -> Result<(V, BisectOutcome), CommandError>
where
    J: FnMut(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    if let Some(bad) = bad_rev {
        validate_oid_or_revision(bad)?;
    }
    if let Some(good) = good_rev {
        validate_oid_or_revision(good)?;
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    match (bad_rev, good_rev) {
        (Some(bad), Some(good)) => {
            let argv = ["git", "bisect", "start", bad, good];
            let verdict = judge(&argv)?;
            let output = run_git_bisect_step(&repo, &argv[1..])?;
            Ok((verdict, build_outcome(&repo, output)?))
        }
        (Some(bad), None) => {
            let start_argv = ["git", "bisect", "start"];
            let _ = judge(&start_argv)?;
            let bad_argv = ["git", "bisect", "bad", bad];
            let verdict = judge(&bad_argv)?;
            let start_out = run_git_bisect_step(&repo, &start_argv[1..])?;
            let bad_out = run_git_bisect_step(&repo, &bad_argv[1..])?;
            let combined = [start_out, bad_out]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            Ok((verdict, build_outcome(&repo, combined)?))
        }
        (None, Some(good)) => {
            let start_argv = ["git", "bisect", "start"];
            let _ = judge(&start_argv)?;
            let good_argv = ["git", "bisect", "good", good];
            let verdict = judge(&good_argv)?;
            let start_out = run_git_bisect_step(&repo, &start_argv[1..])?;
            let good_out = run_git_bisect_step(&repo, &good_argv[1..])?;
            let combined = [start_out, good_out]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            Ok((verdict, build_outcome(&repo, combined)?))
        }
        (None, None) => {
            let argv = ["git", "bisect", "start"];
            let verdict = judge(&argv)?;
            let output = run_git_bisect_step(&repo, &argv[1..])?;
            Ok((verdict, build_outcome(&repo, output)?))
        }
    }
}

/// Marks the current commit (or `rev`) as `good`, `bad`, or `skip`.
pub fn bisect_mark_with<J, V>(
    repo_path: &str,
    verdict: BisectVerdict,
    rev: Option<&str>,
    judge: J,
) -> Result<(V, BisectOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    if let Some(target) = rev {
        validate_oid_or_revision(target)?;
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut argv: Vec<&str> = vec!["git", "bisect", verdict.as_str()];
    if let Some(target) = rev {
        argv.push(target);
    }
    let policy = judge(&argv)?;
    let output = run_git_bisect_step(&repo, &argv[1..])?;
    Ok((policy, build_outcome(&repo, output)?))
}

/// Ends the active bisect session (`git bisect reset [commit]`).
pub fn bisect_reset_with<J, V>(
    repo_path: &str,
    commit: Option<&str>,
    judge: J,
) -> Result<(V, BisectOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    if let Some(target) = commit {
        validate_oid_or_revision(target)?;
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut argv: Vec<&str> = vec!["git", "bisect", "reset"];
    if let Some(target) = commit {
        argv.push(target);
    }
    let policy = judge(&argv)?;
    let output = run_git_bisect_step(&repo, &argv[1..])?;
    Ok((policy, build_outcome(&repo, output)?))
}

struct StepObserver<'a> {
    cancel_flag: Arc<AtomicBool>,
    repo_path: String,
    run_id: Option<String>,
    step: usize,
    commit_oid: Option<String>,
    commit_summary: Option<String>,
    remaining_steps: Option<usize>,
    remaining_commits: Option<usize>,
    on_progress: &'a mut dyn FnMut(BisectRunProgress),
}

impl ProcessObserver for StepObserver<'_> {
    fn cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }

    fn output(&mut self, _stream: OutputStream, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let chunk = byte_tail(bytes, MAX_EVENT_CHUNK_BYTES);
        if chunk.is_empty() {
            return;
        }
        (self.on_progress)(BisectRunProgress {
            repo_path: self.repo_path.clone(),
            run_id: self.run_id.clone(),
            step: self.step,
            commit_oid: self.commit_oid.clone(),
            commit_summary: self.commit_summary.clone(),
            remaining_steps: self.remaining_steps,
            remaining_commits: self.remaining_commits,
            status: "output".to_string(),
            verdict: None,
            exit_code: None,
            output_chunk: chunk,
        });
    }
}

fn build_shell_command(repo: &Path, command: &str) -> Command {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    };
    cmd.current_dir(repo);
    cmd
}

fn append_bounded(target: &mut String, line: &str) {
    if line.is_empty() {
        return;
    }
    if !target.is_empty() && !target.ends_with('\n') {
        target.push('\n');
    }
    target.push_str(line);
    if target.len() > MAX_TOTAL_RUN_OUTPUT_BYTES {
        let trimmed = byte_tail(target.as_bytes(), MAX_TOTAL_RUN_OUTPUT_BYTES);
        *target = trimmed;
    }
}

/// Runs an automated bisect by executing `command` at each bisect checkout with
/// a configurable per-step timeout and immediate process-group cancellation.
///
/// Mirrors `git bisect run` exit code semantics:
/// - `0` -> `git bisect good`
/// - `125` -> `git bisect skip`
/// - `1..=127` (except `125`) -> `git bisect bad`
/// - `>= 128`, signal, or per-step timeout -> stop and report failure.
#[allow(clippy::too_many_arguments)]
pub fn bisect_run_with<J, V, F>(
    repo_path: &str,
    command: &str,
    timeout_secs: Option<u64>,
    run_id: Option<String>,
    judge: J,
    mut on_progress: F,
) -> Result<(V, BisectRunOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
    F: FnMut(BisectRunProgress),
{
    let command = command.trim();
    if command.is_empty() {
        return Err("Enter a test command to run for automated bisect.".into());
    }
    let repo = validate_repo(repo_path)?;
    let (private, _) = crate::repository_trust::git_directories(&repo)?;

    let step_timeout = Duration::from_secs(
        timeout_secs
            .unwrap_or(DEFAULT_BISECT_STEP_TIMEOUT_SECS)
            .clamp(MIN_BISECT_STEP_TIMEOUT_SECS, MAX_BISECT_STEP_TIMEOUT_SECS),
    );

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let Some(initial_op) = repo_op::detect(&repo)? else {
        return Err("No git bisect session is active in this repository.".into());
    };
    if initial_op.kind != OperationKind::Bisect {
        return Err(format!(
            "Cannot run automated bisect while a {} is in progress.",
            initial_op.kind.label()
        )
        .into());
    }
    let Some(initial_bisect) = initial_op.bisect.as_ref() else {
        return Err("Bisect state could not be read.".into());
    };
    if initial_bisect.bad_ref.is_none() || initial_bisect.good_refs.is_empty() {
        return Err(
            "Mark at least one bad commit and one good commit before running an automated bisect."
                .into(),
        );
    }

    let argv = ["git", "bisect", "run", command];
    let policy = judge(&argv)?;

    let registration = CancelRegistration::register(private)?;
    let cancel_flag = registration.flag();

    let mut accumulated = String::new();
    let mut steps_run: usize = 0;

    for step in 1..=MAX_BISECT_RUN_STEPS {
        if cancel_flag.load(Ordering::SeqCst) {
            let op = repo_op::detect(&repo)?;
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid: op
                    .as_ref()
                    .and_then(|o| o.bisect.as_ref()?.current_commit.clone()),
                commit_summary: op
                    .as_ref()
                    .and_then(|o| o.bisect.as_ref()?.current_summary.clone()),
                remaining_steps: op.as_ref().and_then(|o| o.bisect.as_ref()?.remaining_steps),
                remaining_commits: op
                    .as_ref()
                    .and_then(|o| o.bisect.as_ref()?.remaining_commits),
                status: "cancelled".to_string(),
                verdict: None,
                exit_code: None,
                output_chunk: "Automated bisect cancelled.".to_string(),
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: None,
                    culprit_summary: None,
                    cancelled: true,
                    timed_out: false,
                    operation: op,
                },
            ));
        }

        let current_op = repo_op::detect(&repo)?;
        let current_bisect = current_op.as_ref().and_then(|o| o.bisect.as_ref());
        let commit_oid = current_bisect.and_then(|b| b.current_commit.clone());
        let commit_summary = current_bisect.and_then(|b| b.current_summary.clone());
        let remaining_steps = current_bisect.and_then(|b| b.remaining_steps);
        let remaining_commits = current_bisect.and_then(|b| b.remaining_commits);

        if let Some(culprit) = current_bisect.and_then(|b| b.culprit.clone()) {
            let summary = describe_commit(&repo, &culprit);
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid: Some(culprit.clone()),
                commit_summary: summary.clone(),
                remaining_steps: Some(0),
                remaining_commits: Some(0),
                status: "finished".to_string(),
                verdict: None,
                exit_code: None,
                output_chunk: format!(
                    "First bad commit: {}",
                    summary.as_deref().unwrap_or(&culprit)
                ),
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: Some(culprit),
                    culprit_summary: summary,
                    cancelled: false,
                    timed_out: false,
                    operation: current_op,
                },
            ));
        }

        on_progress(BisectRunProgress {
            repo_path: repo_path.to_string(),
            run_id: run_id.clone(),
            step,
            commit_oid: commit_oid.clone(),
            commit_summary: commit_summary.clone(),
            remaining_steps,
            remaining_commits,
            status: "running".to_string(),
            verdict: None,
            exit_code: None,
            output_chunk: format!(
                "Step {step}: testing {}...",
                commit_summary
                    .as_deref()
                    .or(commit_oid.as_deref())
                    .unwrap_or("HEAD")
            ),
        });

        let mut cmd = build_shell_command(&repo, command);
        let run_result = {
            let mut observer = StepObserver {
                cancel_flag: Arc::clone(&cancel_flag),
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid: commit_oid.clone(),
                commit_summary: commit_summary.clone(),
                remaining_steps,
                remaining_commits,
                on_progress: &mut on_progress,
            };
            run_observed(
                &mut cmd,
                "bisect run step",
                step_timeout,
                None,
                MAX_STEP_OUTPUT_BYTES,
                &mut observer,
            )
        };

        let bounded = match run_result {
            Ok(b) => b,
            Err(err) => {
                let op = repo_op::detect(&repo)?;
                let timed_out = is_run_timeout(err.message()) || is_timed_out(err.message());
                let msg = if timed_out {
                    format!(
                        "Step {step} timed out after {}s while testing {}.",
                        step_timeout.as_secs(),
                        commit_summary
                            .as_deref()
                            .or(commit_oid.as_deref())
                            .unwrap_or("HEAD")
                    )
                } else {
                    format!("Step {step} failed to run: {}", err.message())
                };
                append_bounded(&mut accumulated, &msg);
                on_progress(BisectRunProgress {
                    repo_path: repo_path.to_string(),
                    run_id: run_id.clone(),
                    step,
                    commit_oid,
                    commit_summary,
                    remaining_steps,
                    remaining_commits,
                    status: "failed".to_string(),
                    verdict: None,
                    exit_code: None,
                    output_chunk: msg,
                });
                return Ok((
                    policy,
                    BisectRunOutcome {
                        output: accumulated,
                        steps_run,
                        culprit_oid: None,
                        culprit_summary: None,
                        cancelled: false,
                        timed_out,
                        operation: op,
                    },
                ));
            }
        };

        if bounded.cancelled || cancel_flag.load(Ordering::SeqCst) {
            let op = repo_op::detect(&repo)?;
            append_bounded(&mut accumulated, &format!("Step {step}: cancelled."));
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid,
                commit_summary,
                remaining_steps,
                remaining_commits,
                status: "cancelled".to_string(),
                verdict: None,
                exit_code: None,
                output_chunk: "Automated bisect cancelled.".to_string(),
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: None,
                    culprit_summary: None,
                    cancelled: true,
                    timed_out: false,
                    operation: op,
                },
            ));
        }

        steps_run = step;
        let code = bounded.status_code;
        let verdict = if code == 0 {
            BisectVerdict::Good
        } else if code == 125 {
            BisectVerdict::Skip
        } else if (1..=127).contains(&code) {
            BisectVerdict::Bad
        } else {
            let op = repo_op::detect(&repo)?;
            let step_tail = combined_git_output(&bounded.stdout, &bounded.stderr);
            let msg = format!(
                "Step {step} exited with code {code} (bisect run aborted by exit code >= 128).{}",
                if step_tail.is_empty() {
                    String::new()
                } else {
                    format!("\n{step_tail}")
                }
            );
            append_bounded(&mut accumulated, &msg);
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid,
                commit_summary,
                remaining_steps,
                remaining_commits,
                status: "failed".to_string(),
                verdict: None,
                exit_code: Some(code),
                output_chunk: msg,
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: None,
                    culprit_summary: None,
                    cancelled: false,
                    timed_out: false,
                    operation: op,
                },
            ));
        };

        let git_out = run_git_bisect_step(&repo, &["bisect", verdict.as_str()])?;
        let line = format!(
            "Step {step}: {} -> {} (exit {code})",
            commit_summary
                .as_deref()
                .or(commit_oid.as_deref())
                .unwrap_or("HEAD"),
            verdict.as_str()
        );
        append_bounded(&mut accumulated, &line);
        if !git_out.is_empty() {
            append_bounded(&mut accumulated, &git_out);
        }

        let after_op = repo_op::detect(&repo)?;
        let after_bisect = after_op.as_ref().and_then(|o| o.bisect.as_ref());
        let culprit_oid = parse_culprit_from_output(&git_out)
            .or_else(|| after_bisect.and_then(|b| b.culprit.clone()));

        if let Some(culprit) = culprit_oid {
            let summary = describe_commit(&repo, &culprit);
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid: Some(culprit.clone()),
                commit_summary: summary.clone(),
                remaining_steps: Some(0),
                remaining_commits: Some(0),
                status: "finished".to_string(),
                verdict: Some(verdict.as_str().to_string()),
                exit_code: Some(code),
                output_chunk: git_out,
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: Some(culprit),
                    culprit_summary: summary,
                    cancelled: false,
                    timed_out: false,
                    operation: after_op,
                },
            ));
        }

        if git_out.contains("There are only 'skip'ped commits left to test") {
            on_progress(BisectRunProgress {
                repo_path: repo_path.to_string(),
                run_id: run_id.clone(),
                step,
                commit_oid,
                commit_summary,
                remaining_steps: Some(0),
                remaining_commits: Some(0),
                status: "finished".to_string(),
                verdict: Some(verdict.as_str().to_string()),
                exit_code: Some(code),
                output_chunk: git_out,
            });
            return Ok((
                policy,
                BisectRunOutcome {
                    output: accumulated,
                    steps_run,
                    culprit_oid: None,
                    culprit_summary: None,
                    cancelled: false,
                    timed_out: false,
                    operation: after_op,
                },
            ));
        }

        on_progress(BisectRunProgress {
            repo_path: repo_path.to_string(),
            run_id: run_id.clone(),
            step,
            commit_oid: after_bisect.and_then(|b| b.current_commit.clone()),
            commit_summary: after_bisect.and_then(|b| b.current_summary.clone()),
            remaining_steps: after_bisect.and_then(|b| b.remaining_steps),
            remaining_commits: after_bisect.and_then(|b| b.remaining_commits),
            status: "step".to_string(),
            verdict: Some(verdict.as_str().to_string()),
            exit_code: Some(code),
            output_chunk: line,
        });
    }

    Err(format!(
        "Automated bisect stopped after reaching the {MAX_BISECT_RUN_STEPS}-step safety cap."
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_linear_repo(count: usize, broken_from: usize) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        let mut oids = Vec::with_capacity(count);
        for i in 0..count {
            let content = if i >= broken_from { "bad\n" } else { "good\n" };
            std::fs::write(repo.join("state.txt"), content).unwrap();
            std::fs::write(repo.join("step.txt"), format!("{i}\n")).unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", &format!("commit {i}")]);
            let oid = git_text(repo, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            oids.push(oid);
        }
        crate::test_support::trust_repo(repo);
        (dir, oids)
    }

    #[test]
    fn manual_bisect_start_mark_and_reset_updates_repo_op() {
        let (dir, oids) = init_linear_repo(8, 5);
        let path = dir.path().to_str().unwrap();

        let mut judged: Vec<Vec<String>> = Vec::new();
        let (_, started) =
            bisect_start_with(path, Some(oids.last().unwrap()), Some(&oids[0]), |argv| {
                judged.push(argv.iter().map(|s| s.to_string()).collect());
                Ok(())
            })
            .unwrap();

        assert_eq!(
            judged,
            vec![vec![
                "git",
                "bisect",
                "start",
                oids.last().unwrap(),
                &oids[0]
            ]]
        );
        let op = started.operation.expect("bisect should be active");
        assert_eq!(op.kind, OperationKind::Bisect);
        assert_eq!(op.head_ref.as_deref(), Some("main"));
        assert!(op.current_step.is_some());
        assert!(op.total_steps.is_some());
        let bisect = op.bisect.expect("bisect details should be populated");
        assert_eq!(
            bisect.bad_ref.as_deref(),
            Some(oids.last().unwrap().as_str())
        );
        assert_eq!(bisect.good_refs, vec![oids[0].clone()]);
        assert!(bisect.remaining_commits.unwrap() > 0);
        assert!(bisect.remaining_steps.unwrap() > 0);

        // Step manually until culprit is found.
        let mut culprit = None;
        for _ in 0..10 {
            let content = std::fs::read_to_string(dir.path().join("state.txt")).unwrap();
            let verdict = if content.trim() == "good" {
                BisectVerdict::Good
            } else {
                BisectVerdict::Bad
            };
            let (_, res) = bisect_mark_with(path, verdict, None, |_| Ok(())).unwrap();
            if let Some(found) = res.culprit_oid {
                culprit = Some(found);
                break;
            }
        }
        assert_eq!(culprit.as_deref(), Some(oids[5].as_str()));

        let (_, reset_res) = bisect_reset_with(path, None, |_| Ok(())).unwrap();
        assert!(reset_res.operation.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn automated_bisect_run_finds_culprit_and_streams_progress() {
        let (dir, oids) = init_linear_repo(8, 4);
        let path = dir.path().to_str().unwrap();

        bisect_start_with(path, Some(oids.last().unwrap()), Some(&oids[0]), |_| Ok(())).unwrap();

        let mut events = Vec::new();
        let (_, run_res) = bisect_run_with(
            path,
            "grep -q '^good$' state.txt",
            Some(30),
            Some("run-1".to_string()),
            |argv| {
                assert_eq!(argv[0], "git");
                assert_eq!(argv[1], "bisect");
                assert_eq!(argv[2], "run");
                Ok(())
            },
            |ev| events.push(ev),
        )
        .unwrap();

        assert!(!run_res.cancelled);
        assert!(!run_res.timed_out);
        assert_eq!(run_res.culprit_oid.as_deref(), Some(oids[4].as_str()));
        assert!(run_res.steps_run >= 1);
        assert!(events.iter().any(|e| e.status == "running"));
        assert!(events.iter().any(|e| e.status == "finished"));

        bisect_reset_with(path, None, |_| Ok(())).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn automated_bisect_run_enforces_per_step_timeout() {
        let (dir, oids) = init_linear_repo(4, 2);
        let path = dir.path().to_str().unwrap();
        bisect_start_with(path, Some(oids.last().unwrap()), Some(&oids[0]), |_| Ok(())).unwrap();

        let (_, run_res) =
            bisect_run_with(path, "sleep 10", Some(1), None, |_| Ok(()), |_| {}).unwrap();

        assert!(run_res.timed_out);
        assert!(!run_res.cancelled);
        assert!(run_res.culprit_oid.is_none());

        bisect_reset_with(path, None, |_| Ok(())).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn automated_bisect_run_supports_cancellation() {
        let (dir, oids) = init_linear_repo(4, 2);
        let path = dir.path().to_str().unwrap();
        bisect_start_with(path, Some(oids.last().unwrap()), Some(&oids[0]), |_| Ok(())).unwrap();

        let cancel_path = path.to_string();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let _ = bisect_run_cancel(&cancel_path);
        });

        let (_, run_res) =
            bisect_run_with(path, "sleep 10", Some(30), None, |_| Ok(()), |_| {}).unwrap();

        handle.join().unwrap();
        assert!(run_res.cancelled);
        assert!(!run_res.timed_out);
        assert!(run_res.culprit_oid.is_none());

        bisect_reset_with(path, None, |_| Ok(())).unwrap();
    }
}
