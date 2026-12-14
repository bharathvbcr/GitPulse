//! Local-first PTY command observer.
//!
//! Consumes structured shell-integration telemetry (`OSC 7` working directory,
//! `OSC 633;E` executed command line, and `OSC 133;C`/`133;D` command start/end
//! markers) from Waylode-managed PTYs and:
//! 1. Records timed `session.command` rows into the repository's ledger (only
//!    when a Waylode ledger is already initialized — never mutating plain Git
//!    repositories), enabling `ledger::attribution` commit linking for generic
//!    terminal agents without custom transcript parsers.
//! 2. Publishes bounded live command execution state (`command_running`,
//!    `last_activity_ms`, `cwd`) for `insights::live_sessions` (`state_source = "pty"`).
//!
//! Privacy guardrail: only the command line, working directory, timestamps,
//! and exit status are observed; terminal output, environment secrets, and
//! interactive stdin are never logged.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::alerts::scan::{ShellMark, TelemetryEvent};
use crate::ledger::{self, ActorKind, Draft, EventStamp, Outcome};

/// Maximum PTY sessions tracked in the global live activity registry.
const MAX_PTY_ACTIVITY_ENTRIES: usize = 128;

/// Live execution snapshot for one Waylode-managed PTY session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyActivityEntry {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<String>,
    pub cwd: String,
    pub command_running: bool,
    pub last_activity_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
}

#[derive(Default)]
struct PtyActivityRegistry {
    entries: HashMap<String, PtyActivityEntry>,
}

impl PtyActivityRegistry {
    fn upsert(&mut self, entry: PtyActivityEntry) {
        if !self.entries.contains_key(&entry.session_id)
            && self.entries.len() >= MAX_PTY_ACTIVITY_ENTRIES
        {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_activity_ms)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(entry.session_id.clone(), entry);
    }

    fn remove(&mut self, session_id: &str) {
        self.entries.remove(session_id);
    }

    fn snapshot(&self) -> Vec<PtyActivityEntry> {
        self.entries.values().cloned().collect()
    }
}

fn global_registry() -> &'static Mutex<PtyActivityRegistry> {
    static REGISTRY: OnceLock<Mutex<PtyActivityRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(PtyActivityRegistry::default()))
}

/// Records or updates live PTY activity for a terminal session.
pub fn upsert_activity(entry: PtyActivityEntry) {
    let mut guard = global_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.upsert(entry);
}

/// Removes a closed PTY session from the global live activity registry.
pub fn remove_activity(session_id: &str) {
    let mut guard = global_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.remove(session_id);
}

/// Returns a bounded snapshot of all live PTY session states.
pub fn activity_snapshot() -> Vec<PtyActivityEntry> {
    let guard = global_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.snapshot()
}

#[derive(Debug, Clone)]
struct ActiveCommand {
    command: Option<String>,
    cwd: String,
    cwd_trusted: bool,
    started_at_ms: u64,
}

/// Outcome of processing a completed PTY command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPtyCommand {
    pub command: String,
    pub cwd: String,
    pub cwd_trusted: bool,
    pub duration_ms: i64,
    pub exit_code: Option<i32>,
    pub ledger_recorded: bool,
}

/// Per-PTY command lifecycle observer.
#[derive(Debug)]
pub struct PtyCommandObserver {
    session_id: String,
    provider_thread_id: Option<String>,
    actor_id: String,
    is_agent: bool,
    current_cwd: String,
    cwd_trusted: bool,
    pending_command: Option<String>,
    active: Option<ActiveCommand>,
    publish_global: bool,
}

impl PtyCommandObserver {
    pub fn new(
        session_id: impl Into<String>,
        actor_id: impl Into<String>,
        is_agent: bool,
        initial_cwd: impl Into<String>,
    ) -> Self {
        let cwd = initial_cwd.into();
        let cwd_trusted = is_absolute_path_text(&cwd);
        Self {
            session_id: session_id.into(),
            provider_thread_id: None,
            actor_id: actor_id.into(),
            is_agent,
            current_cwd: cwd,
            cwd_trusted,
            pending_command: None,
            active: None,
            publish_global: true,
        }
    }

    pub fn with_provider_thread_id(mut self, thread_id: Option<String>) -> Self {
        self.provider_thread_id = thread_id.filter(|s| !s.is_empty());
        self
    }

    #[cfg(test)]
    fn without_global_publish(mut self) -> Self {
        self.publish_global = false;
        self
    }

