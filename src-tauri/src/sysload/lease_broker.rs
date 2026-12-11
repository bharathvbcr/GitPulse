//! In-process local IPC lease coordinator (`waylode` and `wayloded`).
//!
//! Replaces the legacy POSIX `fcntl(F_SETLK)` lock-file and directory-polling
//! engine with a single per-user local IPC broker:
//!
//! * **Unix (macOS & Linux):** per-user Unix domain socket (`<config>/lease.sock`)
//!   bound via [`crate::local_socket::bind_private`] (`0700` directory, no
//!   symlinks, `0600` socket) with peer UID verification on every connection.
//! * **Windows:** per-user Windows Named Pipe
//!   (`\\.\pipe\waylode-lease-<hash>`) with `reject_remote_clients(true)` and
//!   per-user access controls.
//!
//! Each active slot grant is bound to its open IPC connection. When a build
//! exits or crashes, the OS closes the stream, the broker observes EOF
//! immediately, frees the slot, and wakes the next queued waiter without
//! polling.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Notify};

use super::lease::{
    self, capacity, may_take, order, LeaseCapacity, LeaseHolder, LeaseRecord, LeaseWaiter, Load,
    SLOT_FILES,
};
use super::{Clock, PublishedVerdict, Tier};

/// Unix domain socket file name inside `<config_dir>`.
pub const SOCKET_NAME: &str = "lease.sock";

/// Maximum serialized NDJSON line accepted by the broker or client.
const MAX_LINE_BYTES: usize = 32 * 1024;

/// Default connect + handshake timeout for wrapper clients. Kept under 200 ms
/// so an offline or wedged broker fails open immediately.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(150);

/// Default timeout for Health status queries to the local broker.
pub const DEFAULT_STATUS_TIMEOUT: Duration = Duration::from_millis(200);

/// How often the broker re-evaluates queued waiters for `wait_max`,
/// `wait_hard`, `announce_ms`, and load/steward changes (only while waiters
/// are present; 0% CPU when idle).
const WAITER_TICK_INTERVAL: Duration = Duration::from_millis(50);

/// Maximum concurrent connections accepted by the broker.
const MAX_CONCURRENT_CONNECTIONS: usize = 256;

/// Platform-specific local IPC address for a given Waylode config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    #[cfg(unix)]
    pub path: PathBuf,
    #[cfg(windows)]
    pub pipe_name: String,
    #[cfg(not(any(unix, windows)))]
    pub path: PathBuf,
}

impl Endpoint {
    pub fn for_config(config_dir: &Path) -> Self {
        #[cfg(unix)]
        {
            Self {
                path: config_dir.join(SOCKET_NAME),
            }
        }
        #[cfg(windows)]
        {
            Self {
                pipe_name: windows_pipe_name(config_dir),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self {
                path: config_dir.join(SOCKET_NAME),
            }
        }
    }

    pub fn display(&self) -> String {
        #[cfg(unix)]
        {
            self.path.display().to_string()
        }
        #[cfg(windows)]
        {
            self.pipe_name.clone()
        }
        #[cfg(not(any(unix, windows)))]
        {
            self.path.display().to_string()
        }
    }
}

/// Computes a deterministic per-user, per-config-dir Windows Named Pipe path.
#[cfg(any(windows, test))]
pub fn windows_pipe_name(config_dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(user.as_bytes());
    hasher.update(b"\0");
    hasher.update(config_dir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-lease-{hex}")
}

/// Policy parameters sent by a wrapper client when requesting a build lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquirePolicy {
    pub slots: u32,
    pub wait_max_ms: u64,
    pub wait_hard_ms: u64,
    pub announce_ms: u64,
}

/// NDJSON request from a client to the lease broker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Acquire {
        record: Box<LeaseRecord>,
        policy: AcquirePolicy,
    },
    Status,
}

/// NDJSON response / notification from the lease broker to a client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BrokerMessage {
    Waiting {
        rank: usize,
        queued: usize,
        holders: Vec<LeaseHolder>,
        overflow: Option<LeaseHolder>,
        capacity: LeaseCapacity,
        now_mono_ns: u64,
    },
    Granted {
        slot: usize,
        overflow: bool,
        waited_ms: u64,
        capacity: LeaseCapacity,
    },
    GaveUp {
        waited_ms: u64,
    },
    Status {
        holders: Vec<LeaseHolder>,
        overflow: Option<LeaseHolder>,
        waiters: Vec<LeaseWaiter>,
        capacity: LeaseCapacity,
        now_mono_ns: u64,
    },
    Error {
        message: String,
    },
}

