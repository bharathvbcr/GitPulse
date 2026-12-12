//! Managed long-running `run` scripts for Waylode worktrees.
//!
//! Spawns approved `run` commands (e.g. dev servers, test watchers) per
//! worktree, streams bounded stdout/stderr output events to the UI, and
//! terminates the entire process group on **Stop**, worktree removal, or
//! application shutdown.
//!
//! # Security
//! Every launch passes three gates before spawning:
//! 1. Repository trust (`repository_trust::require`).
//! 2. Byte-for-byte hooks consent (`worktree_hooks::load_approved_run_commands`).
//! 3. Harness command guard (`harness::guard_command`) on every command.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ipc_error::CommandError;
use crate::procguard::{self, Ownership, Registration};

/// Maximum number of log lines retained in memory per running worktree script.
pub const MAX_LOG_LINES: usize = 500;

/// Maximum UTF-8 bytes kept per single output line; longer lines are truncated.
pub const MAX_LINE_BYTES: usize = 8192;

/// Grace window given to a script after SIGTERM before force-killing its
/// entire process group.
const STOP_GRACE: Duration = Duration::from_millis(250);

/// Poll interval for the background waiter thread so `stop_script` can take
/// ownership of the child handle promptly without waiting on a blocking `wait`.
const WATCH_POLL: Duration = Duration::from_millis(50);

/// Status snapshot returned by `cmd_run_worktree_script` and
/// `cmd_stop_worktree_script`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeScriptStatus {
    pub worktree_path: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub command: Option<String>,
    pub exit_code: Option<i32>,
}

/// One line of streamed stdout or stderr output from a managed `run` script.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeScriptOutputEvent {
    pub worktree_path: String,
    pub stream: String,
    pub line: String,
    pub truncated: bool,
}

/// Lifecycle transition event emitted when a managed `run` script starts or exits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeScriptStatusEvent {
    pub worktree_path: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub command: Option<String>,
    pub exit_code: Option<i32>,
}

/// Internal event enum handed to the UI emitter callback.
#[derive(Debug, Clone)]
pub enum WorktreeScriptEvent {
    Output(WorktreeScriptOutputEvent),
    Status(WorktreeScriptStatusEvent),
}

pub type ScriptEventSink = Arc<dyn Fn(WorktreeScriptEvent) + Send + Sync>;

type ScriptGate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

struct ManagedScript {
    run_id: u64,
    worktree_path: String,
    command: String,
    pid: u32,
    child: Arc<Mutex<Option<(Child, Registration)>>>,
    logs: Arc<Mutex<VecDeque<WorktreeScriptOutputEvent>>>,
    running: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    sink: Option<ScriptEventSink>,
}

/// Process-wide registry of active per-worktree `run` scripts.
#[derive(Default)]
pub struct WorktreeScriptManager {
    scripts: Arc<Mutex<HashMap<PathBuf, Arc<ManagedScript>>>>,
    next_run_id: AtomicU64,
}

