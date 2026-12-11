//! Allowlist-gated, fixed-argv managed PTY sessions for coverage commands.
//!
//! Coverage commands used to run through one-shot captured subprocesses
//! (`cmd_manvi_run_action` -> `run_captured`) that blocked for up to 15 minutes
//! with no Stop control, no live ANSI progress stream, and discarded timeout
//! logs. This module runs validated coverage commands inside Waylode's managed
//! PTY host, enforces the 900-second deadline with clean process-group teardown,
//! and finalizes a [`TerminalRunResult`] from the session's bounded output
//! buffer on completion, cancellation, or timeout.

use super::{
    attach_session, guard_command, is_git_program, judged_argv, kill_session, session_transcript,
    spawn_at_with_isolation_tagged, validate_argv_bounds, validate_manvi_action,
    validate_manvi_paths, validate_repo, CoveragePtyStarted, KillOrigin, ManviActionKind,
    OutputSink, Place, SessionEvents, SessionObserver, TerminalExitPayload, TerminalRunResult,
    TerminalSessions, TerminalSpawned, TranscriptRead, MAX_RUN_TIMEOUT, MIN_RUN_TIMEOUT,
    TERMINAL_TAIL_CAP_BYTES,
};
use crate::harness::PolicyVerdict;
use crate::ipc_error::CommandError;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Logical launcher tag recorded on `TerminalListing::launcher` for coverage PTY sessions.
pub const COVERAGE_LAUNCHER: &str = "coverage";

/// Default host-enforced deadline for a managed coverage PTY session (15 minutes).
const DEFAULT_COVERAGE_TIMEOUT: Duration = Duration::from_secs(900);

/// Maximum completed coverage run summaries retained for idempotent finish/stop reads.
const MAX_COMPLETED_RUNS: usize = 32;

/// How long `stop_coverage_session` / `finish_coverage_session` wait for the
/// reader thread to deliver the exit payload before finalizing with what is known.
const EXIT_SETTLE_WAIT: Duration = Duration::from_secs(3);

/// How long we poll an unsettled host transcript before taking what has flushed.
const TRANSCRIPT_SETTLE_WAIT: Duration = Duration::from_millis(150);
const TRANSCRIPT_SETTLE_STEP: Duration = Duration::from_millis(25);

static COVERAGE_RUN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_coverage_run_id() -> String {
    let seq = COVERAGE_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("cov-{}-{seq:x}", std::process::id())
}

/// Bounded in-memory tail of a coverage PTY's output, used as fallback when
/// `gitpulse-ptyd` transcripts are unavailable (non-Unix) or not yet populated.
struct CoverageOutputTail {
    bytes: VecDeque<u8>,
    cap: usize,
    truncated: bool,
}

impl CoverageOutputTail {
    fn new(cap: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            cap,
            truncated: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.cap == 0 || chunk.is_empty() {
            return;
        }
        if chunk.len() >= self.cap {
            self.bytes.clear();
            let start = chunk.len() - self.cap;
            self.bytes.extend(&chunk[start..]);
            self.truncated = true;
            return;
        }
        let overflow = self
            .bytes
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(self.cap);
        if overflow > 0 {
            self.bytes.drain(..overflow);
            self.truncated = true;
        }
        self.bytes.extend(chunk);
    }

    fn snapshot(&self) -> (String, bool) {
        let raw: Vec<u8> = self.bytes.iter().copied().collect();
        (String::from_utf8_lossy(&raw).into_owned(), self.truncated)
    }
}

struct CoverageRunEntry {
    session_id: String,
    run_id: String,
    command: String,
    gated: bool,
    policy: Option<PolicyVerdict>,
    started_at: Instant,
    timed_out: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    exit: Arc<Mutex<Option<TerminalExitPayload>>>,
    fallback_output: Arc<Mutex<CoverageOutputTail>>,
}

/// Tracks active and recently completed coverage PTY runs on [`TerminalSessions`].
#[derive(Default)]
pub(crate) struct CoverageRunRegistry {
    active: Mutex<HashMap<String, Arc<CoverageRunEntry>>>,
    completed: Mutex<VecDeque<(String, TerminalRunResult)>>,
}