/// Live snapshot returned by [`query_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerStatus {
    pub holders: Vec<LeaseHolder>,
    pub overflow: Option<LeaseHolder>,
    pub waiters: Vec<LeaseWaiter>,
    pub capacity: LeaseCapacity,
    pub now_mono_ns: u64,
}

/// External inputs read by the broker while scheduling build slots.
pub trait BrokerPorts: Send + Sync + 'static {
    fn load(&self) -> Load;
    fn configured_slots(&self) -> u32;
    fn steward_refusal(&self, cwd: &str) -> Option<String>;
    fn now_ns(&self) -> u64;
}

/// Production ports reading live governor verdicts, settings, and Manvi steward
/// state scoped to a specific Waylode config directory.
pub struct LiveBrokerPorts {
    config_dir: PathBuf,
}

impl LiveBrokerPorts {
    pub fn new(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }
}

impl BrokerPorts for LiveBrokerPorts {
    fn load(&self) -> Load {
        let report = crate::sysload::governor_report();
        if report.verdict.sensor.governs() {
            return Load::Verdict(PublishedVerdict::of(&report.verdict));
        }
        // In `wayloded` (where the desktop app's in-process sampler is not
        // running), fall back to the published host-load snapshot on disk.
        match crate::hooks::load_gate::availability_in(&self.config_dir) {
            crate::hooks::load_gate::Availability::Verdict { verdict, .. } => {
                Load::Verdict(verdict)
            }
            crate::hooks::load_gate::Availability::Unavailable(why) => {
                if why.is_empty() {
                    Load::Unknown(report.verdict.message)
                } else {
                    Load::Unknown(why)
                }
            }
        }
    }

    fn configured_slots(&self) -> u32 {
        crate::tool_config::host_load_leases().slots
    }

    fn steward_refusal(&self, cwd: &str) -> Option<String> {
        crate::harness::steward::active_throttle_for_cwd_in(&self.config_dir, cwd)
            .as_ref()
            .map(crate::hooks::lease_wrapper::steward_refusal_note)
    }

    fn now_ns(&self) -> u64 {
        Clock::now().mono_ns
    }
}

#[derive(Debug, Clone)]
struct ActiveHolder {
    client_id: u64,
    slot: usize,
    record: LeaseRecord,
}

struct PendingWaiter {
    client_id: u64,
    name: String,
    record: LeaseRecord,
    policy: AcquirePolicy,
    started_ns: u64,
    last_announced_ns: Option<u64>,
    tx: mpsc::UnboundedSender<BrokerMessage>,
}

/// Pure in-memory coordinator state guarded by a mutex inside the broker.
pub(crate) struct BrokerCore {
    next_id: u64,
    holders: Vec<ActiveHolder>,
    overflow: Option<ActiveHolder>,
    waiters: Vec<PendingWaiter>,
}

impl BrokerCore {
    pub(crate) fn new() -> Self {
        Self {
            next_id: 1,
            holders: Vec::new(),
            overflow: None,
            waiters: Vec::new(),
        }
    }

    fn has_waiters(&self) -> bool {
        !self.waiters.is_empty()
    }

    fn lowest_free_slot(&self) -> Option<usize> {
        (1..=SLOT_FILES).find(|slot| !self.holders.iter().any(|h| h.slot == *slot))
    }

    fn lease_holders(&self) -> Vec<LeaseHolder> {
        self.holders
            .iter()
            .map(|h| LeaseHolder {
                slot: h.slot,
                pid: h.record.pid,
                record: Some(h.record.clone()),
            })
            .collect()
    }

    fn lease_overflow(&self) -> Option<LeaseHolder> {
        self.overflow.as_ref().map(|h| LeaseHolder {
            slot: 0,
            pid: h.record.pid,
            record: Some(h.record.clone()),
        })
    }

