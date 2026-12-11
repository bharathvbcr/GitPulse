//! Local-socket land coordinator daemon server.
//!
//! Hosts one authoritative [`LandQueueRegistry`] backed by [`LandWal`].
//! Multiple clients (desktop app + `waylode-mcp` instances) connect concurrently
//! over a user-private Unix domain socket (or Windows local named pipe) and
//! coalesce into the same 10ms AIMD batch window.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::engine::land_daemon::proto::{
    read_frame, write_frame, ClientFrame, ServerFrame, WireLandRequest, PROTOCOL,
};
use crate::engine::land_daemon::wal::{reconcile_already_landed, LandWal, PendingWalJob};
use crate::engine::land_daemon::{lock_path, socket_path, wal_path, DEFAULT_IDLE_EXIT};
use crate::engine::land_queue::{LandError, LandOutcome, LandQueueConfig, LandQueueRegistry};

/// Exit codes for `wayloded --land-daemon`.
pub mod exit_code {
    pub const IDLE: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const OCCUPIED: i32 = 3;
}

const HELLO_DEADLINE: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CONNECTIONS: usize = 128;

/// Configuration for [`serve`].
pub struct ServeConfig {
    pub dir: PathBuf,
    pub idle_exit: Duration,
    pub registry: Option<Arc<LandQueueRegistry>>,
    pub shutdown: Option<Arc<AtomicBool>>,
    /// Test-only override for expected peer UID so integration tests can verify
    /// unauthorized peer UID rejection on a live Unix socket.
    #[cfg(test)]
    pub expected_uid_override: Option<u32>,
}

impl ServeConfig {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            idle_exit: DEFAULT_IDLE_EXIT,
            registry: None,
            shutdown: None,
            #[cfg(test)]
            expected_uid_override: None,
        }
    }
}

struct CoordinatorState {
    registry: Arc<LandQueueRegistry>,
    wal: Arc<LandWal>,
    active_jobs: AtomicUsize,
    active_connections: AtomicUsize,
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    next_id: AtomicU64,
    retire_requested: AtomicBool,
    #[cfg(test)]
    expected_uid_override: Option<u32>,
}