impl CoverageRunRegistry {
    fn insert(&self, entry: Arc<CoverageRunEntry>) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entry.session_id.clone(), entry);
    }

    fn get(&self, session_id: &str) -> Option<Arc<CoverageRunEntry>> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    fn take(&self, session_id: &str) -> Option<Arc<CoverageRunEntry>> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id)
    }

    fn record_completed(&self, session_id: String, result: TerminalRunResult) {
        let mut completed = self
            .completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        completed.retain(|(id, _)| id != &session_id);
        if completed.len() >= MAX_COMPLETED_RUNS {
            completed.pop_front();
        }
        completed.push_back((session_id, result));
    }

    fn get_completed(&self, session_id: &str) -> Option<TerminalRunResult> {
        self.completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(id, _)| id == session_id)
            .map(|(_, res)| res.clone())
    }
}

struct CoverageSessionObserver {
    run_id: String,
    done: Arc<(Mutex<bool>, Condvar)>,
    exit: Arc<Mutex<Option<TerminalExitPayload>>>,
}

impl SessionObserver for CoverageSessionObserver {
    fn run_id(&self) -> &str {
        &self.run_id
    }

    fn before_spawn(&self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn started(
        &self,
        _session_id: &str,
        _process: Result<(u32, String), String>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn spawn_failed(&self, _session_id: &str, _reason: &str) {
        let (lock, cv) = &*self.done;
        let mut finished = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *finished = true;
        cv.notify_all();
    }

    fn finished(&self, payload: &TerminalExitPayload) {
        {
            let mut slot = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(payload.clone());
        }
        let (lock, cv) = &*self.done;
        let mut finished = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *finished = true;
        cv.notify_all();
    }
}

/// Validates and MANVI-gates a coverage command before any PTY is opened.
///
/// Mirrors `run_manvi_action` + `run_terminal_inner` (`validate_manvi_action`,
/// `validate_argv_bounds`, `validate_repo`, `validate_manvi_paths`, and
/// `guard_command`) so coverage commands can never bypass the allowlist or
/// command gate and never pass through shell interpolation.
fn validate_and_gate_coverage_action(
    repo_path: &str,
    args: &[String],
    action_kind: ManviActionKind,
) -> Result<(String, Option<PolicyVerdict>), CommandError> {
    if !matches!(
        action_kind,
        ManviActionKind::Coverage | ManviActionKind::CoverageGenerator
    ) {
        return Err(CommandError::plain(
            "Managed coverage PTY sessions only accept coverage or coverage_generator actions.",
        ));
    }
    if args.is_empty() {
        return Err("No command provided".into());
    }
    validate_manvi_action(args, action_kind)?;
    validate_argv_bounds(args)?;
    let repo = validate_repo(repo_path)?;
    validate_manvi_paths(&repo, args, action_kind)?;
    let program = &args[0];
    if program.trim().is_empty() {
        return Err("Invalid program name".into());
    }

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let command_rendered = crate::harness::render_command(&arg_refs);
    let is_git = is_git_program(program);
    let verdict = guard_command(repo_path, &judged_argv(&arg_refs, is_git))?;
    Ok((command_rendered, Some(verdict)))
}

/// Spawns an allowlist-gated, fixed-argv coverage command inside a managed PTY
/// session tagged with `launcher: "coverage"` and a `run_id`, enforcing the
/// requested timeout (default 900s) inside the managed PTY host.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "gui")]
pub fn spawn_coverage_session<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    args: &[String],
    action_kind: ManviActionKind,
    rows: u16,
    cols: u16,
    timeout_secs: Option<u64>,
    output: OutputSink,
) -> Result<CoveragePtyStarted, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(super::AppEvents::new(
        app,
        state.incidents.clone(),
        state.session_ledger.clone(),
    ));
    spawn_coverage_session_with_events(
        state,
        repo_path,
        args,
        action_kind,
        rows,
        cols,
        timeout_secs,
        output,
        events,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_coverage_session_with_events(
    state: &TerminalSessions,
    repo_path: &str,
    args: &[String],
    action_kind: ManviActionKind,
    rows: u16,
    cols: u16,
    timeout_secs: Option<u64>,
    output: OutputSink,
    events: Arc<dyn SessionEvents>,
) -> Result<CoveragePtyStarted, CommandError> {
    let (command_rendered, policy_verdict) =
        validate_and_gate_coverage_action(repo_path, args, action_kind)?;
    let timeout = timeout_secs
        .map(|s| Duration::from_secs(s).clamp(MIN_RUN_TIMEOUT, MAX_RUN_TIMEOUT))
        .unwrap_or(DEFAULT_COVERAGE_TIMEOUT);
    let run_id = next_coverage_run_id();
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let exit: Arc<Mutex<Option<TerminalExitPayload>>> = Arc::new(Mutex::new(None));
    let fallback_output = Arc::new(Mutex::new(CoverageOutputTail::new(TERMINAL_TAIL_CAP_BYTES)));
    let timed_out = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));