    fn ordered_waiters(&self, holders: &[LeaseHolder]) -> Vec<LeaseWaiter> {
        let mut waiters: Vec<LeaseWaiter> = self
            .waiters
            .iter()
            .map(|w| LeaseWaiter {
                name: w.name.clone(),
                record: w.record.clone(),
            })
            .collect();
        order(&mut waiters, holders);
        waiters
    }

    pub(crate) fn enqueue(
        &mut self,
        record: LeaseRecord,
        policy: AcquirePolicy,
        tx: mpsc::UnboundedSender<BrokerMessage>,
        ports: &dyn BrokerPorts,
    ) -> u64 {
        let client_id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let now = ports.now_ns();
        let mut bounded = record.bounded();
        if bounded.enqueued_mono_ns == 0 {
            bounded.enqueued_mono_ns = now;
        }
        let name = format!(
            "{:020}-{}-{client_id}",
            bounded.enqueued_mono_ns, bounded.pid
        );
        self.waiters.push(PendingWaiter {
            client_id,
            name,
            record: bounded,
            policy,
            started_ns: now,
            last_announced_ns: None,
            tx,
        });
        self.schedule(ports);
        client_id
    }

    pub(crate) fn release(&mut self, client_id: u64, ports: &dyn BrokerPorts) {
        let mut changed = false;
        let before_holders = self.holders.len();
        self.holders.retain(|h| h.client_id != client_id);
        if self.holders.len() != before_holders {
            changed = true;
        }
        if self
            .overflow
            .as_ref()
            .is_some_and(|h| h.client_id == client_id)
        {
            self.overflow = None;
            changed = true;
        }
        let before_waiters = self.waiters.len();
        self.waiters.retain(|w| w.client_id != client_id);
        if self.waiters.len() != before_waiters {
            changed = true;
        }
        if changed {
            self.schedule(ports);
        }
    }

    pub(crate) fn tick(&mut self, ports: &dyn BrokerPorts) {
        if !self.waiters.is_empty() {
            self.schedule(ports);
        }
    }

    pub(crate) fn snapshot(&self, ports: &dyn BrokerPorts) -> BrokerStatus {
        let load = ports.load();
        let cap = capacity(ports.configured_slots(), &load);
        let holders = self.lease_holders();
        let overflow = self.lease_overflow();
        let waiters = self.ordered_waiters(&holders);
        BrokerStatus {
            holders,
            overflow,
            waiters,
            capacity: cap,
            now_mono_ns: ports.now_ns(),
        }
    }

    fn effective_capacity(
        &self,
        configured: u32,
        cwd: &str,
        load: &Load,
        ports: &dyn BrokerPorts,
    ) -> LeaseCapacity {
        let mut cap = capacity(configured, load);
        if let Some(note) = ports.steward_refusal(cwd) {
            cap = LeaseCapacity {
                configured: cap.configured,
                slots: 0,
                refuses: true,
                tier: Some(Tier::Severe),
                note: Some(note),
            };
        }
        cap
    }

