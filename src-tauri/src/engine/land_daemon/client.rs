//! Thin RPC client for the local-socket land coordinator daemon.
//!
//! Used by both desktop (`cmd_worktree_merge_batch`) and `waylode-mcp`
//! (`waylode_worktree_merge_batch`) to submit batches to the single
//! authoritative coordinator socket, forward cooperative cancellation signals,
//! await per-lane outcomes, and query persisted WAL outcomes on reconnect.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::land_daemon::proto::{
    read_frame, write_frame, ClientFrame, JobStatus, ServerFrame, WireLandRequest, PROTOCOL,
};
use crate::engine::land_daemon::{default_dir, socket_path, BINARY, BINARY_ENV};
use crate::engine::land_queue::{global_land_queue, LandError, LandOutcome, LandRequest};

const START_DEADLINE: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Client configuration for connecting to (or auto-spawning) the coordinator.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub dir: PathBuf,
    pub binary: Option<PathBuf>,
    pub idle_exit: Option<Duration>,
    pub auto_spawn: bool,
}

impl ClientConfig {
    pub fn default_for_profile() -> Result<Self, String> {
        let dir =
            default_dir().ok_or_else(|| "application config directory unavailable".to_string())?;
        Ok(Self {
            dir,
            binary: None,
            idle_exit: None,
            auto_spawn: true,
        })
    }

    pub fn for_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            binary: None,
            idle_exit: None,
            auto_spawn: false,
        }
    }
}

/// Submits a batch of [`LandRequest`]s through the local-socket land
/// coordinator daemon (auto-spawning `wayloded --land-daemon` if needed).
///
/// If the coordinator binary is not installed beside the current executable
/// (e.g. inside an isolated `cargo test --lib` run where `wayloded` was not
/// compiled), falls back cleanly to the in-process `global_land_queue()`.
pub fn submit_batch_via_daemon(requests: Vec<LandRequest>) -> Vec<Result<LandOutcome, LandError>> {
    if requests.is_empty() {
        return Vec::new();
    }
    let Ok(config) = ClientConfig::default_for_profile() else {
        return global_land_queue().submit_batch_static(requests);
    };
    match submit_batch_with_config(&config, None, &requests) {
        Ok((_batch_id, outcomes)) => outcomes,
        Err(ClientConnectError::BinaryMissing(reason)) => {
            log::debug!(
                target: "land_daemon",
                "wayloded binary unavailable ({reason}); falling back to in-process LandQueueRegistry"
            );
            global_land_queue().submit_batch_static(requests)
        }
        Err(ClientConnectError::Transport(message)) => {
            log::warn!(
                target: "land_daemon",
                "land coordinator RPC failed: {message}"
            );
            vec![Err(LandError::Failed { message }); requests.len()]
        }
    }
}

/// Error returned when connecting to or communicating with the coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientConnectError {
    BinaryMissing(String),
    Transport(String),
}

impl std::fmt::Display for ClientConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BinaryMissing(m) | Self::Transport(m) => f.write_str(m),
        }
    }
}

/// Submits `requests` to the coordinator configured by `config`, forwarding
/// cooperative cancellation flags and returning `(batch_id, outcomes)`.
pub fn submit_batch_with_config(
    config: &ClientConfig,
    batch_id: Option<String>,
    requests: &[LandRequest],
) -> Result<(String, Vec<Result<LandOutcome, LandError>>), ClientConnectError> {
    let mut client = LandDaemonClient::connect_or_spawn(config)?;
    client
        .submit_batch(batch_id, requests)
        .map_err(ClientConnectError::Transport)
}

/// Connected RPC client to the local land coordinator daemon.
pub struct LandDaemonClient {
    #[cfg(unix)]
    stream: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    stream: std::fs::File,
    pub server_pid: u32,
    pub server_build: String,
}