impl CoordinatorState {
    fn next_batch_id(&self) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("lb-{}-{seq}", std::process::id())
    }

    fn next_job_id(&self) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("lj-{}-{seq}", std::process::id())
    }

    fn is_idle(&self) -> bool {
        self.active_jobs.load(Ordering::Acquire) == 0
            && self.active_connections.load(Ordering::Acquire) == 0
    }

    fn cancel_jobs(&self, job_ids: &[String]) {
        let map = self
            .cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for id in job_ids {
            if let Some(flag) = map.get(id) {
                flag.store(true, Ordering::Release);
            }
        }
    }

    /// Replays unfinished WAL entries on startup, reconciling commits already
    /// recorded in `land_identities` without duplicating them.
    fn recover_unfinished_wal(self: &Arc<Self>) {
        let pending = match self.wal.load_unfinished_jobs() {
            Ok(jobs) => jobs,
            Err(err) => {
                log::warn!(target: "land_daemon", "failed to load unfinished WAL jobs: {err}");
                return;
            }
        };
        if pending.is_empty() {
            return;
        }
        let mut to_replay: Vec<PendingWalJob> = Vec::new();
        for job in pending {
            if let Some(reconciled) = reconcile_already_landed(&job) {
                if let Err(err) = self.wal.mark_outcome(&job.job_id, &reconciled) {
                    log::warn!(
                        target: "land_daemon",
                        "failed to record reconciled WAL outcome for {}: {err}",
                        job.job_id
                    );
                }
            } else {
                to_replay.push(job);
            }
        }
        if to_replay.is_empty() {
            return;
        }
        self.active_jobs
            .fetch_add(to_replay.len(), Ordering::AcqRel);
        for job in to_replay {
            let state = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name(format!("land-wal-replay-{}", job.job_id))
                .spawn(move || {
                    let cancel = Arc::new(AtomicBool::new(false));
                    {
                        let mut map = state
                            .cancels
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        map.insert(job.job_id.clone(), Arc::clone(&cancel));
                    }
                    let req = job.request.into_land_request(Some(cancel));
                    let res = state.registry.submit(req);
                    if let Err(err) = state.wal.mark_outcome(&job.job_id, &res) {
                        log::warn!(
                            target: "land_daemon",
                            "failed to persist replayed WAL outcome for {}: {err}",
                            job.job_id
                        );
                    }
                    {
                        let mut map = state
                            .cancels
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        map.remove(&job.job_id);
                    }
                    state.active_jobs.fetch_sub(1, Ordering::AcqRel);
                });
        }
    }

    fn spawn_batch<W: Write + Send + 'static>(
        self: &Arc<Self>,
        batch_id: String,
        requests: Vec<WireLandRequest>,
        writer: Arc<Mutex<W>>,
    ) -> Result<(String, Vec<String>), String> {
        let mut jobs: Vec<(String, usize, WireLandRequest)> = Vec::with_capacity(requests.len());
        let mut job_ids: Vec<String> = Vec::with_capacity(requests.len());
        for (idx, req) in requests.into_iter().enumerate() {
            let job_id = self.next_job_id();
            job_ids.push(job_id.clone());
            jobs.push((job_id, idx, req));
        }

        // Persist to WAL before acknowledging client so crashes never lose work.
        self.wal.insert_batch(&batch_id, &jobs)?;

        let total = jobs.len();
        self.active_jobs.fetch_add(total, Ordering::AcqRel);
        let remaining = Arc::new(AtomicUsize::new(total));

        // Register cancellation flags before returning Accepted.
        let mut cancel_flags = Vec::with_capacity(total);
        {
            let mut map = self
                .cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (job_id, _, _) in &jobs {
                let flag = Arc::new(AtomicBool::new(false));
                map.insert(job_id.clone(), Arc::clone(&flag));
                cancel_flags.push(flag);
            }
        }

        // Acknowledge acceptance first so the client receives job_ids before any Outcome.
        {
            let mut w = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_frame(
                &mut *w,
                &ServerFrame::Accepted {
                    batch_id: batch_id.clone(),
                    job_ids: job_ids.clone(),
                },
            );
        }

        if total == 0 {
            let mut w = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_frame(
                &mut *w,
                &ServerFrame::BatchDone {
                    batch_id: batch_id.clone(),
                },
            );
            return Ok((batch_id, job_ids));
        }

        // Spawn one worker per lane so all lanes in this batch (and concurrent
        // batches from other clients) enter the registry within the 10ms window.
        for ((job_id, idx, wire_req), cancel) in jobs.into_iter().zip(cancel_flags) {
            let state = Arc::clone(self);
            let w_worker = Arc::clone(&writer);
            let rem_worker = Arc::clone(&remaining);
            let bid_worker = batch_id.clone();
            let jid_worker = job_id.clone();
            let spawn_res = std::thread::Builder::new()
                .name(format!("land-job-{idx}"))
                .spawn(move || {
                    let req = wire_req.into_land_request(Some(cancel));
                    let res: Result<LandOutcome, LandError> = state.registry.submit(req);

                    // Always persist terminal outcome to WAL even if client disconnected.
                    if let Err(err) = state.wal.mark_outcome(&jid_worker, &res) {
                        log::warn!(
                            target: "land_daemon",
                            "failed to persist WAL outcome for {jid_worker}: {err}"
                        );
                    }
                    {
                        let mut map = state
                            .cancels
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        map.remove(&jid_worker);
                    }

                    // Best-effort stream back to the client if still connected.
                    {
                        let mut w = w_worker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let _ = write_frame(
                            &mut *w,
                            &ServerFrame::Outcome {
                                job_id: jid_worker,
                                index: idx,
                                result: res,
                            },
                        );
                        if rem_worker.fetch_sub(1, Ordering::AcqRel) == 1 {
                            let _ = write_frame(
                                &mut *w,
                                &ServerFrame::BatchDone {
                                    batch_id: bid_worker,
                                },
                            );
                        }
                    }

                    state.active_jobs.fetch_sub(1, Ordering::AcqRel);
                });
            if let Err(err) = spawn_res {
                let fail = Err(LandError::Failed {
                    message: format!("failed to spawn coordinator worker: {err}"),
                });
                let _ = self.wal.mark_outcome(&job_id, &fail);
                {
                    let mut map = self
                        .cancels
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    map.remove(&job_id);
                }
                {
                    let mut w = writer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = write_frame(
                        &mut *w,
                        &ServerFrame::Outcome {
                            job_id,
                            index: idx,
                            result: fail,
                        },
                    );
                    if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let _ = write_frame(
                            &mut *w,
                            &ServerFrame::BatchDone {
                                batch_id: batch_id.clone(),
                            },
                        );
                    }
                }
                self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            }
        }

        Ok((batch_id, job_ids))
    }
}