impl WorktreeScriptManager {
    pub fn global() -> &'static Self {
        static MANAGER: OnceLock<WorktreeScriptManager> = OnceLock::new();
        MANAGER.get_or_init(WorktreeScriptManager::default)
    }

    fn key_for(worktree_path: &Path) -> PathBuf {
        std::fs::canonicalize(worktree_path).unwrap_or_else(|_| worktree_path.to_path_buf())
    }

    /// Starts the repository's approved `run` script inside `worktree_dir`.
    pub fn start(
        &self,
        repo_root: &Path,
        worktree_dir: &Path,
        worktree_display_path: String,
        sink: Option<ScriptEventSink>,
    ) -> Result<WorktreeScriptStatus, CommandError> {
        let commands = crate::engine::worktree_hooks::load_approved_run_commands(repo_root)?;
        self.start_commands_with(
            repo_root,
            worktree_dir,
            worktree_display_path,
            &commands,
            &|repo, argv| crate::harness::guard_command(repo, argv).map(|_| ()),
            sink,
        )
    }

    /// Spawns `commands` after trust and command-gate checks. Separated so unit
    /// tests can inject a custom gate without touching global ledger state.
    pub(crate) fn start_commands_with(
        &self,
        repo_root: &Path,
        worktree_dir: &Path,
        worktree_display_path: String,
        commands: &[String],
        gate: ScriptGate<'_>,
        sink: Option<ScriptEventSink>,
    ) -> Result<WorktreeScriptStatus, CommandError> {
        crate::repository_trust::require(repo_root)?;
        if !worktree_dir.is_dir() {
            return Err(format!(
                "Worktree directory does not exist: {}",
                worktree_dir.display()
            )
            .into());
        }

        let cleaned: Vec<&str> = commands
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Err("No 'run' commands configured for this repository".into());
        }

        let repo_text = repo_root
            .to_str()
            .ok_or("Repository path is not UTF-8")?
            .to_string();

        let program: &[&str] = if cfg!(target_os = "windows") {
            &["cmd", "/C"]
        } else {
            &["sh", "-c"]
        };

        for command in &cleaned {
            let argv = [program[0], program[1], *command];
            gate(&repo_text, &argv)
                .map_err(|e| format!("Run script command '{command}' was refused: {e}"))?;
        }

        let joined = cleaned.join(" && ");
        let key = Self::key_for(worktree_dir);

        // Stop any existing script running in this worktree before starting a new one.
        let _ = self.stop_key(&key);

        let mut cmd = Command::new(program[0]);
        cmd.args([program[1], &joined])
            .current_dir(worktree_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("ROOT_WORKTREE_PATH", repo_root)
            .env("WAYLODE_WORKTREE_PATH", &worktree_display_path)
            .env("GITPULSE_WORKTREE_PATH", &worktree_display_path);

        let (mut child, registration) = procguard::spawn(
            &mut cmd,
            "worktree run script",
            Ownership::Owned,
        )
        .map_err(|e| {
            if let Some(refused) = procguard::trust_refusal(&e) {
                refused.clone()
            } else {
                CommandError::from(format!("Failed to start worktree run script: {e}"))
            }
        })?;

        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed) + 1;

        let managed = Arc::new(ManagedScript {
            run_id,
            worktree_path: worktree_display_path.clone(),
            command: joined.clone(),
            pid,
            child: Arc::new(Mutex::new(Some((child, registration)))),
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
            running: Arc::new(AtomicBool::new(true)),
            stop_requested: Arc::new(AtomicBool::new(false)),
            sink: sink.clone(),
        });

        {
            let mut map = self
                .scripts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(key.clone(), Arc::clone(&managed));
        }

        if let Some(emit) = &sink {
            emit(WorktreeScriptEvent::Status(WorktreeScriptStatusEvent {
                worktree_path: worktree_display_path.clone(),
                running: true,
                pid: Some(pid),
                command: Some(joined.clone()),
                exit_code: None,
            }));
        }

        if let Some(out) = stdout {
            spawn_pipe_reader(out, "stdout", Arc::clone(&managed));
        }
        if let Some(err) = stderr {
            spawn_pipe_reader(err, "stderr", Arc::clone(&managed));
        }

        // Background watcher polls for natural exit without holding the child
        // lock across a blocking wait, so `stop` can take over immediately.
        let manager_scripts_key = key;
        let scripts_map = Arc::clone(&self.scripts);
        let managed_watch = Arc::clone(&managed);
        let _ = thread::Builder::new()
            .name("worktree-script-wait".into())
            .spawn(move || {
                loop {
                    if managed_watch.stop_requested.load(Ordering::SeqCst) {
                        return;
                    }
                    let exit = {
                        let mut guard = managed_watch
                            .child
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        match guard.as_mut() {
                            Some((child, reg)) => match reg.poll(|| child.try_wait()) {
                                Ok(Some(status)) => {
                                    *guard = None;
                                    Some(status.code())
                                }
                                Ok(None) => None,
                                Err(_) => {
                                    *guard = None;
                                    Some(None)
                                }
                            },
                            None => return,
                        }
                    };
                    if let Some(exit_code) = exit {
                        managed_watch.running.store(false, Ordering::SeqCst);
                        // Remove from owning registry if this run is still the active one.
                        let mut map = scripts_map
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if map
                            .get(&manager_scripts_key)
                            .is_some_and(|cur| cur.run_id == managed_watch.run_id)
                        {
                            map.remove(&manager_scripts_key);
                        }
                        drop(map);
                        if let Some(emit) = &managed_watch.sink {
                            emit(WorktreeScriptEvent::Status(WorktreeScriptStatusEvent {
                                worktree_path: managed_watch.worktree_path.clone(),
                                running: false,
                                pid: None,
                                command: Some(managed_watch.command.clone()),
                                exit_code,
                            }));
                        }
                        return;
                    }
                    thread::sleep(WATCH_POLL);
                }
            });

        Ok(WorktreeScriptStatus {
            worktree_path: worktree_display_path,
            running: true,
            pid: Some(pid),
            command: Some(joined),
            exit_code: None,
        })
    }

    /// Stops any active `run` script for `worktree_path` (terminating its whole
    /// process group cleanly).
    pub fn stop(&self, worktree_path: &Path) -> WorktreeScriptStatus {
        let key = Self::key_for(worktree_path);
        self.stop_key(&key).unwrap_or_else(|| WorktreeScriptStatus {
            worktree_path: worktree_path.to_string_lossy().into_owned(),
            running: false,
            pid: None,
            command: None,
            exit_code: None,
        })
    }

    fn stop_key(&self, key: &Path) -> Option<WorktreeScriptStatus> {
        let managed = {
            let mut map = self
                .scripts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(key)
        }?;
        Some(stop_managed(&managed))
    }

    /// Stops all active worktree `run` scripts (called on application shutdown).
    pub fn stop_all(&self) {
        let entries: Vec<Arc<ManagedScript>> = {
            let mut map = self
                .scripts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.drain().map(|(_, v)| v).collect()
        };
        for managed in entries {
            let _ = stop_managed(&managed);
        }
    }

    /// Returns a snapshot of the bounded log ring buffer for `worktree_path`
    /// if a script is currently active.
    #[cfg(test)]
    pub(crate) fn snapshot_logs(&self, worktree_path: &Path) -> Vec<WorktreeScriptOutputEvent> {
        let key = Self::key_for(worktree_path);
        let managed = {
            let map = self
                .scripts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(&key).cloned()
        };
        match managed {
            Some(m) => m
                .logs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned()
                .collect(),
            None => Vec::new(),
        }
    }
}