    pub(crate) fn schedule(&mut self, ports: &dyn BrokerPorts) {
        if self.waiters.is_empty() {
            return;
        }
        let load = ports.load();
        let now = ports.now_ns();

        // Remove waiters whose client channels have already closed.
        self.waiters.retain(|w| !w.tx.is_closed());
        if self.waiters.is_empty() {
            return;
        }

        // Order waiters by (priority, held_by_session, enqueued_mono_ns, pid).
        let holders_snapshot = self.lease_holders();
        let ordered = self.ordered_waiters(&holders_snapshot);
        let order_rank: std::collections::HashMap<String, usize> = ordered
            .iter()
            .enumerate()
            .map(|(i, w)| (w.name.clone(), i))
            .collect();
        self.waiters
            .sort_by_key(|w| order_rank.get(&w.name).copied().unwrap_or(usize::MAX));

        // Grant normal slots, overflow slots, or give-ups in service order.
        let waiters = std::mem::take(&mut self.waiters);
        let mut remaining = Vec::with_capacity(waiters.len());
        let mut eligible_rank = 0usize;
        for waiter in waiters {
            let cap =
                self.effective_capacity(waiter.policy.slots, &waiter.record.cwd, &load, ports);
            let waited_ms = now.saturating_sub(waiter.started_ns) / 1_000_000;
            let wait_hard_ms = waiter.policy.wait_hard_ms.max(waiter.policy.wait_max_ms);

            if !cap.refuses && may_take(eligible_rank, self.holders.len(), &cap) {
                if let Some(slot) = self.lowest_free_slot() {
                    let mut granted_record = waiter.record;
                    granted_record.granted_mono_ns = Some(now);
                    granted_record.tier_at_grant = cap.tier;
                    granted_record.verdict_unavailable_reason = match &load {
                        Load::Unknown(why) => Some(why.clone()),
                        Load::Verdict(_) => None,
                    };
                    granted_record.overflow = false;
                    let msg = BrokerMessage::Granted {
                        slot,
                        overflow: false,
                        waited_ms,
                        capacity: cap,
                    };
                    if waiter.tx.send(msg).is_ok() {
                        self.holders.push(ActiveHolder {
                            client_id: waiter.client_id,
                            slot,
                            record: granted_record,
                        });
                    }
                    continue;
                }
            }

            if cap.refuses {
                if waited_ms >= wait_hard_ms {
                    let _ = waiter.tx.send(BrokerMessage::GaveUp { waited_ms });
                    continue;
                }
            } else if waited_ms >= waiter.policy.wait_max_ms {
                if self.overflow.is_none() {
                    let mut granted_record = waiter.record;
                    granted_record.granted_mono_ns = Some(now);
                    granted_record.tier_at_grant = cap.tier;
                    granted_record.verdict_unavailable_reason = match &load {
                        Load::Unknown(why) => Some(why.clone()),
                        Load::Verdict(_) => None,
                    };
                    granted_record.overflow = true;
                    let msg = BrokerMessage::Granted {
                        slot: 0,
                        overflow: true,
                        waited_ms,
                        capacity: cap,
                    };
                    if waiter.tx.send(msg).is_ok() {
                        self.overflow = Some(ActiveHolder {
                            client_id: waiter.client_id,
                            slot: 0,
                            record: granted_record,
                        });
                    }
                    continue;
                } else if waited_ms >= wait_hard_ms {
                    let _ = waiter.tx.send(BrokerMessage::GaveUp { waited_ms });
                    continue;
                }
            }

            if !cap.refuses {
                eligible_rank += 1;
            }
            remaining.push(waiter);
        }
        self.waiters = remaining;

        // Send initial or periodic `Waiting` announcements to remaining waiters.
        if !self.waiters.is_empty() {
            let holders = self.lease_holders();
            let overflow = self.lease_overflow();
            let queued = self.waiters.len();
            for (rank, waiter) in self.waiters.iter_mut().enumerate() {
                let announce_ns = waiter.policy.announce_ms.saturating_mul(1_000_000);
                let due = match waiter.last_announced_ns {
                    None => true,
                    Some(at) => now.saturating_sub(at) >= announce_ns,
                };
                if due {
                    let cap = {
                        let mut c = capacity(waiter.policy.slots, &load);
                        if let Some(note) = ports.steward_refusal(&waiter.record.cwd) {
                            c = LeaseCapacity {
                                configured: c.configured,
                                slots: 0,
                                refuses: true,
                                tier: Some(Tier::Severe),
                                note: Some(note),
                            };
                        }
                        c
                    };
                    let _ = waiter.tx.send(BrokerMessage::Waiting {
                        rank,
                        queued,
                        holders: holders.clone(),
                        overflow: overflow.clone(),
                        capacity: cap,
                        now_mono_ns: now,
                    });
                    waiter.last_announced_ns = Some(now);
                }
            }
        }
    }
}

/// Handle to a running local IPC lease broker. Dropping it stops the broker
/// cleanly and removes the socket file (when owned by this process).
pub struct BrokerHandle {
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    endpoint: Endpoint,
    owns_endpoint: bool,
}