/// Validates a peer UID against the expected owner UID.
pub fn verify_peer_uid_value(peer: Option<u32>, expected: u32) -> Result<(), String> {
    match peer {
        Some(uid) if uid == expected => Ok(()),
        Some(uid) => Err(format!("unauthorized peer uid {uid} (expected {expected})")),
        None => Err("peer uid could not be verified".into()),
    }
}

/// Runs the local-socket land coordinator daemon until idle shutdown, `Retire`,
/// or external shutdown signal.
pub fn serve(config: ServeConfig) -> i32 {
    if let Err(err) = crate::fs_entry::ensure_private_dir(&config.dir) {
        log::error!(
            target: "land_daemon",
            "failed to prepare private daemon dir {}: {err}",
            config.dir.display()
        );
        return exit_code::FAILED;
    }

    let lock_file_path = lock_path(&config.dir, PROTOCOL);
    let _owner_lock = match acquire_owner_lock(&lock_file_path) {
        OwnerLockAcquire::Held(lock) => lock,
        OwnerLockAcquire::Occupied => {
            log::info!(
                target: "land_daemon",
                "another land coordinator already owns {}",
                lock_file_path.display()
            );
            return exit_code::OCCUPIED;
        }
        OwnerLockAcquire::Failed(err) => {
            log::error!(target: "land_daemon", "failed to acquire lock: {err}");
            return exit_code::FAILED;
        }
    };

    let wal = match LandWal::open(wal_path(&config.dir)) {
        Ok(w) => Arc::new(w),
        Err(err) => {
            log::error!(target: "land_daemon", "failed to open WAL: {err}");
            return exit_code::FAILED;
        }
    };
    let _ = wal.prune_old_terminal();

    let registry = config
        .registry
        .unwrap_or_else(|| Arc::new(LandQueueRegistry::new(LandQueueConfig::default())));

    let state = Arc::new(CoordinatorState {
        registry,
        wal,
        active_jobs: AtomicUsize::new(0),
        active_connections: AtomicUsize::new(0),
        cancels: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        retire_requested: AtomicBool::new(false),
        #[cfg(test)]
        expected_uid_override: config.expected_uid_override,
    });

    // Recover any unfinished WAL entries from a prior crash before serving.
    state.recover_unfinished_wal();

    let shutdown = config
        .shutdown
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    let code = serve_transport(&config.dir, config.idle_exit, Arc::clone(&state), shutdown);
    state.registry.close();
    code
}

#[cfg(unix)]
fn serve_transport(
    dir: &Path,
    idle_exit: Duration,
    state: Arc<CoordinatorState>,
    shutdown: Arc<AtomicBool>,
) -> i32 {
    use std::os::unix::io::AsRawFd;

    let sock_path = socket_path(dir, PROTOCOL);
    let listener = match crate::local_socket::bind_private(&sock_path, "land coordinator socket") {
        Ok(l) => l,
        Err(err) => {
            log::error!(target: "land_daemon", "bind failed: {err}");
            return exit_code::FAILED;
        }
    };

    struct SocketCleanup(PathBuf);
    impl Drop for SocketCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = SocketCleanup(sock_path);

    let mut idle_since: Option<Instant> = None;
    let poll_slice = Duration::from_millis(50)
        .min(idle_exit / 2)
        .max(Duration::from_millis(10));

    loop {
        if shutdown.load(Ordering::Acquire) {
            return exit_code::IDLE;
        }
        if state.retire_requested.load(Ordering::Acquire) && state.is_idle() {
            return exit_code::IDLE;
        }

        if state.is_idle() {
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= idle_exit {
                return exit_code::IDLE;
            }
        } else {
            idle_since = None;
        }

        let _ = crate::local_socket::wait_readable(listener.as_raw_fd(), poll_slice);

        loop {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    idle_since = None;
                    let expected_uid = {
                        #[cfg(test)]
                        {
                            state
                                .expected_uid_override
                                .unwrap_or_else(|| unsafe { libc::geteuid() })
                        }
                        #[cfg(not(test))]
                        {
                            unsafe { libc::geteuid() }
                        }
                    };
                    let peer = crate::local_socket::peer_uid(&stream);
                    if let Err(reason) = verify_peer_uid_value(peer, expected_uid) {
                        log::warn!(
                            target: "land_daemon",
                            "rejecting socket connection: {reason}"
                        );
                        drop(stream);
                        continue;
                    }

                    if state.active_connections.load(Ordering::Acquire)
                        >= MAX_CONCURRENT_CONNECTIONS
                    {
                        log::warn!(target: "land_daemon", "max concurrent connections reached");
                        drop(stream);
                        continue;
                    }

                    let _ = stream.set_nonblocking(false);
                    let writer_stream = match stream.try_clone() {
                        Ok(s) => s,
                        Err(_) => {
                            drop(stream);
                            continue;
                        }
                    };
                    state.active_connections.fetch_add(1, Ordering::AcqRel);
                    let conn_state = Arc::clone(&state);
                    let spawn_res = std::thread::Builder::new()
                        .name("land-daemon-conn".into())
                        .spawn(move || {
                            let _ = stream.set_read_timeout(Some(HELLO_DEADLINE));
                            let writer = Arc::new(Mutex::new(writer_stream));
                            handle_connection(stream, writer, Arc::clone(&conn_state), |s| {
                                let _ = s.set_read_timeout(None);
                            });
                            conn_state.active_connections.fetch_sub(1, Ordering::AcqRel);
                        });
                    if spawn_res.is_err() {
                        state.active_connections.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::error!(target: "land_daemon", "accept error: {e}");
                    return exit_code::FAILED;
                }
            }
        }
    }
}

