//! Unix socket server for `waylode-browserd`.
//!
//! Enforces:
//! - User-only `0700` profile directory and `0600` Unix socket via
//!   [`crate::local_socket::bind_private`] with per-connection peer UID check.
//! - Single-daemon-per-profile ownership via `flock` on `browserd-v1.lock`.
//! - Canonical `repo_path` worktree scoping and `owner_key` session lineage
//!   isolation with a uniform refusal (no existence oracle).
//! - Bounded global (`MAX_DAEMON_SESSIONS`) and per-worktree (`MAX_SESSIONS_PER_REPO`)
//!   context caps.
//! - Periodic orphan reaping via [`crate::terminal::orchestrate::owner_is_dead`].

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::browser::policy;
use crate::browser::validate_id;
use crate::local_socket::{bind_private, peer_uid, private_dir};
use crate::terminal::orchestrate::owner_is_dead;

use super::cdp::{BrowserBackend, CdpBackend};
use super::proto::{
    read_frame, write_frame, DaemonRequest, DaemonResponse, Hello, InspectResult, SessionSummary,
};
use super::{
    lock_name, socket_name, DEFAULT_IDLE_EXIT, DEFAULT_REAP_INTERVAL, DEFAULT_VIEWPORT_HEIGHT,
    DEFAULT_VIEWPORT_WIDTH, MAX_DAEMON_SESSIONS, MAX_SESSIONS_PER_REPO, PROTOCOL,
};

pub mod exit_code {
    pub const OK: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const BAD_ARGS: i32 = 2;
    pub const ALREADY_RUNNING: i32 = 3;
}

const SESSION_NOT_OWNED_REFUSAL: &str =
    "browser session not found or not owned by this caller in this worktree";

/// Configuration for [`serve`] / [`start_in_process`].
#[derive(Clone, Debug)]
pub struct ServeConfig {
    pub dir: PathBuf,
    pub idle_exit: Duration,
    pub reap_interval: Duration,
    pub max_sessions: usize,
    pub max_sessions_per_repo: usize,
    pub chrome_binary: Option<PathBuf>,
}

impl ServeConfig {
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            idle_exit: DEFAULT_IDLE_EXIT,
            reap_interval: DEFAULT_REAP_INTERVAL,
            max_sessions: MAX_DAEMON_SESSIONS,
            max_sessions_per_repo: MAX_SESSIONS_PER_REPO,
            chrome_binary: None,
        }
    }
}

#[derive(Clone, Debug)]
struct SessionRecord {
    session_id: String,
    repo_path: String,
    owner_key: String,
    owner_pid: Option<u32>,
    backend_handle: String,
    url: String,
    title: String,
    viewport_width: u32,
    viewport_height: u32,
    created_at_ms: u64,
}

#[derive(Default)]
struct SessionTable {
    sessions: HashMap<String, SessionRecord>,
    /// In-flight `Open` reservations keyed by `repo_path` so concurrent opens
    /// cannot exceed `max_sessions` or `max_sessions_per_repo`.
    pending_opens: HashMap<String, usize>,
}

impl SessionTable {
    fn total_reserved(&self) -> usize {
        self.sessions.len() + self.pending_opens.values().sum::<usize>()
    }

    fn repo_reserved(&self, repo: &str) -> usize {
        let active = self
            .sessions
            .values()
            .filter(|r| r.repo_path == repo)
            .count();
        let pending = self.pending_opens.get(repo).copied().unwrap_or(0);
        active + pending
    }

    fn release_pending(&mut self, repo: &str) {
        if let Some(count) = self.pending_opens.get_mut(repo) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.pending_opens.remove(repo);
            }
        }
    }
}

struct OpenSlotGuard<'a> {
    table: &'a Mutex<SessionTable>,
    repo: String,
    armed: bool,
}

impl Drop for OpenSlotGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
            tbl.release_pending(&self.repo);
        }
    }
}