impl LandDaemonClient {
    /// Connects to the coordinator, auto-spawning `wayloded --land-daemon` if
    /// `config.auto_spawn` is true and no coordinator is listening yet.
    pub fn connect_or_spawn(config: &ClientConfig) -> Result<Self, ClientConnectError> {
        if let Ok(client) = Self::connect_once(&config.dir, PROTOCOL) {
            return Ok(client);
        }
        if !config.auto_spawn {
            return Self::connect_once(&config.dir, PROTOCOL)
                .map_err(ClientConnectError::Transport);
        }

        let bin = resolve_daemon_binary(config.binary.as_deref())
            .ok_or_else(|| ClientConnectError::BinaryMissing(format!("{BINARY} not found")))?;
        spawn_daemon(&bin, &config.dir, config.idle_exit).map_err(ClientConnectError::Transport)?;

        let deadline = Instant::now() + START_DEADLINE;
        let mut last_err = String::from("timed out waiting for land coordinator socket");
        while Instant::now() < deadline {
            match Self::connect_once(&config.dir, PROTOCOL) {
                Ok(client) => return Ok(client),
                Err(err) => {
                    last_err = err;
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        Err(ClientConnectError::Transport(format!(
            "land coordinator did not become ready within {}ms: {last_err}",
            START_DEADLINE.as_millis()
        )))
    }

    /// Connects once with an explicit protocol version (useful for testing
    /// protocol mismatch rejection).
    pub fn connect_once(dir: &Path, protocol: u32) -> Result<Self, String> {
        #[cfg(unix)]
        let mut stream = {
            let path = socket_path(dir, PROTOCOL);
            let s = std::os::unix::net::UnixStream::connect(&path)
                .map_err(|e| format!("connect {}: {e}", path.display()))?;
            let _ = s.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
            let _ = s.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
            s
        };
        #[cfg(windows)]
        let mut stream = {
            let pipe = crate::engine::land_daemon::named_pipe_path(dir, PROTOCOL);
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&pipe)
                .map_err(|e| format!("open pipe {pipe}: {e}"))?
        };

        write_frame(
            &mut stream,
            &ClientFrame::Hello {
                protocol,
                build: env!("CARGO_PKG_VERSION").to_string(),
            },
        )
        .map_err(|e| format!("send Hello: {e}"))?;

        let reply: ServerFrame = read_frame(&mut stream)
            .map_err(|e| format!("read Hello reply: {e}"))?
            .ok_or_else(|| "coordinator closed connection during handshake".to_string())?;

        match reply {
            ServerFrame::Hello {
                ok: true,
                pid,
                build,
                ..
            } => {
                #[cfg(unix)]
                {
                    let _ = stream.set_read_timeout(None);
                    let _ = stream.set_write_timeout(None);
                }
                Ok(Self {
                    stream,
                    server_pid: pid,
                    server_build: build,
                })
            }
            ServerFrame::Hello {
                ok: false, error, ..
            } => Err(error.unwrap_or_else(|| "protocol handshake rejected".into())),
            other => Err(format!("unexpected handshake reply: {other:?}")),
        }
    }

    /// Sends `SubmitBatch` and returns `(batch_id, job_ids)` once the
    /// coordinator has persisted the batch to its WAL.
    pub fn submit_batch_async(
        &mut self,
        batch_id: Option<String>,
        requests: &[LandRequest],
    ) -> Result<(String, Vec<String>), String> {
        let wire_requests: Vec<WireLandRequest> =
            requests.iter().map(WireLandRequest::from).collect();
        write_frame(
            &mut self.stream,
            &ClientFrame::SubmitBatch {
                batch_id,
                requests: wire_requests,
            },
        )
        .map_err(|e| format!("send SubmitBatch: {e}"))?;

        let frame: ServerFrame = read_frame(&mut self.stream)
            .map_err(|e| format!("read Accepted: {e}"))?
            .ok_or_else(|| "coordinator closed connection before Accepted".to_string())?;
        match frame {
            ServerFrame::Accepted { batch_id, job_ids } => Ok((batch_id, job_ids)),
            ServerFrame::Error { message } => Err(message),
            other => Err(format!("unexpected frame waiting for Accepted: {other:?}")),
        }
    }

    /// Submits a batch, forwards any `req.cancel` signals to the coordinator,
    /// and awaits per-lane outcomes in input order.
    pub fn submit_batch(
        &mut self,
        batch_id: Option<String>,
        requests: &[LandRequest],
    ) -> Result<(String, Vec<Result<LandOutcome, LandError>>), String> {
        let (accepted_batch_id, job_ids) = self.submit_batch_async(batch_id, requests)?;
        let total = requests.len();
        let mut outcomes: Vec<Option<Result<LandOutcome, LandError>>> = vec![None; total];

        // Optional cancellation forwarder thread on Unix when any request carries a cancel token.
        let any_cancel = requests.iter().any(|r| r.cancel.is_some());
        let done_flag = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        let cancel_handle = if any_cancel {
            if let Ok(mut cancel_writer) = self.stream.try_clone() {
                let flags: Vec<(String, Option<Arc<AtomicBool>>)> = job_ids
                    .iter()
                    .cloned()
                    .zip(requests.iter().map(|r| r.cancel.clone()))
                    .collect();
                let done = Arc::clone(&done_flag);
                std::thread::Builder::new()
                    .name("land-client-cancel".into())
                    .spawn(move || {
                        let mut sent: Vec<bool> = vec![false; flags.len()];
                        while !done.load(Ordering::Acquire) {
                            let mut newly_canceled = Vec::new();
                            for (i, (jid, opt_flag)) in flags.iter().enumerate() {
                                if !sent[i] {
                                    if let Some(flag) = opt_flag {
                                        if flag.load(Ordering::Acquire) {
                                            sent[i] = true;
                                            newly_canceled.push(jid.clone());
                                        }
                                    }
                                }
                            }
                            if !newly_canceled.is_empty() {
                                let _ = write_frame(
                                    &mut cancel_writer,
                                    &ClientFrame::Cancel {
                                        job_ids: newly_canceled,
                                    },
                                );
                            }
                            std::thread::sleep(CANCEL_POLL_INTERVAL);
                        }
                    })
                    .ok()
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(not(unix))]
        let _ = any_cancel;

        let read_result: Result<(), String> = loop {
            match read_frame::<_, ServerFrame>(&mut self.stream) {
                Ok(Some(ServerFrame::Outcome { index, result, .. })) => {
                    if index < outcomes.len() {
                        outcomes[index] = Some(result);
                    }
                }
                Ok(Some(ServerFrame::BatchDone { .. })) => break Ok(()),
                Ok(Some(ServerFrame::Error { message })) => break Err(message),
                Ok(Some(other)) => {
                    break Err(format!("unexpected frame during batch stream: {other:?}"));
                }
                Ok(None) => break Err("coordinator closed connection mid-batch".into()),
                Err(e) => break Err(format!("read batch outcome: {e}")),
            }
        };

        done_flag.store(true, Ordering::Release);
        #[cfg(unix)]
        if let Some(handle) = cancel_handle {
            let _ = handle.join();
        }

        read_result?;

        let final_outcomes = outcomes
            .into_iter()
            .map(|opt| {
                opt.unwrap_or(Err(LandError::Failed {
                    message: "coordinator omitted lane outcome".into(),
                }))
            })
            .collect();
        Ok((accepted_batch_id, final_outcomes))
    }

    /// Sends explicit cancellation for `job_ids`.
    pub fn cancel(&mut self, job_ids: Vec<String>) -> Result<(), String> {
        write_frame(&mut self.stream, &ClientFrame::Cancel { job_ids })
            .map_err(|e| format!("send Cancel: {e}"))
    }

    /// Queries persisted WAL outcomes for `batch_id` (e.g. after reconnecting).
    pub fn query_batch(&mut self, batch_id: &str) -> Result<Vec<JobStatus>, String> {
        write_frame(
            &mut self.stream,
            &ClientFrame::QueryBatch {
                batch_id: batch_id.to_string(),
            },
        )
        .map_err(|e| format!("send QueryBatch: {e}"))?;
        match read_frame::<_, ServerFrame>(&mut self.stream)
            .map_err(|e| format!("read QueryBatch: {e}"))?
        {
            Some(ServerFrame::JobStatuses { jobs }) => Ok(jobs),
            Some(ServerFrame::Error { message }) => Err(message),
            other => Err(format!("unexpected QueryBatch reply: {other:?}")),
        }
    }

    /// Queries persisted WAL outcomes for specific `job_ids`.
    pub fn query_outcomes(&mut self, job_ids: Vec<String>) -> Result<Vec<JobStatus>, String> {
        write_frame(&mut self.stream, &ClientFrame::QueryOutcomes { job_ids })
            .map_err(|e| format!("send QueryOutcomes: {e}"))?;
        match read_frame::<_, ServerFrame>(&mut self.stream)
            .map_err(|e| format!("read QueryOutcomes: {e}"))?
        {
            Some(ServerFrame::JobStatuses { jobs }) => Ok(jobs),
            Some(ServerFrame::Error { message }) => Err(message),
            other => Err(format!("unexpected QueryOutcomes reply: {other:?}")),
        }
    }

    /// Asks an idle coordinator to retire cleanly.
    pub fn retire(&mut self) -> Result<(bool, usize), String> {
        write_frame(&mut self.stream, &ClientFrame::Retire)
            .map_err(|e| format!("send Retire: {e}"))?;
        match read_frame::<_, ServerFrame>(&mut self.stream)
            .map_err(|e| format!("read Retire: {e}"))?
        {
            Some(ServerFrame::Retired { ok, active_jobs }) => Ok((ok, active_jobs)),
            Some(ServerFrame::Error { message }) => Err(message),
            other => Err(format!("unexpected Retire reply: {other:?}")),
        }
    }
}

fn resolve_daemon_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Some(env_path) = std::env::var_os(BINARY_ENV) {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe_name = if cfg!(windows) {
        format!("{BINARY}.exe")
    } else {
        BINARY.to_string()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(&exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
            // In `cargo test`, `current_exe()` is inside `target/debug/deps/`.
            if dir.file_name().is_some_and(|n| n == "deps") {
                if let Some(parent) = dir.parent() {
                    let up = parent.join(&exe_name);
                    if up.is_file() {
                        return Some(up);
                    }
                }
            }
        }
    }
    None
}

fn spawn_daemon(binary: &Path, dir: &Path, idle_exit: Option<Duration>) -> Result<(), String> {
    crate::fs_entry::ensure_private_dir(dir)?;
    let mut cmd = std::process::Command::new(binary);
    cmd.arg("--land-daemon")
        .arg("--dir")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(idle) = idle_exit {
        cmd.arg("--idle-exit-ms").arg(idle.as_millis().to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Detach into its own session so the coordinator outlives the spawning
        // desktop window or MCP client process.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    crate::procguard::with_inheritance_lock(|| cmd.spawn())
        .map_err(|e| format!("spawn {} --land-daemon: {e}", binary.display()))?;
    Ok(())
}

// Keep unused-import lints quiet across platforms.
#[allow(dead_code)]
fn _assert_io_traits<T: Read + Write>(_: &T) {}