fn stop_managed(managed: &ManagedScript) -> WorktreeScriptStatus {
    managed.stop_requested.store(true, Ordering::SeqCst);
    let exit_code = {
        let mut guard = managed
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.take() {
            Some((mut child, registration)) => {
                // Ask the leader to exit cleanly first, then stop_and_reap
                // tears down the entire process group after STOP_GRACE.
                let _ = procguard::terminate_process(child.id(), "worktree run script");
                registration
                    .stop_and_reap(&mut child, STOP_GRACE)
                    .ok()
                    .and_then(|s| s.code())
            }
            None => None,
        }
    };
    managed.running.store(false, Ordering::SeqCst);
    if let Some(emit) = &managed.sink {
        emit(WorktreeScriptEvent::Status(WorktreeScriptStatusEvent {
            worktree_path: managed.worktree_path.clone(),
            running: false,
            pid: None,
            command: Some(managed.command.clone()),
            exit_code,
        }));
    }
    WorktreeScriptStatus {
        worktree_path: managed.worktree_path.clone(),
        running: false,
        pid: None,
        command: Some(managed.command.clone()),
        exit_code,
    }
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    stream_name: &'static str,
    managed: Arc<ManagedScript>,
) {
    let _ = thread::Builder::new()
        .name(format!("worktree-script-{stream_name}"))
        .spawn(move || {
            let mut buf_reader = BufReader::new(reader);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match buf_reader.read_until(b'\n', &mut raw) {
                    Ok(0) => break,
                    Ok(_) => {
                        while raw.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                            raw.pop();
                        }
                        let (line, truncated) = cap_line(&raw);
                        let event = WorktreeScriptOutputEvent {
                            worktree_path: managed.worktree_path.clone(),
                            stream: stream_name.to_string(),
                            line,
                            truncated,
                        };
                        {
                            let mut ring = managed
                                .logs
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if ring.len() >= MAX_LOG_LINES {
                                ring.pop_front();
                            }
                            ring.push_back(event.clone());
                        }
                        if let Some(emit) = &managed.sink {
                            emit(WorktreeScriptEvent::Output(event));
                        }
                    }
                    Err(_) => break,
                }
            }
        });
}