#[cfg(windows)]
fn serve_transport(
    dir: &Path,
    idle_exit: Duration,
    state: Arc<CoordinatorState>,
    shutdown: Arc<AtomicBool>,
) -> i32 {
    use tokio::net::windows::named_pipe::ServerOptions;
    let pipe_name = crate::engine::land_daemon::named_pipe_path(dir, PROTOCOL);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log::error!(target: "land_daemon", "failed to start pipe runtime: {err}");
            return exit_code::FAILED;
        }
    };

    rt.block_on(async move {
        let mut server = match ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&pipe_name)
        {
            Ok(s) => s,
            Err(err) => {
                log::error!(target: "land_daemon", "named pipe create failed: {err}");
                return exit_code::FAILED;
            }
        };

        let mut idle_since: Option<Instant> = None;
        let poll_slice = Duration::from_millis(50)
            .min(idle_exit / 2)
            .max(Duration::from_millis(10));

        loop {
            if shutdown.load(Ordering::Acquire) {
                return exit_code::IDLE;
            }
            if state.retire_requested.load(Ordering::Acquire) && state.is_idle() {
                return exit_code::IDLE;
            }
            if state.is_idle() {
                let since = *idle_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= idle_exit {
                    return exit_code::IDLE;
                }
            } else {
                idle_since = None;
            }

            let connected = tokio::select! {
                res = server.connect() => Some(res),
                _ = tokio::time::sleep(poll_slice) => None,
            };
            let Some(res) = connected else {
                continue;
            };
            if let Err(err) = res {
                log::warn!(target: "land_daemon", "named pipe connect error: {err}");
                continue;
            }

            let next_server = match ServerOptions::new()
                .reject_remote_clients(true)
                .create(&pipe_name)
            {
                Ok(s) => s,
                Err(err) => {
                    log::error!(target: "land_daemon", "named pipe recreate failed: {err}");
                    return exit_code::FAILED;
                }
            };
            let client_pipe = std::mem::replace(&mut server, next_server);
            idle_since = None;
            state.active_connections.fetch_add(1, Ordering::AcqRel);
            let conn_state = Arc::clone(&state);
            tokio::spawn(async move {
                handle_async_pipe_connection(client_pipe, Arc::clone(&conn_state)).await;
                conn_state.active_connections.fetch_sub(1, Ordering::AcqRel);
            });
        }
    })
}