impl BrokerHandle {
    fn already_running(endpoint: Endpoint) -> Self {
        Self {
            shutdown: None,
            thread: None,
            endpoint,
            owns_endpoint: false,
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Whether this handle owns the listening endpoint (false when another
    /// Waylode process was already hosting the broker for this config dir).
    pub fn owns_endpoint(&self) -> bool {
        self.owns_endpoint
    }

    /// Stops the broker and waits for its background thread to exit.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        if self.owns_endpoint {
            let _ = std::fs::remove_file(&self.endpoint.path);
            self.owns_endpoint = false;
        }
    }
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Starts the local IPC lease broker for `config_dir` using live host-load and
/// steward ports.
pub fn start(config_dir: &Path) -> Result<BrokerHandle, String> {
    start_with_ports(
        config_dir,
        Arc::new(LiveBrokerPorts::new(config_dir.to_path_buf())),
    )
}

/// Starts the local IPC lease broker with injected [`BrokerPorts`] (for tests).
pub fn start_with_ports(
    config_dir: &Path,
    ports: Arc<dyn BrokerPorts>,
) -> Result<BrokerHandle, String> {
    let endpoint = Endpoint::for_config(config_dir);

    #[cfg(unix)]
    {
        // If another live broker is already listening on this socket (e.g.,
        // both `waylode` and `wayloded` are running), do not clobber it.
        if probe_unix_alive(&endpoint.path) {
            return Ok(BrokerHandle::already_running(endpoint));
        }
        let std_listener =
            crate::local_socket::bind_private(&endpoint.path, "build lease coordinator")?;
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let endpoint_clone = endpoint.clone();
        let thread = std::thread::Builder::new()
            .name("waylode-lease-broker".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::warn!(target: "leases", "lease broker runtime failed: {e}");
                        return;
                    }
                };
                rt.block_on(run_unix_server(std_listener, ports, shutdown_rx));
                let _ = std::fs::remove_file(&endpoint_clone.path);
            })
            .map_err(|e| format!("cannot start lease broker thread: {e}"))?;
        Ok(BrokerHandle {
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
            endpoint,
            owns_endpoint: true,
        })
    }

    #[cfg(windows)]
    {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<bool, String>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let pipe_name = endpoint.pipe_name.clone();
        let thread = std::thread::Builder::new()
            .name("waylode-lease-broker".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("lease broker runtime failed: {e}")));
                        return;
                    }
                };
                rt.block_on(run_windows_server(pipe_name, ports, ready_tx, shutdown_rx));
            })
            .map_err(|e| format!("cannot start lease broker thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(true)) => Ok(BrokerHandle {
                shutdown: Some(shutdown_tx),
                thread: Some(thread),
                endpoint,
                owns_endpoint: true,
            }),
            Ok(Ok(false)) => {
                let _ = thread.join();
                Ok(BrokerHandle::already_running(endpoint))
            }
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("lease broker thread exited before binding".into())
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = ports;
        Err("local IPC lease broker is not supported on this platform".into())
    }
}

#[cfg(unix)]
fn probe_unix_alive(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

struct SharedBroker {
    core: Mutex<BrokerCore>,
    ports: Arc<dyn BrokerPorts>,
    waiters_notify: Notify,
    active_connections: Arc<tokio::sync::Semaphore>,
}

impl SharedBroker {
    fn new(ports: Arc<dyn BrokerPorts>) -> Arc<Self> {
        Arc::new(Self {
            core: Mutex::new(BrokerCore::new()),
            ports,
            waiters_notify: Notify::new(),
            active_connections: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS)),
        })
    }
}

async fn run_waiter_ticker(
    shared: Arc<SharedBroker>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        let has_waiters = shared
            .core
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_waiters();
        if !has_waiters {
            tokio::select! {
                _ = shared.waiters_notify.notified() => {}
                _ = stop.changed() => break,
            }
            continue;
        }
        tokio::select! {
            _ = tokio::time::sleep(WAITER_TICK_INTERVAL) => {
                let mut core = shared
                    .core
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                core.tick(shared.ports.as_ref());
            }
            _ = stop.changed() => break,
        }
    }
}