fn cap_line(raw: &[u8]) -> (String, bool) {
    if raw.len() <= MAX_LINE_BYTES {
        (String::from_utf8_lossy(raw).into_owned(), false)
    } else {
        let mut s = String::from_utf8_lossy(&raw[..MAX_LINE_BYTES]).into_owned();
        s.push_str("… (truncated)");
        (s, true)
    }
}

/// Stops any managed `run` script running inside `worktree_path`.
/// Safe to call when no script is running.
pub fn stop_for_worktree(worktree_path: &str) {
    let _ = WorktreeScriptManager::global().stop(Path::new(worktree_path));
}

/// Stops all managed `run` scripts across all worktrees (called on shutdown).
pub fn stop_all() {
    WorktreeScriptManager::global().stop_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(_: &str, _: &[&str]) -> Result<(), String> {
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn streams_output_with_ring_buffer_cap_and_stops_process_group() {
        let repo = crate::test_support::git_repo();
        let manager = WorktreeScriptManager::default();
        let events = Arc::new(Mutex::new(Vec::<WorktreeScriptOutputEvent>::new()));
        let events_cb = Arc::clone(&events);
        let sink: ScriptEventSink = Arc::new(move |ev| {
            if let WorktreeScriptEvent::Output(out) = ev {
                events_cb.lock().unwrap().push(out);
            }
        });

        // Spawn a parent shell that writes a grandchild PID to a file, prints
        // output, and sleeps so we can verify process-group termination kills
        // both the shell and its grandchild.
        let pid_file = repo.path().join("grandchild.pid");
        let cmd = format!(
            "sleep 60 & echo $! > \"{}\" && echo ready-line && sleep 60",
            pid_file.display()
        );
        let status = manager
            .start_commands_with(
                repo.path(),
                repo.path(),
                repo.path().to_string_lossy().into_owned(),
                &[cmd],
                &allow,
                Some(sink),
            )
            .expect("script should start");
        assert!(status.running);
        assert!(status.pid.is_some());

        // Wait until the ready-line arrives and grandchild.pid is written.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if pid_file.exists()
                && events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| e.line.contains("ready-line"))
            {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let grandchild_pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild.pid written")
            .trim()
            .parse()
            .expect("valid pid");
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.line.contains("ready-line")),
            "expected ready-line output"
        );

        let stopped = manager.stop(repo.path());
        assert!(!stopped.running);

        // Verify the grandchild process in the process group is also dead.
        let kill_deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut grandchild_dead = false;
        while std::time::Instant::now() < kill_deadline {
            let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
            if !alive {
                grandchild_dead = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            grandchild_dead,
            "grandchild pid {grandchild_pid} survived stop()"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ring_buffer_caps_memory_for_verbose_scripts() {
        let repo = crate::test_support::git_repo();
        let manager = WorktreeScriptManager::default();
        let cmd = format!(
            "i=0; while [ $i -lt {} ]; do echo line-$i; i=$((i+1)); done; sleep 30",
            MAX_LOG_LINES + 150
        );
        manager
            .start_commands_with(
                repo.path(),
                repo.path(),
                repo.path().to_string_lossy().into_owned(),
                &[cmd],
                &allow,
                None,
            )
            .expect("start verbose script");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let logs = manager.snapshot_logs(repo.path());
            if logs
                .last()
                .is_some_and(|e| e.line == format!("line-{}", MAX_LOG_LINES + 149))
            {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let logs = manager.snapshot_logs(repo.path());
        assert_eq!(logs.len(), MAX_LOG_LINES);
        assert_eq!(
            logs.last().unwrap().line,
            format!("line-{}", MAX_LOG_LINES + 149)
        );
        manager.stop(repo.path());
    }

    #[test]
    fn refused_command_is_not_spawned() {
        let repo = crate::test_support::git_repo();
        let manager = WorktreeScriptManager::default();
        let deny = |_: &str, _: &[&str]| -> Result<(), String> { Err("blocked by policy".into()) };
        let err = manager
            .start_commands_with(
                repo.path(),
                repo.path(),
                repo.path().to_string_lossy().into_owned(),
                &["echo nope".into()],
                &deny,
                None,
            )
            .unwrap_err();
        assert!(err.message().contains("refused"), "{}", err.message());
    }
}