    let tap_buf = fallback_output.clone();
    let teed_output = output.tee(Arc::new(move |bytes| {
        tap_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(bytes);
    }));

    let observer: Arc<dyn SessionObserver> = Arc::new(CoverageSessionObserver {
        run_id: run_id.clone(),
        done: done.clone(),
        exit: exit.clone(),
    });

    let program = args[0].clone();
    let child_args = args[1..].to_vec();
    let started_at = Instant::now();

    let spawned = spawn_at_with_isolation_tagged(
        state,
        Place::Repo {
            repo_path: repo_path.to_owned(),
            start_dir: None,
        },
        rows,
        cols,
        Some(program),
        Some(child_args),
        None,
        teed_output,
        events,
        Some(observer),
        None,
        super::session_ledger::SpawnHints::default(),
        None,
        Some((COVERAGE_LAUNCHER.to_owned(), Some(command_rendered.clone()))),
    )?;

    let entry = Arc::new(CoverageRunEntry {
        session_id: spawned.id.clone(),
        run_id: run_id.clone(),
        command: command_rendered.clone(),
        gated: true,
        policy: policy_verdict.clone(),
        started_at,
        timed_out: timed_out.clone(),
        cancelled,
        done: done.clone(),
        exit,
        fallback_output,
    });
    state.coverage_runs.insert(entry);

    // Supervised deadline watchdog: wakes immediately when the session exits or
    // is stopped; if the deadline expires, marks `timed_out = true` and kills
    // the PTY process group cleanly while preserving its bounded output buffer.
    let watchdog_state = state.clone();
    let watchdog_session_id = spawned.id.clone();
    let watchdog_done = done;
    let watchdog_timed_out = timed_out;
    let _ = crate::supervisor::spawn_one_of_many(
        format!("coverage-deadline-{}", spawned.id),
        "coverage PTY deadline watchdog",
        move || {
            let (lock, cv) = &*watchdog_done;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let (finished, _) = cv
                .wait_timeout_while(guard, timeout, |is_done| !*is_done)
                .unwrap_or_else(PoisonError::into_inner);
            if *finished {
                return;
            }
            drop(finished);
            watchdog_timed_out.store(true, Ordering::SeqCst);
            if let Err(err) = kill_session(
                &watchdog_state,
                &watchdog_session_id,
                KillOrigin::Unspecified,
            ) {
                log::warn!(
                    target: "terminal",
                    "coverage PTY deadline kill reported error: {err}"
                );
            }
        },
    );

    Ok(CoveragePtyStarted {
        id: spawned.id,
        run_id,
        shell: spawned.shell,
        cwd: spawned.cwd,
        command: command_rendered,
        gated: true,
        policy: policy_verdict,
    })
}

/// Attaches a live coverage PTY session to a new `OutputSink::channel`,
/// replaying its bounded output ring buffer.
pub fn attach_coverage_session(
    state: &TerminalSessions,
    session_id: &str,
    rows: u16,
    cols: u16,
    output: OutputSink,
) -> Result<TerminalSpawned, String> {
    if state.coverage_runs.get(session_id).is_none() {
        return Err(format!(
            "Coverage PTY session '{session_id}' is not active."
        ));
    }
    attach_session(state, session_id, rows, cols, output)
}