async fn handle_connection<S>(shared: Arc<SharedBroker>, stream: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = tokio::io::BufReader::new(read_half);

    // Read the initial NDJSON request with a tight handshake deadline.
    let mut line = Vec::new();
    let read_res = tokio::time::timeout(Duration::from_secs(2), async {
        let mut total = 0usize;
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok::<_, std::io::Error>(false);
            }
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                if total + pos > MAX_LINE_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "request line exceeded limit",
                    ));
                }
                line.extend_from_slice(&chunk[..pos]);
                reader.consume(pos + 1);
                return Ok(true);
            }
            if total + chunk.len() > MAX_LINE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "request line exceeded limit",
                ));
            }
            line.extend_from_slice(chunk);
            total += chunk.len();
            let consumed = chunk.len();
            reader.consume(consumed);
        }
    })
    .await;

    let got_line = matches!(read_res, Ok(Ok(true)));
    if !got_line {
        return;
    }

    let request: ClientRequest = match serde_json::from_slice(&line) {
        Ok(req) => req,
        Err(e) => {
            let _ = write_json_line(
                &mut write_half,
                &BrokerMessage::Error {
                    message: format!("invalid lease request: {e}"),
                },
            )
            .await;
            return;
        }
    };

    match request {
        ClientRequest::Status => {
            let snap = shared
                .core
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot(shared.ports.as_ref());
            let _ = write_json_line(
                &mut write_half,
                &BrokerMessage::Status {
                    holders: snap.holders,
                    overflow: snap.overflow,
                    waiters: snap.waiters,
                    capacity: snap.capacity,
                    now_mono_ns: snap.now_mono_ns,
                },
            )
            .await;
        }
        ClientRequest::Acquire { record, policy } => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let client_id = {
                let mut core = shared
                    .core
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let id = core.enqueue(*record, policy, tx, shared.ports.as_ref());
                if core.has_waiters() {
                    shared.waiters_notify.notify_one();
                }
                id
            };

            // Keep the connection open while waiting and while holding the
            // slot. Any disconnect (normal close or process crash -> EOF) exits
            // this loop and releases the slot immediately.
            let mut eof_buf = [0u8; 64];
            let mut rx_open = true;
            loop {
                tokio::select! {
                    msg = rx.recv(), if rx_open => {
                        match msg {
                            Some(msg) => {
                                let terminal = matches!(
                                    msg,
                                    BrokerMessage::GaveUp { .. } | BrokerMessage::Error { .. }
                                );
                                if write_json_line(&mut write_half, &msg).await.is_err() || terminal {
                                    break;
                                }
                            }
                            None => {
                                // Waiter channel closed after delivering Granted; keep the
                                // connection open and wait for client EOF to release the slot.
                                rx_open = false;
                            }
                        }
                    }
                    read = reader.read(&mut eof_buf) => {
                        match read {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                // Ignore unexpected client bytes while holding.
                            }
                        }
                    }
                }
            }

            let mut core = shared
                .core
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            core.release(client_id, shared.ports.as_ref());
        }
    }
}

async fn write_json_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &BrokerMessage,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

#[cfg(unix)]
async fn run_unix_server(
    std_listener: std::os::unix::net::UnixListener,
    ports: Arc<dyn BrokerPorts>,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    let listener = match tokio::net::UnixListener::from_std(std_listener) {
        Ok(l) => l,
        Err(e) => {
            log::warn!(target: "leases", "lease broker failed to adopt unix listener: {e}");
            return;
        }
    };
    // SAFETY: geteuid has no preconditions and cannot fail.
    let my_uid = unsafe { libc::geteuid() };
    let shared = SharedBroker::new(ports);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let ticker = tokio::spawn(run_waiter_ticker(Arc::clone(&shared), stop_rx));

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let peer_ok = stream
                            .peer_cred()
                            .map(|cred| cred.uid() == my_uid)
                            .unwrap_or(false);
                        if !peer_ok {
                            continue;
                        }
                        let Ok(permit) = Arc::clone(&shared.active_connections).try_acquire_owned() else {
                            continue;
                        };
                        let shared_conn = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_connection(shared_conn, stream).await;
                        });
                    }
                    Err(e) => {
                        log::debug!(target: "leases", "lease broker accept error: {e}");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        }
    }

    let _ = stop_tx.send(true);
    let _ = ticker.await;
}