impl SessionRecord {
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            session_id: self.session_id.clone(),
            repo_path: self.repo_path.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            created_at_ms: self.created_at_ms,
        }
    }
}

struct DaemonState {
    backend: Arc<dyn BrowserBackend>,
    table: Mutex<SessionTable>,
    next_seq: AtomicU64,
    last_activity: Mutex<Instant>,
    max_sessions: usize,
    max_sessions_per_repo: usize,
    shutdown: AtomicBool,
}

impl DaemonState {
    fn new(
        backend: Arc<dyn BrowserBackend>,
        max_sessions: usize,
        max_sessions_per_repo: usize,
    ) -> Self {
        Self {
            backend,
            table: Mutex::new(SessionTable::default()),
            next_seq: AtomicU64::new(1),
            last_activity: Mutex::new(Instant::now()),
            max_sessions,
            max_sessions_per_repo,
            shutdown: AtomicBool::new(false),
        }
    }

    fn touch(&self) {
        if let Ok(mut ts) = self.last_activity.lock() {
            *ts = Instant::now();
        }
    }

    fn canonicalize_repo(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("repo_path must not be empty".to_string());
        }
        let path = Path::new(trimmed);
        if !path.is_absolute() {
            return Err(format!("repo_path must be an absolute path: {trimmed:?}"));
        }
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(canonical.to_string_lossy().into_owned())
    }

    fn validate_owner(owner_key: &str) -> Result<String, String> {
        let trimmed = owner_key.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err("owner_key must be 1..=128 bytes".to_string());
        }
        Ok(trimmed.to_string())
    }

    fn record_owner_is_dead(rec: &SessionRecord) -> bool {
        if owner_is_dead(&rec.owner_key) {
            return true;
        }
        // For terminal-backed sessions (`term:<sid>:<hex>`), `owner_is_dead`
        // cannot inspect the terminal key directly, so fall back to checking
        // the originating MCP server process PID when recorded.
        if rec.owner_key.starts_with("term:") {
            if let Some(pid) = rec.owner_pid {
                return owner_is_dead(&format!("mcp-{pid}"));
            }
        }
        false
    }

    /// Reaps any session whose owner process has exited or whose backend handle
    /// is no longer alive (e.g. after a Chrome restart). Returns the number of
    /// reaped sessions.
    fn reap_dead_owners(&self) -> usize {
        let orphaned: Vec<(String, String)> = {
            let mut tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
            let dead_ids: Vec<String> = tbl
                .sessions
                .iter()
                .filter(|(_, rec)| {
                    Self::record_owner_is_dead(rec)
                        || !self.backend.is_handle_alive(&rec.backend_handle)
                })
                .map(|(id, _)| id.clone())
                .collect();
            let mut removed = Vec::with_capacity(dead_ids.len());
            for id in dead_ids {
                if let Some(rec) = tbl.sessions.remove(&id) {
                    removed.push((id, rec.backend_handle));
                }
            }
            removed
        };
        let count = orphaned.len();
        for (sid, handle) in orphaned {
            log::info!(target: "browserd", "reaping orphaned browser session {sid}");
            let _ = self.backend.close_context(&handle);
        }
        count
    }

    fn close_all(&self) {
        let handles: Vec<String> = {
            let mut tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
            tbl.sessions
                .drain()
                .map(|(_, rec)| rec.backend_handle)
                .collect()
        };
        for handle in handles {
            let _ = self.backend.close_context(&handle);
        }
    }

    fn is_idle(&self, idle_exit: Duration) -> bool {
        let empty = {
            let tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
            tbl.sessions.is_empty() && tbl.pending_opens.is_empty()
        };
        if !empty {
            return false;
        }
        self.last_activity
            .lock()
            .map(|ts| ts.elapsed() >= idle_exit)
            .unwrap_or(false)
    }

    fn lookup_owned(
        &self,
        session_id: &str,
        repo_path: &str,
        owner_key: &str,
    ) -> Result<SessionRecord, String> {
        validate_id(session_id).map_err(|_| SESSION_NOT_OWNED_REFUSAL.to_string())?;
        let tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = tbl.sessions.get(session_id) else {
            return Err(SESSION_NOT_OWNED_REFUSAL.to_string());
        };
        if rec.repo_path != repo_path || rec.owner_key != owner_key {
            return Err(SESSION_NOT_OWNED_REFUSAL.to_string());
        }
        Ok(rec.clone())
    }

    fn handle_request(&self, req: DaemonRequest) -> DaemonResponse {
        self.touch();
        match self.dispatch(req) {
            Ok(payload) => DaemonResponse::Ok { payload },
            Err(message) => DaemonResponse::Err { message },
        }
    }

    fn dispatch(&self, req: DaemonRequest) -> Result<Value, String> {
        match req {
            DaemonRequest::Ping => Ok(json!({
                "ok": true,
                "protocol": PROTOCOL,
                "pid": std::process::id(),
            })),
            DaemonRequest::Shutdown => {
                self.shutdown.store(true, Ordering::SeqCst);
                Ok(json!({ "ok": true, "shutting_down": true }))
            }
            DaemonRequest::Open {
                repo_path,
                owner_key,
                url,
                viewport_width,
                viewport_height,
                owner_pid,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                let checked_url = policy::check_loopback(url.trim())?.to_string();

                // Reap any dead owners or stale handles before reserving capacity.
                self.reap_dead_owners();
                let mut slot_guard = {
                    let mut tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
                    if tbl.total_reserved() >= self.max_sessions {
                        return Err(format!(
                            "browser daemon session limit reached (max {} concurrent sessions)",
                            self.max_sessions
                        ));
                    }
                    if tbl.repo_reserved(&repo) >= self.max_sessions_per_repo {
                        return Err(format!(
                            "worktree browser session limit reached (max {} per worktree)",
                            self.max_sessions_per_repo
                        ));
                    }
                    *tbl.pending_opens.entry(repo.clone()).or_insert(0) += 1;
                    OpenSlotGuard {
                        table: &self.table,
                        repo: repo.clone(),
                        armed: true,
                    }
                };

                let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
                let session_id = format!("brw-{}-{seq}", std::process::id());
                let vw = viewport_width
                    .unwrap_or(DEFAULT_VIEWPORT_WIDTH)
                    .clamp(320, 3840);
                let vh = viewport_height
                    .unwrap_or(DEFAULT_VIEWPORT_HEIGHT)
                    .clamp(240, 2160);

                let opened = self
                    .backend
                    .open_context(&session_id, &checked_url, vw, vh)?;
                let created_at_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);

                let record = SessionRecord {
                    session_id: session_id.clone(),
                    repo_path: repo.clone(),
                    owner_key: owner,
                    owner_pid,
                    backend_handle: opened.backend_handle,
                    url: opened.url.clone(),
                    title: opened.title.clone(),
                    viewport_width: opened.viewport_width,
                    viewport_height: opened.viewport_height,
                    created_at_ms,
                };
                let summary = record.summary();
                {
                    let mut tbl = self.table.lock().unwrap_or_else(|e| e.into_inner());
                    tbl.release_pending(&repo);
                    tbl.sessions.insert(session_id, record);
                    slot_guard.armed = false;
                }

                Ok(json!({
                    "ok": true,
                    "requested": true,
                    "backend": "daemon",
                    "session_id": summary.session_id,
                    "repo_path": summary.repo_path,
                    "url": summary.url,
                    "title": summary.title,
                    "viewport_width": summary.viewport_width,
                    "viewport_height": summary.viewport_height,
                }))
            }
            DaemonRequest::List {
                repo_path,
                owner_key,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                self.reap_dead_owners();

                let mut sessions: Vec<SessionSummary> = self
                    .table
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .sessions
                    .values()
                    .filter(|r| r.repo_path == repo && r.owner_key == owner)
                    .map(SessionRecord::summary)
                    .collect();
                sessions.sort_by_key(|s| s.created_at_ms);

                Ok(json!({
                    "ok": true,
                    "repo_path": repo,
                    "count": sessions.len(),
                    "sessions": sessions,
                }))
            }
            DaemonRequest::Inspect {
                repo_path,
                owner_key,
                session_id,
                params,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                let rec = self.lookup_owned(&session_id, &repo, &owner)?;
                let pick = self.backend.inspect(&rec.backend_handle, &params)?;
                let result = InspectResult {
                    session_id: rec.session_id,
                    repo_path: rec.repo_path,
                    pick,
                };
                let mut val = serde_json::to_value(result).map_err(|e| e.to_string())?;
                val["ok"] = json!(true);
                Ok(val)
            }
            DaemonRequest::Snapshot {
                repo_path,
                owner_key,
                session_id,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                let rec = self.lookup_owned(&session_id, &repo, &owner)?;
                let snap =
                    self.backend
                        .snapshot(&rec.session_id, &rec.repo_path, &rec.backend_handle)?;
                let mut val = serde_json::to_value(snap).map_err(|e| e.to_string())?;
                val["ok"] = json!(true);
                Ok(val)
            }
            DaemonRequest::Patch {
                repo_path,
                owner_key,
                session_id,
                selector,
                ops,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                let rec = self.lookup_owned(&session_id, &repo, &owner)?;
                if ops.is_empty() {
                    return Err("patch requires at least one declarative operation".to_string());
                }
                let res = self.backend.patch(
                    &rec.session_id,
                    &rec.repo_path,
                    &rec.backend_handle,
                    &selector,
                    &ops,
                )?;
                let mut val = serde_json::to_value(res).map_err(|e| e.to_string())?;
                val["ok"] = json!(true);
                Ok(val)
            }
            DaemonRequest::Close {
                repo_path,
                owner_key,
                session_id,
            } => {
                let repo = Self::canonicalize_repo(&repo_path)?;
                let owner = Self::validate_owner(&owner_key)?;
                let rec = self.lookup_owned(&session_id, &repo, &owner)?;
                // Dispose in the backend before removing the record so a failed
                // Chrome disposal retains the handle for retry or reaping.
                self.backend.close_context(&rec.backend_handle)?;
                self.table
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .sessions
                    .remove(&rec.session_id);
                Ok(json!({
                    "ok": true,
                    "closed": true,
                    "session_id": rec.session_id,
                    "repo_path": rec.repo_path,
                }))
            }
        }
    }
}