    /// Processes a batch of telemetry events from the PTY output scanner.
    /// Returns any completed commands observed in this batch.
    pub fn observe_events(
        &mut self,
        events: &[TelemetryEvent],
        now_ms: u64,
    ) -> Vec<RecordedPtyCommand> {
        let mut completed = Vec::new();
        for ev in events {
            match ev {
                TelemetryEvent::Osc7Cwd(cwd) => {
                    if !cwd.is_empty() {
                        self.current_cwd = cwd.clone();
                        self.cwd_trusted = is_absolute_path_text(&self.current_cwd);
                        self.publish(self.active.is_some(), now_ms, None);
                    }
                }
                TelemetryEvent::Osc633CommandLine(cmd) => {
                    if let Some(active) = self.active.as_mut().filter(|a| a.command.is_none()) {
                        active.command = Some(cmd.clone());
                    } else {
                        self.pending_command = Some(cmd.clone());
                    }
                }
                TelemetryEvent::Osc133(ShellMark::CommandExecuted) => {
                    self.active = Some(ActiveCommand {
                        command: self.pending_command.take(),
                        cwd: self.current_cwd.clone(),
                        cwd_trusted: self.cwd_trusted,
                        started_at_ms: now_ms,
                    });
                    self.publish(true, now_ms, None);
                }
                TelemetryEvent::Osc133(ShellMark::CommandFinished { exit_code }) => {
                    self.publish(false, now_ms, *exit_code);
                    if let Some(active) = self.active.take() {
                        if let Some(command) = active.command.filter(|c| !c.trim().is_empty()) {
                            let duration_ms =
                                i64::try_from(now_ms.saturating_sub(active.started_at_ms))
                                    .unwrap_or(0);
                            let ledger_recorded = self.record_command_to_ledger(
                                &command,
                                &active.cwd,
                                active.cwd_trusted,
                                active.started_at_ms,
                                duration_ms,
                                *exit_code,
                            );
                            completed.push(RecordedPtyCommand {
                                command,
                                cwd: active.cwd,
                                cwd_trusted: active.cwd_trusted,
                                duration_ms,
                                exit_code: *exit_code,
                                ledger_recorded,
                            });
                        }
                    }
                }
                TelemetryEvent::Osc133(ShellMark::PromptStart | ShellMark::CommandStart) => {
                    if self.active.take().is_some() {
                        self.publish(false, now_ms, None);
                    }
                }
                _ => {}
            }
        }
        completed
    }

    fn publish(&self, command_running: bool, now_ms: u64, last_exit_code: Option<i32>) {
        if !self.publish_global {
            return;
        }
        upsert_activity(PtyActivityEntry {
            session_id: self.session_id.clone(),
            provider_thread_id: self.provider_thread_id.clone(),
            cwd: self.current_cwd.clone(),
            command_running,
            last_activity_ms: now_ms,
            last_exit_code,
        });
    }

    fn record_command_to_ledger(
        &self,
        command: &str,
        cwd: &str,
        cwd_trusted: bool,
        started_at_ms: u64,
        duration_ms: i64,
        exit_code: Option<i32>,
    ) -> bool {
        let Some((ledger_repo, worktree_path)) = find_initialized_ledger_repo(cwd) else {
            return false;
        };
        let mut detail = serde_json::json!({
            "source": "pty",
            "tool": "Bash",
            "command_meta": ledger::attribution::COMMAND_META_VERSION,
            "background": false,
            "cwd_trusted": cwd_trusted,
            "terminal_session_id": self.session_id,
        });
        if !cwd.is_empty() && cwd.len() <= ledger::attribution::MAX_COMMAND_CWD_BYTES {
            detail["cwd"] = cwd.into();
        }
        if let Some(code) = exit_code {
            detail["exit_code"] = code.into();
            detail["result"] = if code == 0 { "ok" } else { "error" }.into();
        }
        if let Some(ref thread_id) = self.provider_thread_id {
            detail["provider_thread_id"] = thread_id.clone().into();
        }
        let outcome = match exit_code {
            Some(code) if code != 0 => Outcome::Failed,
            _ => Outcome::Ok,
        };
        let session_key = if !self.session_id.is_empty() {
            Some(self.session_id.clone())
        } else {
            self.provider_thread_id.clone()
        };
        let draft = Draft {
            repo_path: ledger_repo.clone(),
            worktree_path: (ledger_repo != worktree_path).then_some(worktree_path),
            action: "session.command".to_string(),
            object: Some(command.to_string()),
            session_id: session_key,
            actor_kind: Some(if self.is_agent {
                ActorKind::Agent
            } else {
                ActorKind::Human
            }),
            actor_id: Some(self.actor_id.clone()),
            outcome: Some(outcome),
            duration_ms: Some(duration_ms),
            detail_json: Some(detail.to_string()),
            event_stamp: Some(EventStamp {
                occurred_at: ledger::ids::iso8601_utc(started_at_ms),
                occurred_at_basis: "pty".to_string(),
                task_basis: "unbound".to_string(),
            }),
            ..Default::default()
        };
        ledger::append(draft).is_ok()
    }
}

impl Drop for PtyCommandObserver {
    fn drop(&mut self) {
        if self.publish_global {
            remove_activity(&self.session_id);
        }
    }
}