#[cfg(windows)]
async fn run_windows_server(
    pipe_name: String,
    ports: Arc<dyn BrokerPorts>,
    ready_tx: std::sync::mpsc::Sender<Result<bool, String>>,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = match ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&pipe_name)
    {
        Ok(s) => {
            let _ = ready_tx.send(Ok(true));
            s
        }
        Err(e)
            if e.raw_os_error() == Some(5) || e.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            // Another Waylode process already owns the first pipe instance.
            let _ = ready_tx.send(Ok(false));
            return;
        }
        Err(e) => {
            let _ = ready_tx.send(Err(format!(
                "cannot create lease named pipe {pipe_name}: {e}"
            )));
            return;
        }
    };

    let shared = SharedBroker::new(ports);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let ticker = tokio::spawn(run_waiter_ticker(Arc::clone(&shared), stop_rx));

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            connected = server.connect() => {
                if let Err(e) = connected {
                    log::debug!(target: "leases", "lease broker named pipe connect error: {e}");
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    continue;
                }
                let active_stream = server;
                match ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(&pipe_name)
                {
                    Ok(next) => server = next,
                    Err(e) => {
                        log::warn!(target: "leases", "lease broker failed to create next pipe instance: {e}");
                        break;
                    }
                }
                let Ok(permit) = Arc::clone(&shared.active_connections).try_acquire_owned() else {
                    continue;
                };
                let shared_conn = Arc::clone(&shared);
                tokio::spawn(async move {
                    let _permit = permit;
                    handle_connection(shared_conn, active_stream).await;
                });
            }
        }
    }

    let _ = stop_tx.send(true);
    let _ = ticker.await;
}

/* ── Synchronous IPC client (used by `waylode-hook` and Health) ─────────── */

#[cfg(unix)]
struct ClientStream(std::os::unix::net::UnixStream);

#[cfg(windows)]
struct ClientStream(std::fs::File);

#[cfg(not(any(unix, windows)))]
struct ClientStream;

impl ClientStream {
    fn connect(endpoint: &Endpoint, timeout: Duration) -> Result<Self, String> {
        #[cfg(unix)]
        {
            let stream = std::os::unix::net::UnixStream::connect(&endpoint.path).map_err(|e| {
                format!(
                    "build lease coordinator is unreachable at {} ({e})",
                    endpoint.path.display()
                )
            })?;
            let _ = stream.set_read_timeout(Some(timeout));
            let _ = stream.set_write_timeout(Some(timeout));
            Ok(Self(stream))
        }
        #[cfg(windows)]
        {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                match std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&endpoint.pipe_name)
                {
                    Ok(file) => return Ok(Self(file)),
                    // ERROR_PIPE_BUSY (231): retry briefly within the handshake budget.
                    Err(e) if e.raw_os_error() == Some(231) => {
                        if std::time::Instant::now() >= deadline {
                            return Err(format!(
                                "build lease coordinator timed out at {} (pipe busy)",
                                endpoint.pipe_name
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => {
                        return Err(format!(
                            "build lease coordinator is unreachable at {} ({e})",
                            endpoint.pipe_name
                        ));
                    }
                }
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (endpoint, timeout);
            Err("build lease coordinator is not supported on this platform".into())
        }
    }

    fn clear_read_timeout(&self) {
        #[cfg(unix)]
        {
            let _ = self.0.set_read_timeout(None);
        }
    }
}

impl std::io::Read for ClientStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(any(unix, windows))]
        {
            self.0.read(buf)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buf;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            ))
        }
    }
}

impl Write for ClientStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        #[cfg(any(unix, windows))]
        {
            self.0.write(buf)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buf;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            ))
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        #[cfg(any(unix, windows))]
        {
            self.0.flush()
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(())
        }
    }
}

/// Active build slot grant held over an open local IPC connection.
///
/// Dropping this value closes the IPC stream and immediately releases the slot
/// in the coordinator.
pub struct BrokerGrant {
    pub slot: usize,
    pub overflow: bool,
    pub waited: Duration,
    pub capacity: LeaseCapacity,
    _stream: ClientStream,
}

/// Outcome of requesting a build lease from the local IPC broker.
pub enum BrokerAcquireOutcome {
    Granted(BrokerGrant),
    GaveUp { waited: Duration },
}

fn send_request(stream: &mut ClientStream, req: &ClientRequest) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(req).map_err(|e| format!("encode lease request: {e}"))?;
    bytes.push(b'\n');
    stream
        .write_all(&bytes)
        .and_then(|()| stream.flush())
        .map_err(|e| format!("send lease request: {e}"))
}