/// Stops an active coverage PTY session, terminating and reaping its process
/// group through Waylode's managed PTY teardown path, and returns a finalized
/// [`TerminalRunResult`] preserving the bounded output tail.
pub fn stop_coverage_session(
    state: &TerminalSessions,
    session_id: &str,
) -> Result<TerminalRunResult, String> {
    if let Some(entry) = state.coverage_runs.take(session_id) {
        entry.cancelled.store(true, Ordering::SeqCst);
        let _ = kill_session(state, session_id, KillOrigin::Unspecified);
        let result = finalize_entry(state, &entry, EXIT_SETTLE_WAIT);
        state
            .coverage_runs
            .record_completed(session_id.to_owned(), result.clone());
        return Ok(result);
    }
    if let Some(cached) = state.coverage_runs.get_completed(session_id) {
        return Ok(cached);
    }
    Err(format!(
        "Coverage PTY session '{session_id}' was not found."
    ))
}

/// Finalizes a coverage PTY session after completion, cancellation, or timeout
/// and returns its [`TerminalRunResult`] built from the bounded output buffer.
pub fn finish_coverage_session(
    state: &TerminalSessions,
    session_id: &str,
) -> Result<TerminalRunResult, String> {
    if let Some(entry) = state.coverage_runs.take(session_id) {
        let result = finalize_entry(state, &entry, EXIT_SETTLE_WAIT);
        state
            .coverage_runs
            .record_completed(session_id.to_owned(), result.clone());
        return Ok(result);
    }
    if let Some(cached) = state.coverage_runs.get_completed(session_id) {
        return Ok(cached);
    }
    Err(format!(
        "Coverage PTY session '{session_id}' was not found."
    ))
}

fn read_bounded_output(
    state: &TerminalSessions,
    entry: &CoverageRunEntry,
) -> (String, bool, Option<String>) {
    // Prefer the managed host's durable transcript (which continues capturing
    // even if the embedded view detached or handed the session off to Console).
    let deadline = Instant::now() + TRANSCRIPT_SETTLE_WAIT;
    while let Ok(TranscriptRead::Found(tail)) = session_transcript(
        state,
        &entry.session_id,
        TERMINAL_TAIL_CAP_BYTES,
        false,
        Some(&entry.run_id),
    ) {
        if !tail.settled && Instant::now() < deadline {
            std::thread::sleep(TRANSCRIPT_SETTLE_STEP);
            continue;
        }
        if let Ok(decoded) = BASE64_STANDARD.decode(&tail.data_b64) {
            let text = String::from_utf8_lossy(&decoded).into_owned();
            let reason = if tail.truncated {
                Some("Output exceeded the bounded PTY tail cap.".to_owned())
            } else {
                None
            };
            if !text.is_empty() || tail.settled {
                return (text, tail.truncated, reason);
            }
        }
        break;
    }

    // Fallback: bounded in-memory ring tee'd from the session's OutputSink.
    let (text, truncated) = entry
        .fallback_output
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot();
    let reason = truncated.then(|| "Output exceeded the bounded PTY tail cap.".to_owned());
    (text, truncated, reason)
}

