//! Locked, policy-gated `git bisect` operations: start, mark, automated run
//! with live output streaming, atomic `BISECT_LOG` replay / undo, and reset.
//!
//! Every mutation takes [`repo_mutation_lock`] and invokes the policy write
//! gate (`judge`) **under the lock** with the exact argv that will execute,
//! closing any plan-vs-execute gap.

use crate::engine::git_cli::{git_command, git_text, validate_repo};
use crate::engine::git_writer::{repo_mutation_lock, validate_oid_or_revision};
use crate::engine::process::{run_observed, OutputStream, ProcessObserver, MAX_OUTPUT_BYTES};
use crate::engine::repo_op::{detect, OperationKind, RepoOperation};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Maximum timeout for an automated `git bisect run` session.
const BISECT_RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Cap on retained output lines per bisect step so verbose test suites cannot
/// exhaust renderer or backend memory.
pub const MAX_RUN_LINES_PER_STEP: usize = 500;

/// Verdict recorded for a commit during `git bisect`.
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

/// Outcome of a mutating bisect command (`start`, `mark`, `replay`, `reset`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectCommandOutcome {
    pub output: String,
    pub operation: Option<RepoOperation>,
}

/// Outcome of an automated `git bisect run` execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectRunOutcome {
    pub output: String,
    pub exit_code: i32,
    pub operation: Option<RepoOperation>,
    pub truncated_lines: usize,
}

/// Live output line emitted over Tauri events while `git bisect run` executes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectRunOutputEvent {
    pub run_id: Option<String>,
    pub repo_path: String,
    pub stream: String,
    pub line: String,
    pub step_index: usize,
    pub commit_oid: Option<String>,
}