fn read_message(reader: &mut BufReader<ClientStream>) -> Result<BrokerMessage, String> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("read lease broker reply: {e}"))?;
    if n == 0 {
        return Err("lease broker closed the connection".into());
    }
    if line.len() > MAX_LINE_BYTES {
        return Err("lease broker reply exceeded size limit".into());
    }
    serde_json::from_str(line.trim_end()).map_err(|e| format!("parse lease broker reply: {e}"))
}

/// Connects to the local IPC lease broker, requests a build slot, invokes
/// `on_waiting` for any queue status updates, and returns a [`BrokerGrant`]
/// holding the open connection until dropped.
pub fn acquire_via_ipc(
    config_dir: &Path,
    record: &LeaseRecord,
    policy: &AcquirePolicy,
    handshake_timeout: Duration,
    mut on_waiting: impl FnMut(&str),
) -> Result<BrokerAcquireOutcome, String> {
    let endpoint = Endpoint::for_config(config_dir);
    let mut stream = ClientStream::connect(&endpoint, handshake_timeout)?;
    send_request(
        &mut stream,
        &ClientRequest::Acquire {
            record: Box::new(record.clone()),
            policy: policy.clone(),
        },
    )?;

    let mut reader = BufReader::new(stream);
    let mut handshake_complete = false;
    loop {
        let msg = read_message(&mut reader)?;
        if !handshake_complete {
            handshake_complete = true;
            reader.get_ref().clear_read_timeout();
        }
        match msg {
            BrokerMessage::Waiting {
                rank,
                queued,
                holders,
                overflow,
                capacity,
                now_mono_ns,
            } => {
                let line = crate::hooks::lease_wrapper::waiting_line(
                    rank,
                    queued,
                    &holders,
                    overflow.as_ref(),
                    &capacity,
                    now_mono_ns,
                );
                on_waiting(&line);
            }
            BrokerMessage::Granted {
                slot,
                overflow,
                waited_ms,
                capacity,
            } => {
                let stream = reader.into_inner();
                return Ok(BrokerAcquireOutcome::Granted(BrokerGrant {
                    slot,
                    overflow,
                    waited: Duration::from_millis(waited_ms),
                    capacity,
                    _stream: stream,
                }));
            }
            BrokerMessage::GaveUp { waited_ms } => {
                return Ok(BrokerAcquireOutcome::GaveUp {
                    waited: Duration::from_millis(waited_ms),
                });
            }
            BrokerMessage::Error { message } => {
                return Err(format!("lease broker error: {message}"));
            }
            BrokerMessage::Status { .. } => {
                return Err("unexpected status reply during acquire".into());
            }
        }
    }
}

/// Queries live holders, waiters, overflow, and capacity from the local IPC
/// lease broker without touching any lock files.
pub fn query_status(config_dir: &Path, timeout: Duration) -> Result<BrokerStatus, String> {
    let endpoint = Endpoint::for_config(config_dir);
    let mut stream = ClientStream::connect(&endpoint, timeout)?;
    send_request(&mut stream, &ClientRequest::Status)?;
    let mut reader = BufReader::new(stream);
    match read_message(&mut reader)? {
        BrokerMessage::Status {
            holders,
            overflow,
            waiters,
            capacity,
            now_mono_ns,
        } => Ok(BrokerStatus {
            holders,
            overflow,
            waiters,
            capacity,
            now_mono_ns,
        }),
        BrokerMessage::Error { message } => Err(format!("lease broker error: {message}")),
        other => Err(format!(
            "unexpected lease broker reply to status: {other:?}"
        )),
    }
}

/// Helper for tests and Health: checks whether the broker is reachable.
pub fn is_reachable(config_dir: &Path) -> bool {
    query_status(config_dir, DEFAULT_STATUS_TIMEOUT).is_ok()
}

/// Re-export `lease::status` helper name for callers checking the endpoint path.
pub fn endpoint_for(config_dir: &Path) -> Endpoint {
    Endpoint::for_config(config_dir)
}

/// Suppress unused import warnings on platforms where `lease` helper items are
/// referenced conditionally.
const _: fn(&Path) -> PathBuf = lease::bin_dir;