fn finalize_entry(
    state: &TerminalSessions,
    entry: &CoverageRunEntry,
    wait_budget: Duration,
) -> TerminalRunResult {
    // Wait briefly for the reader thread to deliver `finished(payload)`.
    {
        let (lock, cv) = &*entry.done;
        let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = cv
            .wait_timeout_while(guard, wait_budget, |is_done| !*is_done)
            .unwrap_or_else(PoisonError::into_inner);
    }

    let exit_payload = entry
        .exit
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let timed_out = entry.timed_out.load(Ordering::Acquire);
    let cancelled = entry.cancelled.load(Ordering::Acquire);
    let duration_ms = u64::try_from(entry.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (stdout_tail, truncated, truncation_reason) = read_bounded_output(state, entry);

    let exit_code = if timed_out || cancelled {
        None
    } else {
        exit_payload.as_ref().and_then(|p| p.exit_code)
    };

    TerminalRunResult {
        command: entry.command.clone(),
        gated: entry.gated,
        policy: entry.policy.clone(),
        timed_out,
        exit_code,
        stdout_tail,
        stderr_tail: String::new(),
        truncated,
        truncation_reason,
        duration_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{list_sessions, SessionEnded, SessionEvents};
    use std::path::PathBuf;
    use std::process::Command;

    struct TestEvents {
        exits: Arc<Mutex<Vec<TerminalExitPayload>>>,
        exit_cv: Arc<(Mutex<bool>, Condvar)>,
    }

    impl TestEvents {
        fn new() -> Self {
            Self {
                exits: Arc::new(Mutex::new(Vec::new())),
                exit_cv: Arc::new((Mutex::new(false), Condvar::new())),
            }
        }

        fn wait_exit(&self, budget: Duration) -> Option<TerminalExitPayload> {
            let (lock, cv) = &*self.exit_cv;
            let guard = lock.lock().unwrap();
            let _ = cv.wait_timeout_while(guard, budget, |seen| !*seen).unwrap();
            self.exits.lock().unwrap().last().cloned()
        }
    }

    impl SessionEvents for TestEvents {
        fn loss(&self, _payload: super::super::TerminalLossPayload) {}
        fn notice(&self, _notice: crate::alerts::Notice) {}
        fn scan_drops(&self, _dropped: u64) {}
        fn exit(&self, ended: SessionEnded) {
            self.exits.lock().unwrap().push(ended.payload);
            let (lock, cv) = &*self.exit_cv;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        fn session_recorded(&self) {}
    }

    fn init_temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .status()
            .expect("git init");
        assert!(status.success(), "git init failed");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
  "name": "coverage-pty-test",
  "version": "1.0.0",
  "scripts": {
    "test": "node -e \"console.log('\\x1b[32mCOVERAGE_PTY_PASS\\x1b[0m')\"",
    "test:hang": "node -e \"console.log('COVERAGE_HANG_MARKER'); setTimeout(() => {}, 30000)\""
  }
}"#,
        )
        .expect("write package.json");
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn repo_str(dir: &tempfile::TempDir) -> String {
        PathBuf::from(dir.path())
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf())
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn coverage_pty_rejects_disallowed_shell_and_health_kind() {
        let dir = init_temp_git_repo();
        let repo = repo_str(&dir);
        let state = TerminalSessions::default();
        let events: Arc<dyn SessionEvents> = Arc::new(TestEvents::new());
        let sink = OutputSink::from_fn(|_, _| Ok(()));

        let shell_err = spawn_coverage_session_with_events(
            &state,
            &repo,
            &["sh".into(), "-c".into(), "echo pwned".into()],
            ManviActionKind::CoverageGenerator,
            24,
            80,
            Some(5),
            sink.clone(),
            events.clone(),
        )
        .expect_err("shell command must be refused by MANVI allowlist");
        assert!(
            shell_err.message().contains("allowlist") || shell_err.message().contains("refused"),
            "unexpected error: {}",
            shell_err.message()
        );

        let health_err = spawn_coverage_session_with_events(
            &state,
            &repo,
            &["npm".into(), "run".into(), "test".into()],
            ManviActionKind::Health,
            24,
            80,
            Some(5),
            sink,
            events,
        )
        .expect_err("Health kind must be rejected by coverage PTY path");
        assert!(
            health_err.message().contains("coverage"),
            "unexpected error: {}",
            health_err.message()
        );
    }

    #[test]
    fn coverage_pty_runs_allowlisted_command_and_captures_ansi_output() {
        let dir = init_temp_git_repo();
        let repo = repo_str(&dir);
        let state = TerminalSessions::default();
        let test_events = Arc::new(TestEvents::new());
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let captured_sink = captured.clone();
        let sink = OutputSink::from_fn(move |_, chunk| {
            if let Some(bytes) = chunk {
                captured_sink.lock().unwrap().extend_from_slice(bytes);
            }
            Ok(())
        });

        let started = spawn_coverage_session_with_events(
            &state,
            &repo,
            &["npm".into(), "run".into(), "test".into()],
            ManviActionKind::CoverageGenerator,
            24,
            80,
            Some(30),
            sink,
            test_events.clone(),
        )
        .expect("spawn allowlisted coverage command");

        assert!(started.run_id.starts_with("cov-"));
        assert!(started.gated);

        let exit = test_events
            .wait_exit(Duration::from_secs(15))
            .expect("expected exit event");
        assert_eq!(exit.id, started.id);
        assert_eq!(exit.exit_code, Some(0));
        assert!(!exit.ended_by_gitpulse);

        let result = finish_coverage_session(&state, &started.id).expect("finish coverage session");
        assert!(!result.timed_out);
        assert_eq!(result.exit_code, Some(0));
        assert!(
            result.stdout_tail.contains("COVERAGE_PTY_PASS"),
            "expected output tail to contain marker, got: {:?}",
            result.stdout_tail
        );
        let live_stream = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert!(
            live_stream.contains("COVERAGE_PTY_PASS"),
            "expected live stream to contain marker, got: {live_stream:?}"
        );
    }

    #[test]
    fn coverage_pty_stop_terminates_reaps_and_preserves_output() {
        let dir = init_temp_git_repo();
        let repo = repo_str(&dir);
        let state = TerminalSessions::default();
        let test_events = Arc::new(TestEvents::new());
        let saw_marker = Arc::new((Mutex::new(false), Condvar::new()));
        let marker_sink = saw_marker.clone();
        let sink = OutputSink::from_fn(move |_, chunk| {
            if let Some(bytes) = chunk {
                if String::from_utf8_lossy(bytes).contains("COVERAGE_HANG_MARKER") {
                    let (lock, cv) = &*marker_sink;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
            }
            Ok(())
        });

        let started = spawn_coverage_session_with_events(
            &state,
            &repo,
            &["npm".into(), "run".into(), "test:hang".into()],
            ManviActionKind::CoverageGenerator,
            24,
            80,
            Some(60),
            sink,
            test_events.clone(),
        )
        .expect("spawn hanging coverage command");

        // Verify launcher tag and run_id are surfaced on TerminalListing while running.
        let listings = list_sessions(&state).expect("list sessions");
        let listing = listings
            .iter()
            .find(|item| item.id == started.id)
            .expect("coverage session should appear in TerminalListing");
        assert_eq!(listing.launcher.as_deref(), Some(COVERAGE_LAUNCHER));
        assert_eq!(listing.run_id.as_deref(), Some(started.run_id.as_str()));

        // Wait until the child has printed its marker before stopping it.
        {
            let (lock, cv) = &*saw_marker;
            let guard = lock.lock().unwrap();
            let (seen, _) = cv
                .wait_timeout_while(guard, Duration::from_secs(10), |s| !*s)
                .unwrap();
            assert!(*seen, "child never printed COVERAGE_HANG_MARKER");
        }

        let result = stop_coverage_session(&state, &started.id).expect("stop coverage session");
        assert!(!result.timed_out);
        assert_eq!(result.exit_code, None);
        assert!(
            result.stdout_tail.contains("COVERAGE_HANG_MARKER"),
            "expected preserved tail after stop, got: {:?}",
            result.stdout_tail
        );

        let exit = test_events
            .wait_exit(Duration::from_secs(5))
            .expect("expected exit event after stop");
        assert!(exit.ended_by_gitpulse, "expected ended_by_gitpulse=true");
        assert!(exit.reaped, "expected reaped=true");
    }

    #[test]
    fn coverage_pty_timeout_kills_and_preserves_bounded_output() {
        let dir = init_temp_git_repo();
        let repo = repo_str(&dir);
        let state = TerminalSessions::default();
        let test_events = Arc::new(TestEvents::new());
        let sink = OutputSink::from_fn(|_, _| Ok(()));

        let started = spawn_coverage_session_with_events(
            &state,
            &repo,
            &["npm".into(), "run".into(), "test:hang".into()],
            ManviActionKind::CoverageGenerator,
            24,
            80,
            Some(2),
            sink,
            test_events.clone(),
        )
        .expect("spawn hanging coverage command with 2s timeout");

        let exit = test_events
            .wait_exit(Duration::from_secs(12))
            .expect("expected timeout exit event");
        assert!(exit.ended_by_gitpulse);
        assert!(exit.reaped);

        let result = finish_coverage_session(&state, &started.id).expect("finish timed-out run");
        assert!(result.timed_out, "expected timed_out=true");
        assert_eq!(result.exit_code, None);
        assert!(
            result.stdout_tail.contains("COVERAGE_HANG_MARKER"),
            "expected timeout result to preserve output tail, got: {:?}",
            result.stdout_tail
        );
    }
}