/// Starts a `git bisect` session, optionally seeding bad and good refs.
pub fn start_with<J, V>(
    repo_path: &str,
    bad_ref: Option<&str>,
    good_refs: &[String],
    judge: J,
) -> Result<(V, BisectCommandOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let bad = bad_ref.map(str::trim).filter(|s| !s.is_empty());
    if let Some(rev) = bad {
        validate_oid_or_revision(rev)?;
    }
    let goods: Vec<&str> = good_refs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    for rev in &goods {
        validate_oid_or_revision(rev)?;
    }
    if !goods.is_empty() && bad.is_none() {
        return Err("Specify a bad ref when providing good refs to start bisect.".into());
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut argv: Vec<&str> = vec!["git", "bisect", "start"];
    if let Some(bad_rev) = bad {
        argv.push(bad_rev);
        for good_rev in &goods {
            argv.push(good_rev);
        }
    }

    let verdict = judge(&argv)?;
    let output = git_text(&repo, &argv[1..])?;
    let operation = detect(&repo)?;
    Ok((verdict, BisectCommandOutcome { output, operation }))
}

/// Marks the current commit (or an explicit revision) as `good`, `bad`, or `skip`.
pub fn mark_with<J, V>(
    repo_path: &str,
    verdict_kind: BisectVerdict,
    rev: Option<&str>,
    judge: J,
) -> Result<(V, BisectCommandOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let target = rev.map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = target {
        validate_oid_or_revision(r)?;
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let Some(op) = detect(&repo)? else {
        return Err("No bisect session is in progress in this repository.".into());
    };
    if op.kind != OperationKind::Bisect {
        return Err(format!(
            "Cannot mark bisect verdict while a {} is in progress.",
            op.kind.label()
        )
        .into());
    }

    let mut argv = vec!["git", "bisect", verdict_kind.as_str()];
    if let Some(r) = target {
        argv.push(r);
    }

    let verdict = judge(&argv)?;
    let output = git_text(&repo, &argv[1..])?;
    let operation = detect(&repo)?;
    Ok((verdict, BisectCommandOutcome { output, operation }))
}

/// Ends the active bisect session and restores the original checkout (or `commit`).
pub fn reset_with<J, V>(
    repo_path: &str,
    commit: Option<&str>,
    judge: J,
) -> Result<(V, BisectCommandOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let target = commit.map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = target {
        validate_oid_or_revision(r)?;
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut argv = vec!["git", "bisect", "reset"];
    if let Some(r) = target {
        argv.push(r);
    }

    let verdict = judge(&argv)?;
    let output = git_text(&repo, &argv[1..])?;
    let operation = detect(&repo)?;
    Ok((verdict, BisectCommandOutcome { output, operation }))
}

/// Validates that a `BISECT_LOG` payload contains only safe bisect replay lines.
pub(crate) fn validate_bisect_log_lines(lines: &[String]) -> Result<String, CommandError> {
    let mut normalized = Vec::with_capacity(lines.len());
    let mut has_start = false;
    for raw in lines {
        if raw.contains('\0') || raw.chars().any(|c| c.is_control() && c != '\t') {
            return Err("BISECT_LOG contains invalid control characters.".into());
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            normalized.push(trimmed.to_string());
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("git bisect ") else {
            return Err(format!("Unsupported BISECT_LOG line: '{trimmed}'").into());
        };
        let mut parts = rest.split_whitespace();
        let Some(sub) = parts.next() else {
            return Err("Incomplete git bisect line in BISECT_LOG.".into());
        };
        match sub {
            "start" => has_start = true,
            "good" | "bad" | "skip" | "old" | "new" | "terms" => {}
            other => {
                return Err(format!("Unsupported git bisect verb '{other}' in BISECT_LOG.").into());
            }
        }
        normalized.push(trimmed.to_string());
    }
    if !has_start {
        return Err("BISECT_LOG must contain a 'git bisect start' entry.".into());
    }
    Ok(format!("{}\n", normalized.join("\n")))
}

/// Removes the last verdict entry (and its preceding `# <verdict>: [...]`
/// comment, if any) from a `BISECT_LOG` snapshot.
pub(crate) fn drop_last_verdict_from_log(raw: &str) -> Result<Vec<String>, CommandError> {
    let lines: Vec<String> = raw.lines().map(str::to_string).collect();
    let last_verdict_idx = lines.iter().rposition(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("git bisect ") else {
            return false;
        };
        matches!(
            rest.split_whitespace().next(),
            Some("good" | "bad" | "skip" | "old" | "new")
        )
    });
    let Some(idx) = last_verdict_idx else {
        return Err("No previous bisect step is available to undo.".into());
    };

    let mut cut_from = idx;
    if idx > 0 {
        let prev = lines[idx - 1].trim();
        if prev.starts_with("# bad:")
            || prev.starts_with("# good:")
            || prev.starts_with("# skip:")
            || prev.starts_with("# new:")
            || prev.starts_with("# old:")
        {
            cut_from = idx - 1;
        }
    }

    let mut kept = lines[..cut_from].to_vec();
    // Strip trailing `# first bad commit:` or `# status:` comments that belonged
    // to the dropped step, if any.
    while kept.last().is_some_and(|l| {
        let t = l.trim();
        t.starts_with("# first bad commit:")
            || t.starts_with("# first 'bad' commit:")
            || t.starts_with("# first new commit:")
            || t.starts_with("# first 'new' commit:")
    }) {
        kept.pop();
    }
    Ok(kept)
}

struct TempReplayDir(std::path::PathBuf);

impl TempReplayDir {
    fn create() -> Result<Self, CommandError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "waylode-bisect-replay-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create bisect replay tempdir: {e}"))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempReplayDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Atomically rewrites and replays a validated `BISECT_LOG` snapshot.
///
/// If `undo_last` is `true`, pops the last verdict from the active `BISECT_LOG`.
/// If `git bisect replay` fails after `git bisect reset`, the original
/// `BISECT_LOG` snapshot is automatically replayed so bisect state is never
/// left corrupted.
pub fn replay_with<J, V>(
    repo_path: &str,
    log_lines: Option<&[String]>,
    undo_last: bool,
    mut judge: J,
) -> Result<(Vec<V>, BisectCommandOutcome), CommandError>
where
    J: FnMut(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (private_dir, _) = crate::repository_trust::git_directories(&repo)?;
    let bisect_log_path = private_dir.join("BISECT_LOG");
    let original_log = if bisect_log_path.is_file() {
        Some(
            std::fs::read_to_string(&bisect_log_path)
                .map_err(|e| format!("Could not read BISECT_LOG: {e}"))?,
        )
    } else {
        None
    };

    let target_lines = if undo_last {
        let Some(ref raw) = original_log else {
            return Err("No active bisect session to undo.".into());
        };
        drop_last_verdict_from_log(raw)?
    } else if let Some(provided) = log_lines {
        provided.to_vec()
    } else {
        return Err("Provide log_lines or set undo_last to replay a bisect log.".into());
    };

    let validated_payload = validate_bisect_log_lines(&target_lines)?;

    let temp_dir = TempReplayDir::create()?;
    let target_file = temp_dir.path().join("bisect-replay.log");
    std::fs::write(&target_file, &validated_payload)
        .map_err(|e| format!("Could not write bisect replay snapshot: {e}"))?;
    let target_str = target_file
        .to_str()
        .ok_or("Bisect replay snapshot path is not valid UTF-8")?;

    let backup_file = if let Some(ref orig) = original_log {
        let path = temp_dir.path().join("bisect-backup.log");
        std::fs::write(&path, orig)
            .map_err(|e| format!("Could not write bisect backup snapshot: {e}"))?;
        Some(path)
    } else {
        None
    };

    let mut verdicts = Vec::new();
    if original_log.is_some() {
        let reset_argv = ["git", "bisect", "reset"];
        verdicts.push(judge(&reset_argv)?);
    }
    let replay_argv = ["git", "bisect", "replay", target_str];
    verdicts.push(judge(&replay_argv)?);

    if original_log.is_some() {
        git_text(&repo, &["bisect", "reset"])?;
    }

    match git_text(&repo, &["bisect", "replay", target_str]) {
        Ok(output) => {
            let operation = detect(&repo)?;
            Ok((verdicts, BisectCommandOutcome { output, operation }))
        }
        Err(replay_err) => {
            if let Some(backup) = backup_file.as_deref().and_then(Path::to_str) {
                let _ = git_text(&repo, &["bisect", "reset"]);
                let _ = git_text(&repo, &["bisect", "replay", backup]);
            }
            Err(replay_err.wrap(|msg| {
                format!("Bisect replay failed and the previous bisect state was restored: {msg}")
            }))
        }
    }
}

struct BisectRunObserver<'a, F> {
    repo_path: String,
    run_id: Option<String>,
    on_event: &'a mut F,
    stdout_partial: String,
    stderr_partial: String,
    step_index: usize,
    current_oid: Option<String>,
    lines_in_step: usize,
    truncated_lines: usize,
    retained_tail: Vec<String>,
}

impl<'a, F> BisectRunObserver<'a, F>
where
    F: FnMut(BisectRunOutputEvent),
{
    fn new(repo_path: String, run_id: Option<String>, on_event: &'a mut F) -> Self {
        Self {
            repo_path,
            run_id,
            on_event,
            stdout_partial: String::new(),
            stderr_partial: String::new(),
            step_index: 0,
            current_oid: None,
            lines_in_step: 0,
            truncated_lines: 0,
            retained_tail: Vec::new(),
        }
    }

    fn handle_line(&mut self, stream: &str, line: String) {
        if let Some(oid) = extract_bisect_oid_from_line(&line) {
            self.current_oid = Some(oid);
        }
        if (line.starts_with("running ") || line.starts_with("Bisecting:"))
            && (self.lines_in_step > 0 || self.step_index > 0)
        {
            self.step_index += 1;
            self.lines_in_step = 0;
        }
        if self.lines_in_step < MAX_RUN_LINES_PER_STEP {
            self.lines_in_step += 1;
            if self.retained_tail.len() >= MAX_RUN_LINES_PER_STEP {
                self.retained_tail.remove(0);
            }
            self.retained_tail.push(line.clone());
            (self.on_event)(BisectRunOutputEvent {
                run_id: self.run_id.clone(),
                repo_path: self.repo_path.clone(),
                stream: stream.to_string(),
                line,
                step_index: self.step_index,
                commit_oid: self.current_oid.clone(),
            });
        } else {
            self.truncated_lines += 1;
        }
    }

    fn push_chunk(&mut self, stream: OutputStream, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let (stream_name, partial) = match stream {
            OutputStream::Stdout => ("stdout", &mut self.stdout_partial),
            OutputStream::Stderr => ("stderr", &mut self.stderr_partial),
        };
        partial.push_str(&text);
        let mut completed = Vec::new();
        while let Some(pos) = partial.find('\n') {
            let mut line = partial[..pos].to_string();
            if line.ends_with('\r') {
                line.pop();
            }
            partial.drain(..=pos);
            completed.push(line);
        }
        for line in completed {
            self.handle_line(stream_name, line);
        }
    }

    fn flush(&mut self) {
        if !self.stdout_partial.is_empty() {
            let line = std::mem::take(&mut self.stdout_partial);
            self.handle_line("stdout", line);
        }
        if !self.stderr_partial.is_empty() {
            let line = std::mem::take(&mut self.stderr_partial);
            self.handle_line("stderr", line);
        }
    }
}

impl<F> ProcessObserver for BisectRunObserver<'_, F>
where
    F: FnMut(BisectRunOutputEvent),
{
    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        self.push_chunk(stream, bytes);
    }

    fn drains_stdout(&self) -> bool {
        true
    }
}