fn acquire_lock(dir: &Path) -> Result<Option<File>, String> {
    private_dir(dir)?;
    let lock_path = dir.join(lock_name(PROTOCOL));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("open {}: {e}", lock_path.display()))?;
    // SAFETY: `file` is a valid open file descriptor owned for the duration of the daemon.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(format!("flock {}: {err}", lock_path.display()))
    }
}

fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() }
}

fn handle_connection(mut stream: UnixStream, state: &Arc<DaemonState>, expected_uid: u32) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    if peer_uid(&stream) != Some(expected_uid) {
        log::warn!(target: "browserd", "refused connection from mismatched peer UID");
        return;
    }

    let hello = Hello {
        protocol: PROTOCOL,
        pid: std::process::id(),
    };
    if write_frame(&mut stream, &hello).is_err() {
        return;
    }

    let Ok(read_clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_clone);
    let req: DaemonRequest = match read_frame(&mut reader) {
        Ok(r) => r,
        Err(msg) => {
            let _ = write_frame(&mut stream, &DaemonResponse::Err { message: msg });
            return;
        }
    };
    let resp = state.handle_request(req);
    let _ = write_frame(&mut stream, &resp);
}

/// Handle to an in-process browser daemon server (primarily for integration tests).
pub struct RunningServer {
    state: Arc<DaemonState>,
    sock_path: PathBuf,
    accept_thread: Option<JoinHandle<()>>,
    reap_thread: Option<JoinHandle<()>>,
    _lock: File,
}

