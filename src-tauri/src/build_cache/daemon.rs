//! Strictly local Unix-domain-socket cache daemon (`waylode-cache/v1`).
//!
//! Serves build artifacts, settled test verdicts, LRU eviction, and health
//! telemetry over a private `0600` Unix socket inside a `0700` directory,
//! verifying peer UID on every connection via [`crate::local_socket`].

use super::cas::{EvictionReport, LocalCas, StoredArtifact, StoredVerdict};
use super::{CacheHealthTelemetry, CacheLayout};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Wire protocol identifier for the local cache daemon.
pub const PROTOCOL_VERSION: &str = "waylode-cache/v1";
/// Maximum single NDJSON request/response frame (16 MiB).
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Bounded client timeout so a stopped or wedged daemon never stalls a build.
const CLIENT_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum CacheRequest {
    Ping,
    Health,
    PutArtifact {
        namespace: String,
        payload_b64: String,
    },
    GetArtifact {
        digest: String,
    },
    PutVerdict {
        verdict: StoredVerdict,
    },
    GetVerdict {
        input_digest: String,
    },
    Evict {
        max_bytes: Option<u64>,
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
struct CacheResponse {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    health: Option<CacheHealthTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifact: Option<StoredArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<StoredVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    eviction: Option<EvictionReport>,
}

impl CacheResponse {
    fn ok() -> Self {
        Self {
            ok: true,
            version: Some(PROTOCOL_VERSION.into()),
            pid: Some(std::process::id()),
            error: None,
            health: None,
            artifact: None,
            payload_b64: None,
            verdict: None,
            eviction: None,
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            version: Some(PROTOCOL_VERSION.into()),
            pid: Some(std::process::id()),
            error: Some(msg.into()),
            health: None,
            artifact: None,
            payload_b64: None,
            verdict: None,
            eviction: None,
        }
    }
}

/// Handle to a running local cache daemon thread. Dropping the handle signals
/// shutdown and joins the background listener cleanly.
pub struct CacheDaemonHandle {
    layout: CacheLayout,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl CacheDaemonHandle {
    /// Starts the local Unix-socket cache daemon serving `root` with a hard
    /// LRU cap of `max_bytes`.
    #[cfg(unix)]
    pub fn start(root: impl Into<PathBuf>, max_bytes: u64) -> Result<Self, String> {
        let layout = CacheLayout::under(root);
        let mut cas = LocalCas::open_with_cap(&layout.root, max_bytes)?;
        let listener =
            crate::local_socket::bind_private(&layout.socket_path, "local build cache socket")?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set cache socket nonblocking: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let socket_path = layout.socket_path.clone();

        let join = std::thread::Builder::new()
            .name("waylode-cache-daemon".into())
            .spawn(move || {
                serve_loop(listener, &mut cas, &stop_thread);
                let _ = std::fs::remove_file(&socket_path);
            })
            .map_err(|e| format!("failed to spawn cache daemon thread: {e}"))?;

        Ok(Self {
            layout,
            stop,
            join: Some(join),
        })
    }

    #[cfg(not(unix))]
    pub fn start(_root: impl Into<PathBuf>, _max_bytes: u64) -> Result<Self, String> {
        Err("local Unix-socket cache daemon is only supported on Unix".into())
    }

    /// Returns the filesystem layout managed by this daemon.
    #[must_use]
    pub fn layout(&self) -> &CacheLayout {
        &self.layout
    }

    /// Stops the daemon and waits for its listener thread to exit.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Poke the socket so any poll/accept exits promptly.
        #[cfg(unix)]
        let _ = std::os::unix::net::UnixStream::connect(&self.layout.socket_path);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = std::fs::remove_file(&self.layout.socket_path);
    }
}

impl Drop for CacheDaemonHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(unix)]
fn serve_loop(listener: std::os::unix::net::UnixListener, cas: &mut LocalCas, stop: &AtomicBool) {
    use std::io::{BufReader, Write};
    use std::os::unix::io::AsRawFd;

    let my_uid = unsafe { libc::geteuid() };
    while !stop.load(Ordering::SeqCst) {
        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready <= 0 {
            continue;
        }
        let (stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        // Reject peers that do not match this user's UID.
        match crate::local_socket::peer_uid(&stream) {
            Some(uid) if uid == my_uid => {}
            _ => continue,
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(&stream);
        let line = match crate::ndjson::read_frame(&mut reader, MAX_FRAME_BYTES) {
            Ok(Some(line)) => line,
            _ => continue,
        };
        let (response, should_stop) = handle_line(cas, &line);
        if let Ok(encoded) = serde_json::to_string(&response) {
            let mut writer = &stream;
            let _ = writer.write_all(encoded.as_bytes());
            let _ = writer.write_all(b"\n");
            let _ = writer.flush();
        }
        if should_stop {
            stop.store(true, Ordering::SeqCst);
            break;
        }
    }
}

fn handle_line(cas: &mut LocalCas, line: &str) -> (CacheResponse, bool) {
    let req: CacheRequest = match serde_json::from_str(line.trim()) {
        Ok(req) => req,
        Err(e) => {
            return (
                CacheResponse::err(format!("invalid cache request: {e}")),
                false,
            )
        }
    };
    match req {
        CacheRequest::Ping => (CacheResponse::ok(), false),
        CacheRequest::Health => {
            let mut resp = CacheResponse::ok();
            resp.health = Some(cas.health(true, None));
            (resp, false)
        }
        CacheRequest::PutArtifact {
            namespace,
            payload_b64,
        } => {
            let payload = match base64::engine::general_purpose::STANDARD.decode(&payload_b64) {
                Ok(bytes) => bytes,
                Err(e) => {
                    return (
                        CacheResponse::err(format!("invalid base64 payload: {e}")),
                        false,
                    )
                }
            };
            match cas.put_artifact(&namespace, &payload) {
                Ok(artifact) => {
                    let mut resp = CacheResponse::ok();
                    resp.artifact = Some(artifact);
                    (resp, false)
                }
                Err(e) => (CacheResponse::err(e), false),
            }
        }
        CacheRequest::GetArtifact { digest } => match cas.get_artifact(&digest) {
            Ok(Some(bytes)) => {
                let mut resp = CacheResponse::ok();
                resp.payload_b64 = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                (resp, false)
            }
            Ok(None) => (CacheResponse::ok(), false),
            Err(e) => (CacheResponse::err(e), false),
        },
        CacheRequest::PutVerdict { verdict } => match cas.put_verdict(&verdict) {
            Ok(()) => (CacheResponse::ok(), false),
            Err(e) => (CacheResponse::err(e), false),
        },
        CacheRequest::GetVerdict { input_digest } => match cas.get_verdict(&input_digest) {
            Ok(verdict) => {
                let mut resp = CacheResponse::ok();
                resp.verdict = verdict;
                (resp, false)
            }
            Err(e) => (CacheResponse::err(e), false),
        },
        CacheRequest::Evict { max_bytes } => {
            let cap = max_bytes.unwrap_or_else(|| cas.max_bytes());
            if let Some(new_cap) = max_bytes {
                cas.set_max_bytes(new_cap);
            }
            match cas.evict_to_cap(cap) {
                Ok(eviction) => {
                    let mut resp = CacheResponse::ok();
                    resp.eviction = Some(eviction);
                    (resp, false)
                }
                Err(e) => (CacheResponse::err(e), false),
            }
        }
        CacheRequest::Shutdown => (CacheResponse::ok(), true),
    }
}

/// Short-timeout client for communicating with a local [`CacheDaemonHandle`].
#[derive(Debug, Clone)]
pub struct CacheClient {
    socket_path: PathBuf,
}

impl CacheClient {
    /// Creates a client targeting the Unix socket at `socket_path`.
    #[must_use]
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    /// Returns the socket path this client connects to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns `Ok(())` when the local cache daemon responds to `ping`.
    pub fn ping(&self) -> Result<(), String> {
        let resp = self.roundtrip(&CacheRequest::Ping)?;
        if resp.ok {
            Ok(())
        } else {
            Err(resp
                .error
                .unwrap_or_else(|| "cache daemon ping failed".into()))
        }
    }

    /// Fetches live health telemetry from the daemon.
    pub fn health(&self) -> Result<CacheHealthTelemetry, String> {
        let resp = self.roundtrip(&CacheRequest::Health)?;
        resp.health.ok_or_else(|| {
            resp.error
                .unwrap_or_else(|| "missing health payload".into())
        })
    }

    /// Stores a build artifact blob via the daemon.
    pub fn put_artifact(&self, namespace: &str, payload: &[u8]) -> Result<StoredArtifact, String> {
        let resp = self.roundtrip(&CacheRequest::PutArtifact {
            namespace: namespace.to_owned(),
            payload_b64: base64::engine::general_purpose::STANDARD.encode(payload),
        })?;
        resp.artifact.ok_or_else(|| {
            resp.error
                .unwrap_or_else(|| "missing artifact metadata".into())
        })
    }

    /// Fetches a build artifact blob by digest via the daemon.
    pub fn get_artifact(&self, digest: &str) -> Result<Option<Vec<u8>>, String> {
        let resp = self.roundtrip(&CacheRequest::GetArtifact {
            digest: digest.to_owned(),
        })?;
        if !resp.ok {
            return Err(resp.error.unwrap_or_else(|| "get_artifact failed".into()));
        }
        match resp.payload_b64 {
            Some(b64) => base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map(Some)
                .map_err(|e| format!("invalid base64 response: {e}")),
            None => Ok(None),
        }
    }

    /// Stores a settled passing test verdict via the daemon.
    pub fn put_verdict(&self, verdict: StoredVerdict) -> Result<(), String> {
        let resp = self.roundtrip(&CacheRequest::PutVerdict { verdict })?;
        if resp.ok {
            Ok(())
        } else {
            Err(resp.error.unwrap_or_else(|| "put_verdict failed".into()))
        }
    }

    /// Looks up a settled passing test verdict by canonical input digest.
    pub fn get_verdict(&self, input_digest: &str) -> Result<Option<StoredVerdict>, String> {
        let resp = self.roundtrip(&CacheRequest::GetVerdict {
            input_digest: input_digest.to_owned(),
        })?;
        if !resp.ok {
            return Err(resp.error.unwrap_or_else(|| "get_verdict failed".into()));
        }
        Ok(resp.verdict)
    }

    /// Triggers an immediate LRU eviction pass at `max_bytes` (or the daemon's
    /// configured cap when `None`).
    pub fn evict(&self, max_bytes: Option<u64>) -> Result<EvictionReport, String> {
        let resp = self.roundtrip(&CacheRequest::Evict { max_bytes })?;
        resp.eviction
            .ok_or_else(|| resp.error.unwrap_or_else(|| "evict failed".into()))
    }

    #[cfg(unix)]
    fn roundtrip(&self, req: &CacheRequest) -> Result<CacheResponse, String> {
        use std::io::{BufReader, Write};
        use std::os::unix::net::UnixStream;

        let mut stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            format!(
                "local cache daemon unavailable at {}: {e}",
                self.socket_path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(CLIENT_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CLIENT_TIMEOUT));
        let encoded = serde_json::to_string(req)
            .map_err(|e| format!("failed to encode cache request: {e}"))?;
        stream
            .write_all(encoded.as_bytes())
            .and_then(|()| stream.write_all(b"\n"))
            .and_then(|()| stream.flush())
            .map_err(|e| format!("failed to write cache request: {e}"))?;
        let mut reader = BufReader::new(&stream);
        let line = crate::ndjson::read_frame(&mut reader, MAX_FRAME_BYTES)
            .map_err(|e| format!("failed to read cache response: {e:?}"))?
            .ok_or_else(|| "cache daemon closed connection without response".to_string())?;
        serde_json::from_str(line.trim())
            .map_err(|e| format!("failed to parse cache response: {e}"))
    }

    #[cfg(not(unix))]
    fn roundtrip(&self, _req: &CacheRequest) -> Result<CacheResponse, String> {
        Err("local Unix-socket cache daemon is only supported on Unix".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn short_socket_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/wl-cd-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn daemon_roundtrips_artifacts_verdicts_eviction_and_graceful_stop() {
        let root = short_socket_dir("rt");
        let handle = CacheDaemonHandle::start(&root, 1024 * 1024).expect("start daemon");
        let client = CacheClient::new(&handle.layout().socket_path);

        client.ping().expect("ping daemon");
        let stored = client
            .put_artifact("rustc", b"hello-cas")
            .expect("put artifact");
        assert_eq!(
            client.get_artifact(&stored.digest).expect("get artifact"),
            Some(b"hello-cas".to_vec())
        );

        let digest = LocalCas::hash_bytes(b"verdict-key");
        client
            .put_verdict(StoredVerdict {
                input_digest: digest.clone(),
                repo_identity: "local:/tmp/r/.git".into(),
                target_id: "pkg-a".into(),
                toolchain_fp: "rustc 1.100.0".into(),
                command_args_hash: LocalCas::hash_bytes(b"cargo test -p pkg-a"),
                tree_oids_json: r#"{"pkg-a":"1111111111111111111111111111111111111111"}"#.into(),
                verdict_json: r#"{"state":"settled","outcome":"passed"}"#.into(),
                created_at: 0,
                last_accessed_at: 0,
                hit_count: 0,
            })
            .expect("put verdict");
        let hit = client
            .get_verdict(&digest)
            .expect("get verdict")
            .expect("verdict hit");
        assert_eq!(hit.target_id, "pkg-a");

        let health = client.health().expect("health");
        assert!(health.daemon_running);
        assert_eq!(health.artifact_count, 1);
        assert_eq!(health.verdict_count, 1);
        assert!(health.hits >= 2);

        let socket_path = handle.layout().socket_path.clone();
        handle.shutdown();

        // After stopping the daemon, client calls fail cleanly rather than hanging.
        let stopped_client = CacheClient::new(&socket_path);
        assert!(stopped_client.ping().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