fn extract_bisect_oid_from_line(line: &str) -> Option<String> {
    let start = line.find('[')?;
    let rest = &line[start + 1..];
    let end = rest.find(']')?;
    let candidate = rest[..end].trim();
    if candidate.len() >= 7
        && candidate.len() <= 64
        && candidate.chars().all(|c| c.is_ascii_hexdigit())
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Runs `git bisect run` with a user-supplied test command, streaming stdout
/// and stderr line by line through `on_event`.
pub fn run_with<J, V, F>(
    repo_path: &str,
    command: &str,
    run_id: Option<String>,
    judge: J,
    mut on_event: F,
) -> Result<(V, BisectRunOutcome), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
    F: FnMut(BisectRunOutputEvent),
{
    let repo = validate_repo(repo_path)?;
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("Enter a test command to run for git bisect run.".into());
    }
    if trimmed.contains('\0') {
        return Err("Bisect test command contains an invalid NUL byte.".into());
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let Some(op) = detect(&repo)? else {
        return Err("Start a bisect session before running an automated test command.".into());
    };
    if op.kind != OperationKind::Bisect {
        return Err(format!(
            "Cannot run bisect while a {} is in progress.",
            op.kind.label()
        )
        .into());
    }

    #[cfg(windows)]
    let argv = ["git", "bisect", "run", "cmd", "/C", trimmed];
    #[cfg(not(windows))]
    let argv = ["git", "bisect", "run", "sh", "-c", trimmed];

    let verdict = judge(&argv)?;
    let mut cmd = git_command(Some(&repo), &argv[1..]);
    let mut observer = BisectRunObserver::new(repo_path.to_string(), run_id, &mut on_event);
    let run = run_observed(
        &mut cmd,
        "git bisect run",
        BISECT_RUN_TIMEOUT,
        None,
        MAX_OUTPUT_BYTES * 8,
        &mut observer,
    )?;
    observer.flush();

    let output = observer.retained_tail.join("\n");
    let truncated_lines = observer.truncated_lines;
    let operation = detect(&repo)?;
    Ok((
        verdict,
        BisectRunOutcome {
            output,
            exit_code: run.status_code,
            operation,
            truncated_lines,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_linear_repo(count: usize) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        let mut oids = Vec::new();
        for i in 1..=count {
            std::fs::write(repo.join("value.txt"), format!("{i}\n")).unwrap();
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
    fn start_mark_undo_and_reset_pass_through_policy_gate() {
        let (dir, oids) = init_linear_repo(6);
        let path = dir.path().to_str().unwrap();

        let mut judged: Vec<Vec<String>> = Vec::new();
        let (_, started) = start_with(
            path,
            Some(&oids[5]),
            std::slice::from_ref(&oids[0]),
            |argv| {
                judged.push(argv.iter().map(|s| s.to_string()).collect());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            judged.last().unwrap(),
            &vec!["git", "bisect", "start", &oids[5], &oids[0]]
        );
        let op = started.operation.expect("bisect active after start");
        assert_eq!(op.kind, OperationKind::Bisect);
        let initial_entries = op.bisect.as_ref().unwrap().log_entries.len();

        let (_, marked) = mark_with(path, BisectVerdict::Good, None, |argv| {
            judged.push(argv.iter().map(|s| s.to_string()).collect());
            Ok(())
        })
        .unwrap();
        assert_eq!(judged.last().unwrap(), &vec!["git", "bisect", "good"]);
        let after_mark_entries = marked
            .operation
            .as_ref()
            .unwrap()
            .bisect
            .as_ref()
            .unwrap()
            .log_entries
            .len();
        assert_eq!(after_mark_entries, initial_entries + 1);

        let (_, replayed) = replay_with(path, None, true, |argv| {
            judged.push(argv.iter().map(|s| s.to_string()).collect());
            Ok(())
        })
        .unwrap();
        let after_undo_entries = replayed
            .operation
            .as_ref()
            .unwrap()
            .bisect
            .as_ref()
            .unwrap()
            .log_entries
            .len();
        assert_eq!(after_undo_entries, initial_entries);

        let (_, reset_outcome) = reset_with(path, None, |argv| {
            judged.push(argv.iter().map(|s| s.to_string()).collect());
            Ok(())
        })
        .unwrap();
        assert_eq!(judged.last().unwrap(), &vec!["git", "bisect", "reset"]);
        assert!(reset_outcome.operation.is_none());
    }

    #[test]
    fn failed_replay_atomically_restores_previous_bisect_state() {
        let (dir, oids) = init_linear_repo(5);
        let path = dir.path().to_str().unwrap();

        start_with(path, Some(&oids[4]), std::slice::from_ref(&oids[0]), |_| {
            Ok(())
        })
        .unwrap();
        let before = detect(dir.path()).unwrap().unwrap();
        let before_oid = before.bisect.as_ref().unwrap().current_oid.clone();

        // Valid syntax, but references a non-existent commit so `git bisect replay` fails.
        let bad_lines = vec![
            "git bisect start".to_string(),
            "git bisect bad deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string(),
        ];
        let err = replay_with(path, Some(&bad_lines), false, |_| Ok(())).unwrap_err();
        assert!(
            err.message().contains("restored"),
            "unexpected error: {}",
            err.message()
        );

        let after = detect(dir.path())
            .unwrap()
            .expect("bisect state must remain intact after failed replay");
        assert_eq!(after.bisect.as_ref().unwrap().current_oid, before_oid);
        assert_eq!(
            after.bisect.as_ref().unwrap().bad_ref.as_deref(),
            Some(oids[4].as_str())
        );

        reset_with(path, None, |_| Ok(())).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn bisect_run_streams_output_and_finds_first_bad_commit() {
        let (dir, oids) = init_linear_repo(6);
        let path = dir.path().to_str().unwrap();

        start_with(path, Some(&oids[5]), std::slice::from_ref(&oids[0]), |_| {
            Ok(())
        })
        .unwrap();

        let mut events = Vec::new();
        // Commits 1..=3 pass (value <= 3), commits 4..=6 fail (value > 3).
        // First bad commit should be oids[3] ("commit 4").
        let (_, outcome) = run_with(
            path,
            "test \"$(cat value.txt)\" -le 3",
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

        assert_eq!(outcome.exit_code, 0);
        assert!(!events.is_empty(), "expected streamed bisect run events");
        assert!(events.iter().all(|e| e.run_id.as_deref() == Some("run-1")));
        let bisect = outcome
            .operation
            .as_ref()
            .and_then(|op| op.bisect.as_ref())
            .expect("bisect state after run");
        assert_eq!(bisect.first_bad_oid.as_deref(), Some(oids[3].as_str()));

        reset_with(path, None, |_| Ok(())).unwrap();
    }
}