impl RunningServer {
    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.reap_thread.take() {
            let _ = t.join();
        }
        self.state.close_all();
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Starts a `waylode-browserd` server in background threads using a custom backend.
pub fn start_in_process(
    cfg: ServeConfig,
    backend: Arc<dyn BrowserBackend>,
) -> Result<RunningServer, String> {
    let Some(lock) = acquire_lock(&cfg.dir)? else {
        return Err(format!(
            "another waylode-browserd already owns {}",
            cfg.dir.display()
        ));
    };
    let sock_path = cfg.dir.join(socket_name(PROTOCOL));
    let listener = bind_private(&sock_path, "browser daemon socket")?;
    let state = Arc::new(DaemonState::new(
        backend,
        cfg.max_sessions,
        cfg.max_sessions_per_repo,
    ));

    let reap_state = Arc::clone(&state);
    let reap_interval = cfg.reap_interval.max(Duration::from_millis(25));
    let reap_thread = std::thread::Builder::new()
        .name("waylode-browserd-reaper".into())
        .spawn(move || {
            while !reap_state.shutdown.load(Ordering::SeqCst) {
                std::thread::sleep(reap_interval);
                if reap_state.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                reap_state.reap_dead_owners();
            }
        })
        .map_err(|e| format!("spawn reaper thread: {e}"))?;

    let accept_state = Arc::clone(&state);
    let idle_exit = cfg.idle_exit;
    let uid = current_uid();
    let accept_thread = std::thread::Builder::new()
        .name("waylode-browserd-accept".into())
        .spawn(move || accept_loop(listener, accept_state, idle_exit, uid))
        .map_err(|e| format!("spawn accept thread: {e}"))?;

    Ok(RunningServer {
        state,
        sock_path,
        accept_thread: Some(accept_thread),
        reap_thread: Some(reap_thread),
        _lock: lock,
    })
}

fn accept_loop(
    listener: UnixListener,
    state: Arc<DaemonState>,
    idle_exit: Duration,
    expected_uid: u32,
) {
    loop {
        if state.shutdown.load(Ordering::SeqCst) || state.is_idle(idle_exit) {
            state.shutdown.store(true, Ordering::SeqCst);
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let st = Arc::clone(&state);
                std::thread::spawn(move || handle_connection(stream, &st, expected_uid));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                log::warn!(target: "browserd", "accept error: {e}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Runs `waylode-browserd` in the foreground until idle exit or shutdown signal.
pub fn serve(cfg: ServeConfig) -> i32 {
    let lock = match acquire_lock(&cfg.dir) {
        Ok(Some(f)) => f,
        Ok(None) => {
            eprintln!(
                "waylode-browserd: another daemon already serves protocol {PROTOCOL} in {}",
                cfg.dir.display()
            );
            return exit_code::ALREADY_RUNNING;
        }
        Err(e) => {
            eprintln!("waylode-browserd: {e}");
            return exit_code::FAILED;
        }
    };

    let backend: Arc<dyn BrowserBackend> = match CdpBackend::new(cfg.chrome_binary.clone()) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            eprintln!("waylode-browserd: {e}");
            return exit_code::FAILED;
        }
    };

    let sock_path = cfg.dir.join(socket_name(PROTOCOL));
    let listener = match bind_private(&sock_path, "browser daemon socket") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("waylode-browserd: {e}");
            return exit_code::FAILED;
        }
    };

    let state = Arc::new(DaemonState::new(
        backend,
        cfg.max_sessions,
        cfg.max_sessions_per_repo,
    ));

    let reap_state = Arc::clone(&state);
    let reap_interval = cfg.reap_interval.max(Duration::from_millis(50));
    let reap_thread = std::thread::Builder::new()
        .name("waylode-browserd-reaper".into())
        .spawn(move || {
            while !reap_state.shutdown.load(Ordering::SeqCst) {
                std::thread::sleep(reap_interval);
                if reap_state.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                reap_state.reap_dead_owners();
            }
        })
        .ok();

    let uid = current_uid();
    accept_loop(listener, Arc::clone(&state), cfg.idle_exit, uid);
    state.shutdown.store(true, Ordering::SeqCst);
    if let Some(t) = reap_thread {
        let _ = t.join();
    }
    state.close_all();
    let _ = std::fs::remove_file(&sock_path);
    drop(lock);
    exit_code::OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::daemon::cdp::MockBackend;
    use crate::browser::daemon::client;
    use crate::browser::patch::build_patch_ops;

    #[test]
    fn enforces_worktree_and_owner_isolation_and_caps() {
        let profile = tempfile::Builder::new().prefix("wbd").tempdir().unwrap();
        let repo_a = tempfile::Builder::new().prefix("repoa").tempdir().unwrap();
        let repo_b = tempfile::Builder::new().prefix("repob").tempdir().unwrap();
        let repo_a_str = repo_a.path().to_string_lossy().into_owned();
        let repo_b_str = repo_b.path().to_string_lossy().into_owned();
        let owner_a = format!("mcp-{}", std::process::id());

        let mut cfg = ServeConfig::with_dir(profile.path().to_path_buf());
        cfg.max_sessions_per_repo = 2;
        cfg.reap_interval = Duration::from_millis(50);
        let server = start_in_process(cfg, Arc::new(MockBackend::default())).expect("start server");

        // Open session in repo A
        let opened = client::request_existing(
            profile.path(),
            &DaemonRequest::Open {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                url: "http://127.0.0.1:5173/".into(),
                viewport_width: None,
                viewport_height: None,
                owner_pid: Some(std::process::id()),
            },
        )
        .expect("open session");
        let sid = opened["session_id"].as_str().unwrap().to_string();

        // Cross-worktree inspect is refused uniformly
        let cross_repo = client::request_existing(
            profile.path(),
            &DaemonRequest::Inspect {
                repo_path: repo_b_str.clone(),
                owner_key: owner_a.clone(),
                session_id: sid.clone(),
                params: Default::default(),
            },
        );
        assert!(cross_repo.is_err(), "cross-worktree inspect must fail");

        // Cross-owner inspect is refused uniformly
        let cross_owner = client::request_existing(
            profile.path(),
            &DaemonRequest::Inspect {
                repo_path: repo_a_str.clone(),
                owner_key: "ext-other-caller".into(),
                session_id: sid.clone(),
                params: Default::default(),
            },
        );
        assert_eq!(cross_repo.unwrap_err(), cross_owner.unwrap_err());

        // Non-loopback URL is refused
        let remote = client::request_existing(
            profile.path(),
            &DaemonRequest::Open {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                url: "https://example.com/".into(),
                viewport_width: None,
                viewport_height: None,
                owner_pid: Some(std::process::id()),
            },
        );
        assert!(remote.unwrap_err().contains("loopback"));

        // Patch & inspect roundtrip
        let ops = build_patch_ops(
            Some(&["color: rgb(0, 128, 0)".into()]),
            Some(&["updated".into()]),
            None,
            Some("Patched Title"),
            Some(&["aria-label=Updated Heading".into()]),
            None,
        )
        .unwrap();
        let patched = client::request_existing(
            profile.path(),
            &DaemonRequest::Patch {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                session_id: sid.clone(),
                selector: "h1".into(),
                ops,
            },
        )
        .expect("patch");
        assert!(patched["text_updated"].as_bool().unwrap());

        let inspected = client::request_existing(
            profile.path(),
            &DaemonRequest::Inspect {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                session_id: sid.clone(),
                params: Default::default(),
            },
        )
        .expect("inspect");
        assert_eq!(inspected["pick"]["text"], "Patched Title");
        assert_eq!(inspected["pick"]["styles"]["color"], "rgb(0, 128, 0)");

        // Snapshot writes 0600 PNG
        let snap = client::request_existing(
            profile.path(),
            &DaemonRequest::Snapshot {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                session_id: sid.clone(),
            },
        )
        .expect("snapshot");
        let snap_path = PathBuf::from(snap["path"].as_str().unwrap());
        assert!(snap_path.is_file());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&snap_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_file(&snap_path);

        // Close removes session
        client::request_existing(
            profile.path(),
            &DaemonRequest::Close {
                repo_path: repo_a_str.clone(),
                owner_key: owner_a.clone(),
                session_id: sid,
            },
        )
        .expect("close");
        let listed = client::request_existing(
            profile.path(),
            &DaemonRequest::List {
                repo_path: repo_a_str,
                owner_key: owner_a,
            },
        )
        .expect("list");
        assert_eq!(listed["count"], 0);

        server.stop();
    }

    #[test]
    fn reaps_orphaned_sessions_when_owner_process_exits() {
        let profile = tempfile::Builder::new().prefix("wbr").tempdir().unwrap();
        let repo = tempfile::Builder::new().prefix("repor").tempdir().unwrap();
        let repo_str = repo.path().to_string_lossy().into_owned();

        // Spawn a short-lived child process so we have a guaranteed dead PID.
        let mut cmd = std::process::Command::new("true");
        let mut child = crate::procguard::LockedSpawn::spawn_locked(&mut cmd).expect("spawn true");
        let dead_pid = child.id();
        let _ = child.wait();
        let dead_owner = format!("mcp-{dead_pid}");
        assert!(
            owner_is_dead(&dead_owner),
            "dead_owner must be detected as dead"
        );

        let mut cfg = ServeConfig::with_dir(profile.path().to_path_buf());
        cfg.reap_interval = Duration::from_millis(40);
        let server = start_in_process(cfg, Arc::new(MockBackend::default())).expect("start server");

        let opened = client::request_existing(
            profile.path(),
            &DaemonRequest::Open {
                repo_path: repo_str.clone(),
                owner_key: dead_owner.clone(),
                url: "http://127.0.0.1:5173/".into(),
                viewport_width: None,
                viewport_height: None,
                owner_pid: Some(dead_pid),
            },
        )
        .expect("open");
        let sid = opened["session_id"].as_str().unwrap().to_string();

        // Also verify terminal-backed (`term:...`) sessions are reaped when their owner_pid exits.
        let opened_term = client::request_existing(
            profile.path(),
            &DaemonRequest::Open {
                repo_path: repo_str.clone(),
                owner_key: "term:sess-1:deadbeef01020304".into(),
                url: "http://127.0.0.1:5173/".into(),
                viewport_width: None,
                viewport_height: None,
                owner_pid: Some(dead_pid),
            },
        )
        .expect("open term session");
        let term_sid = opened_term["session_id"].as_str().unwrap().to_string();

        // Wait briefly for the periodic reaper to sweep the dead owner's sessions.
        std::thread::sleep(Duration::from_millis(160));

        let check = client::request_existing(
            profile.path(),
            &DaemonRequest::Inspect {
                repo_path: repo_str.clone(),
                owner_key: dead_owner,
                session_id: sid,
                params: Default::default(),
            },
        );
        assert!(
            check.is_err(),
            "orphaned session must be reaped automatically"
        );

        let check_term = client::request_existing(
            profile.path(),
            &DaemonRequest::Inspect {
                repo_path: repo_str,
                owner_key: "term:sess-1:deadbeef01020304".into(),
                session_id: term_sid,
                params: Default::default(),
            },
        );
        assert!(
            check_term.is_err(),
            "orphaned terminal-backed session must be reaped automatically"
        );

        server.stop();
    }
}
