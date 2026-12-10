//! Local Unix-domain socket server for the `wayloded` storage broker.
//!
//! Multiple concurrent `waylode-mcp` sessions connect to this private (`0600`
//! inside `0700`) socket and speak `waylode-daemon/v1` NDJSON JSON-RPC against
//! a single shared [`StorageBroker`]. Every accepted peer is authenticated by
//! `local_socket::peer_uid` (fail-closed against any other UID).

#![cfg(unix)]

use super::broker::StorageBroker;
use super::{serve_streams_with_broker, DaemonConfig};
use crate::local_socket;
use std::io::{BufReader, BufWriter};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Default filename inside `daemon_lock::default_dir()` for the storage broker socket.
pub const BROKER_SOCKET_FILENAME: &str = "broker.sock";

/// Hard ceiling on simultaneous `waylode-mcp` client connections handled by one
/// `wayloded` process so a session storm cannot exhaust OS threads.
const MAX_CONCURRENT_CLIENTS: usize = 64;

/// How often the background maintenance thread checks for idle/departed handles.
const IDLE_TRIM_INTERVAL: Duration = Duration::from_secs(30);

/// How long a SQLite handle must be idle before `idle_trim::trim_sqlite_connection`
/// runs on it.
const IDLE_TRIM_THRESHOLD: Duration = Duration::from_secs(60);

/// Default socket path for the local `wayloded` storage broker.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("WAYLODE_BROKER_SOCKET") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    crate::daemon_lock::default_dir().map(|dir| dir.join(BROKER_SOCKET_FILENAME))
}

/// Running local Unix-domain socket broker server. Dropping it signals
/// shutdown and removes the socket file.
pub struct BrokerServer {
    socket_path: PathBuf,
    broker: Arc<StorageBroker>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    trim_thread: Option<JoinHandle<()>>,
}

impl BrokerServer {
    /// Binds a private Unix socket at `socket_path` and starts accepting
    /// `waylode-daemon/v1` NDJSON JSON-RPC connections backed by `broker`.
    pub fn start(
        socket_path: PathBuf,
        config: DaemonConfig,
        broker: Arc<StorageBroker>,
    ) -> Result<Self, String> {
        let listener = local_socket::bind_private(&socket_path, "wayloded storage broker")?;
        let expected_uid = effective_uid();
        let stop = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));

        let accept_stop = Arc::clone(&stop);
        let accept_broker = Arc::clone(&broker);
        let accept_clients = Arc::clone(&active_clients);
        let accept_thread = std::thread::Builder::new()
            .name("wayloded-broker-accept".into())
            .spawn(move || {
                while !accept_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            if local_socket::peer_uid(&stream) != Some(expected_uid) {
                                drop(stream);
                                continue;
                            }
                            let prev = accept_clients.fetch_add(1, Ordering::AcqRel);
                            if prev >= MAX_CONCURRENT_CLIENTS {
                                accept_clients.fetch_sub(1, Ordering::AcqRel);
                                drop(stream);
                                continue;
                            }
                            let client_cfg = config.clone();
                            let client_broker = Arc::clone(&accept_broker);
                            let client_counter = Arc::clone(&accept_clients);
                            let spawned = std::thread::Builder::new()
                                .name("wayloded-broker-client".into())
                                .spawn(move || {
                                    handle_client_stream(stream, &client_cfg, &client_broker);
                                    client_counter.fetch_sub(1, Ordering::AcqRel);
                                });
                            if spawned.is_err() {
                                accept_clients.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            if !accept_stop.load(Ordering::Acquire) {
                                log::warn!(target: "wayloded", "broker accept error: {e}");
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn broker accept thread: {e}"))?;

        let trim_stop = Arc::clone(&stop);
        let trim_broker = Arc::clone(&broker);
        let trim_thread = std::thread::Builder::new()
            .name("wayloded-broker-trim".into())
            .spawn(move || {
                let mut waited = Duration::ZERO;
                let step = Duration::from_millis(200);
                while !trim_stop.load(Ordering::Acquire) {
                    std::thread::sleep(step);
                    waited += step;
                    if waited >= IDLE_TRIM_INTERVAL {
                        waited = Duration::ZERO;
                        let _ = trim_broker.trim_idle(IDLE_TRIM_THRESHOLD);
                    }
                }
            })
            .map_err(|e| format!("spawn broker trim thread: {e}"))?;

        Ok(Self {
            socket_path,
            broker,
            stop,
            accept_thread: Some(accept_thread),
            trim_thread: Some(trim_thread),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn broker(&self) -> &Arc<StorageBroker> {
        &self.broker
    }

    /// Signals shutdown, joins background threads, and removes the socket file.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.trim_thread.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for BrokerServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client_stream(stream: UnixStream, config: &DaemonConfig, broker: &StorageBroker) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let reader = BufReader::new(stream);
    let writer = BufWriter::new(writer_stream);
    let _ = serve_streams_with_broker(reader, writer, config, broker);
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` is thread-safe and has no preconditions.
    unsafe { libc::geteuid() }
}