fn is_absolute_path_text(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// Walks up from `cwd` to locate an already-initialized Waylode ledger without
/// ever creating one in a plain Git repository.
fn find_initialized_ledger_repo(cwd: &str) -> Option<(String, String)> {
    if cwd.is_empty() {
        return None;
    }
    let mut dir = Path::new(cwd);
    let mut worktree: Option<String> = None;
    loop {
        let dir_str = dir.to_str()?;
        if worktree.is_none() && dir.join(".git").exists() {
            worktree = Some(dir_str.to_string());
        }
        if ledger::is_initialised(dir_str) {
            let wt = worktree.unwrap_or_else(|| dir_str.to_string());
            return Some((dir_str.to_string(), wt));
        }
        dir = dir.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::scan::Scanner;
    use crate::ledger::attribution::{self, basis};

    #[test]
    fn pty_command_lifecycle_records_session_command_and_links_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        // Initialize ledger for this repo so pty_observer appends to it.
        ledger::append(Draft {
            repo_path: repo.to_string(),
            action: "session.spawn".into(),
            session_id: Some("pty-generic-1".into()),
            actor_kind: Some(ActorKind::Agent),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .unwrap();

        let mut scanner = Scanner::new();
        let mut obs = PtyCommandObserver::new("pty-generic-1", "generic-cli", true, repo)
            .with_provider_thread_id(Some("thread-xyz".into()))
            .without_global_publish();

        let t_start = 1_760_000_000_000u64;
        let t_commit = t_start + 500;
        let t_done = t_start + 1_200;

        // Shell integration emits OSC 7 + OSC 633;E + OSC 133;C
        let start_seq = format!(
            "\x1b]7;file://localhost{repo}\x07\x1b]633;E;git%20commit%20-m%20%22feat%22\x07\x1b]133;C\x07"
        );
        scanner.feed(start_seq.as_bytes());
        let started = obs.observe_events(&scanner.drain_telemetry(), t_start);
        assert!(started.is_empty());

        // Reflog entry written while git commit ran.
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        ledger::append(Draft {
            repo_path: repo.to_string(),
            action: "reflog.commit".into(),
            object: Some(format!("{sha} feat")),
            after_ref: Some(sha.into()),
            actor_kind: Some(ActorKind::System),
            outcome: Some(Outcome::Ok),
            event_stamp: Some(EventStamp {
                occurred_at: ledger::ids::iso8601_utc(t_commit),
                occurred_at_basis: "reflog".into(),
                task_basis: "unbound".into(),
            }),
            ..Default::default()
        })
        .unwrap();

        // Command finishes with exit code 0.
        scanner.feed(b"\x1b]133;D;0\x07");
        let finished = obs.observe_events(&scanner.drain_telemetry(), t_done);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].command, "git commit -m \"feat\"");
        assert_eq!(finished[0].duration_ms, 1200);
        assert_eq!(finished[0].exit_code, Some(0));
        assert!(finished[0].cwd_trusted);
        assert!(finished[0].ledger_recorded);

        // Verify ledger row fields.
        let rows: Vec<_> = ledger::tail(repo, 0, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.action == "session.command")
            .collect();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.session_id.as_deref(), Some("pty-generic-1"));
        assert_eq!(row.duration_ms, Some(1200));
        let detail: serde_json::Value =
            serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap();
        assert_eq!(detail["source"], "pty");
        assert_eq!(detail["result"], "ok");
        assert_eq!(detail["cwd_trusted"], true);
        assert_eq!(detail["provider_thread_id"], "thread-xyz");
        assert_eq!(detail["occurred_at_basis"], "pty");

        // Verify attribution.rs links the commit with inferred_from_command.
        let links = attribution::link_commits(repo, &[sha.to_string()]);
        let link = links.get(sha).expect("commit link present");
        assert_eq!(link.basis, basis::INFERRED, "{link:?}");
        assert_eq!(link.session_id.as_deref(), Some("pty-generic-1"));
    }

    #[test]
    fn pty_observer_never_creates_ledger_in_plain_git_repo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let repo = dir.path().to_str().unwrap();

        let mut obs =
            PtyCommandObserver::new("pty-plain-1", "shell", false, repo).without_global_publish();
        let events = vec![
            TelemetryEvent::Osc633CommandLine("git status".into()),
            TelemetryEvent::Osc133(ShellMark::CommandExecuted),
            TelemetryEvent::Osc133(ShellMark::CommandFinished { exit_code: Some(0) }),
        ];
        let recorded = obs.observe_events(&events, 1_760_000_000_000);
        assert_eq!(recorded.len(), 1);
        assert!(!recorded[0].ledger_recorded);
        assert!(!ledger::is_initialised(repo));
    }

    #[test]
    fn pty_observer_handles_bash_ps0_order_where_133_c_precedes_633_e() {
        let mut obs =
            PtyCommandObserver::new("pty-bash-1", "shell", false, "/tmp").without_global_publish();
        let events = vec![
            TelemetryEvent::Osc133(ShellMark::CommandExecuted),
            TelemetryEvent::Osc633CommandLine("git commit -m bash44".into()),
            TelemetryEvent::Osc133(ShellMark::CommandFinished { exit_code: Some(0) }),
        ];
        let recorded = obs.observe_events(&events, 1_760_000_000_000);
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].command, "git commit -m bash44");
        assert_eq!(recorded[0].exit_code, Some(0));
    }
}