#[cfg(windows)]
async fn handle_async_pipe_connection(
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    state: Arc<CoordinatorState>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut reader, writer) = tokio::io::split(pipe);
    let writer = Arc::new(tokio::sync::Mutex::new(writer));

    async fn read_async_frame<R: tokio::io::AsyncRead + Unpin>(
        r: &mut R,
    ) -> io::Result<Option<ClientFrame>> {
        let mut len_buf = [0u8; 4];
        match r.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 || len > crate::engine::land_daemon::proto::MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame len",
            ));
        }
        let mut buf = vec![0u8; len];
        r.read_exact(&mut buf).await?;
        serde_json::from_slice(&buf)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    async fn write_async_frame<W: tokio::io::AsyncWrite + Unpin>(
        w: &Arc<tokio::sync::Mutex<W>>,
        frame: &ServerFrame,
    ) -> io::Result<()> {
        let bytes =
            serde_json::to_vec(frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let len = (bytes.len() as u32).to_be_bytes();
        let mut guard = w.lock().await;
        guard.write_all(&len).await?;
        guard.write_all(&bytes).await?;
        guard.flush().await
    }

    let hello = match tokio::time::timeout(HELLO_DEADLINE, read_async_frame(&mut reader)).await {
        Ok(Ok(Some(ClientFrame::Hello { protocol, .. }))) => protocol,
        _ => return,
    };
    if hello != PROTOCOL {
        let _ = write_async_frame(
            &writer,
            &ServerFrame::Hello {
                ok: false,
                protocol: PROTOCOL,
                build: env!("CARGO_PKG_VERSION").to_string(),
                pid: std::process::id(),
                error: Some(format!(
                    "protocol version mismatch: client={hello}, server={PROTOCOL}"
                )),
            },
        )
        .await;
        return;
    }
    if write_async_frame(
        &writer,
        &ServerFrame::Hello {
            ok: true,
            protocol: PROTOCOL,
            build: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            error: None,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    while let Ok(Some(frame)) = read_async_frame(&mut reader).await {
        match frame {
            ClientFrame::Hello { .. } => {
                let _ = write_async_frame(
                    &writer,
                    &ServerFrame::Error {
                        message: "duplicate Hello".into(),
                    },
                )
                .await;
            }
            ClientFrame::SubmitBatch { batch_id, requests } => {
                let bid = batch_id.unwrap_or_else(|| state.next_batch_id());
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ServerFrame>();
                let bridge_writer = Arc::new(Mutex::new(ChannelFrameWriter(tx)));
                if let Err(err) = state.spawn_batch(bid, requests, bridge_writer) {
                    let _ = write_async_frame(&writer, &ServerFrame::Error { message: err }).await;
                } else {
                    let w_clone = Arc::clone(&writer);
                    tokio::spawn(async move {
                        while let Some(sf) = rx.recv().await {
                            if write_async_frame(&w_clone, &sf).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            ClientFrame::Cancel { job_ids } => state.cancel_jobs(&job_ids),
            ClientFrame::QueryBatch { batch_id } => {
                let reply = match state.wal.query_batch(&batch_id) {
                    Ok(jobs) => ServerFrame::JobStatuses { jobs },
                    Err(message) => ServerFrame::Error { message },
                };
                if write_async_frame(&writer, &reply).await.is_err() {
                    break;
                }
            }
            ClientFrame::QueryOutcomes { job_ids } => {
                let reply = match state.wal.query_outcomes(&job_ids) {
                    Ok(jobs) => ServerFrame::JobStatuses { jobs },
                    Err(message) => ServerFrame::Error { message },
                };
                if write_async_frame(&writer, &reply).await.is_err() {
                    break;
                }
            }
            ClientFrame::Status => {
                let reply = ServerFrame::Status {
                    protocol: PROTOCOL,
                    pid: std::process::id(),
                    active_jobs: state.active_jobs.load(Ordering::Acquire),
                    active_connections: state.active_connections.load(Ordering::Acquire),
                };
                if write_async_frame(&writer, &reply).await.is_err() {
                    break;
                }
            }
            ClientFrame::Retire => {
                let active_jobs = state.active_jobs.load(Ordering::Acquire);
                let ok = active_jobs == 0;
                if ok {
                    state.retire_requested.store(true, Ordering::Release);
                }
                let _ = write_async_frame(&writer, &ServerFrame::Retired { ok, active_jobs }).await;
                if ok {
                    break;
                }
            }
        }
    }
}

#[cfg(windows)]
struct ChannelFrameWriter(tokio::sync::mpsc::UnboundedSender<ServerFrame>);

#[cfg(windows)]
impl Write for ChannelFrameWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Length-prefixed frames are written in two calls (4-byte len + json),
        // so parse only JSON payloads when len > 4.
        if buf.len() > 4 {
            if let Ok(frame) = serde_json::from_slice::<ServerFrame>(buf) {
                let _ = self.0.send(frame);
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn handle_connection<R, W>(
    mut reader: R,
    writer: Arc<Mutex<W>>,
    state: Arc<CoordinatorState>,
    on_handshake_ok: impl FnOnce(&mut R),
) where
    R: Read,
    W: Write + Send + 'static,
{
    // Mandatory protocol version handshake before any queue submission.
    let first = match read_frame::<_, ClientFrame>(&mut reader) {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    match first {
        ClientFrame::Hello { protocol, .. } if protocol == PROTOCOL => {
            let mut w = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if write_frame(
                &mut *w,
                &ServerFrame::Hello {
                    ok: true,
                    protocol: PROTOCOL,
                    build: env!("CARGO_PKG_VERSION").to_string(),
                    pid: std::process::id(),
                    error: None,
                },
            )
            .is_err()
            {
                return;
            }
        }
        ClientFrame::Hello { protocol, .. } => {
            let mut w = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_frame(
                &mut *w,
                &ServerFrame::Hello {
                    ok: false,
                    protocol: PROTOCOL,
                    build: env!("CARGO_PKG_VERSION").to_string(),
                    pid: std::process::id(),
                    error: Some(format!(
                        "protocol version mismatch: client={protocol}, server={PROTOCOL}"
                    )),
                },
            );
            return;
        }
        _ => {
            let mut w = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_frame(
                &mut *w,
                &ServerFrame::Error {
                    message: "expected Hello handshake as first frame".into(),
                },
            );
            return;
        }
    }

    on_handshake_ok(&mut reader);

    loop {
        let frame = match read_frame::<_, ClientFrame>(&mut reader) {
            Ok(Some(f)) => f,
            Ok(None) | Err(_) => return,
        };
        match frame {
            ClientFrame::Hello { .. } => {
                let mut w = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = write_frame(
                    &mut *w,
                    &ServerFrame::Error {
                        message: "Hello already completed".into(),
                    },
                );
            }
            ClientFrame::SubmitBatch { batch_id, requests } => {
                let bid = batch_id.unwrap_or_else(|| state.next_batch_id());
                if let Err(err) = state.spawn_batch(bid, requests, Arc::clone(&writer)) {
                    let mut w = writer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = write_frame(&mut *w, &ServerFrame::Error { message: err });
                }
            }
            ClientFrame::Cancel { job_ids } => {
                state.cancel_jobs(&job_ids);
            }
            ClientFrame::QueryBatch { batch_id } => {
                let reply = match state.wal.query_batch(&batch_id) {
                    Ok(jobs) => ServerFrame::JobStatuses { jobs },
                    Err(message) => ServerFrame::Error { message },
                };
                let mut w = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if write_frame(&mut *w, &reply).is_err() {
                    return;
                }
            }
            ClientFrame::QueryOutcomes { job_ids } => {
                let reply = match state.wal.query_outcomes(&job_ids) {
                    Ok(jobs) => ServerFrame::JobStatuses { jobs },
                    Err(message) => ServerFrame::Error { message },
                };
                let mut w = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if write_frame(&mut *w, &reply).is_err() {
                    return;
                }
            }
            ClientFrame::Status => {
                let reply = ServerFrame::Status {
                    protocol: PROTOCOL,
                    pid: std::process::id(),
                    active_jobs: state.active_jobs.load(Ordering::Acquire),
                    active_connections: state.active_connections.load(Ordering::Acquire),
                };
                let mut w = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if write_frame(&mut *w, &reply).is_err() {
                    return;
                }
            }
            ClientFrame::Retire => {
                let active_jobs = state.active_jobs.load(Ordering::Acquire);
                let ok = active_jobs == 0;
                if ok {
                    state.retire_requested.store(true, Ordering::Release);
                }
                let mut w = writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = write_frame(&mut *w, &ServerFrame::Retired { ok, active_jobs });
                if ok {
                    return;
                }
            }
        }
    }
}

enum OwnerLockAcquire {
    Held(OwnerLock),
    Occupied,
    Failed(String),
}

struct OwnerLock {
    file: std::fs::File,
}

impl Drop for OwnerLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

fn acquire_owner_lock(path: &Path) -> OwnerLockAcquire {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1);
    }
    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(e) => {
            #[cfg(windows)]
            if e.raw_os_error() == Some(32) {
                return OwnerLockAcquire::Occupied;
            }
            return OwnerLockAcquire::Failed(format!("open {}: {e}", path.display()));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                return OwnerLockAcquire::Occupied;
            }
            return OwnerLockAcquire::Failed(format!("flock {}: {err}", path.display()));
        }
    }
    let _ = file.set_len(0);
    let _ = writeln!(
        file,
        "{}\n{}",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    OwnerLockAcquire::Held(OwnerLock { file })
}
