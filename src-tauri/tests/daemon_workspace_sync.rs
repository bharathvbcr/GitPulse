//! End-to-end integration tests for daemon-backed live workspace sync over
//! `RemoteWorkspaceClient`, covering:
//! 1. 100 MiB chunked upload/download within `MAX_FRAME_BYTES` (2 MiB) surviving
//!    a simulated mid-transfer SSH drop via `ReconnectPolicy` with SHA-256
//!    verification, `0600` staging, and pre-open symlink/FIFO guards.
//! 2. Streaming outbound secret & `.env` scanning past the old 40 MiB ceiling,
//!    blocking secrets and `.env` files fail-closed before any RPC frame is sent.
//! 3. Probe detection of `wayloded`, `waylode-ptyd`, `devmap` (with legacy SSH
//!    fallback when absent) and consent-gated bootstrap refusing silent
//!    `BackgroundReconnect`.
//! 4. Submodule gitlink (`160000`) tracking without executing repo hooks,
//!    divergence-aware quarantine import of rebased commits into
//!    `refs/gitpulse/quarantine/`, and paginated review past 500 files.

use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use waylode_lib::daemon::protocol::{
    WorkspaceGetChunkParams, WorkspacePutChunkParams, WorkspaceReviewPageParams,
    DEFAULT_REVIEW_PAGE_LIMIT, MAX_FRAME_BYTES, MAX_SYNC_CHUNK_BYTES, SUPPORTED_METHODS,
};
use waylode_lib::daemon::{serve_streams, DaemonConfig};
use waylode_lib::procguard::LockedSpawn as _;
use waylode_lib::repository_trust::{grant, inspect};
use waylode_lib::runner::bundle::{
    build_snapshot_into, import_into_quarantine, review_quarantine_page, write_manifest,
    LocalBundleError, SnapshotManifest, FORMAT_VERSION,
};
use waylode_lib::runner::error::Code;
use waylode_lib::runner::probe::{self, BEGIN, END};
use waylode_lib::runner::transport::remote_ops::{
    build_bootstrap_plan, sha256_hex, BootstrapFallback, BootstrapPlanRequest, BootstrapTool,
    BootstrapTrigger, LinuxArch,
};
use waylode_lib::runner::tunnel::{
    ReconnectPolicy, RemoteWorkspaceClient, TransportStream, TunnelError, TunnelTransport,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} in {} failed: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) -> String {
    git(dir, &["init", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "init"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn trust_repo(dir: &Path) -> String {
    let raw = dir.canonicalize().unwrap().to_string_lossy().into_owned();
    let preview = inspect(&raw).expect("inspect repo");
    grant(&raw, &preview.identity, false).expect("grant session trust");
    raw
}

/// In-memory byte pipe used to wire `RemoteWorkspaceClient` directly to
/// `daemon::serve_streams` with deterministic mid-transfer SSH drop injection.
struct MemPipeState {
    buf: std::collections::VecDeque<u8>,
    closed: bool,
}

#[derive(Clone)]
struct MemPipe(Arc<(Mutex<MemPipeState>, std::sync::Condvar)>);

impl MemPipe {
    fn new() -> Self {
        Self(Arc::new((
            Mutex::new(MemPipeState {
                buf: std::collections::VecDeque::new(),
                closed: false,
            }),
            std::sync::Condvar::new(),
        )))
    }
    fn close(&self) {
        let mut g = self.0 .0.lock().unwrap();
        g.closed = true;
        self.0 .1.notify_all();
    }
}

struct MemPipeWriter(MemPipe);
struct MemPipeReader(MemPipe);

impl Write for MemPipeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut g = self.0 .0 .0.lock().unwrap();
        if g.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pipe closed",
            ));
        }
        g.buf.extend(buf);
        self.0 .0 .1.notify_all();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for MemPipeWriter {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Read for MemPipeReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let mut g = self.0 .0 .0.lock().unwrap();
        while g.buf.is_empty() && !g.closed {
            g = self.0 .0 .1.wait(g).unwrap();
        }
        if g.buf.is_empty() {
            return Ok(0);
        }
        let n = out.len().min(g.buf.len());
        for slot in out.iter_mut().take(n) {
            *slot = g.buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Drop for MemPipeReader {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Wraps a `BufReader<MemPipeReader>` and drops the stream (EOF) once `drop_after_lines`
/// NDJSON frames have been read, simulating an abrupt mid-transfer SSH disconnect.
struct DropAfterFramesReader {
    inner: BufReader<MemPipeReader>,
    drop_after_lines: Option<usize>,
    lines_seen: usize,
    current_line_len: usize,
}

impl Read for DropAfterFramesReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl BufRead for DropAfterFramesReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if let Some(limit) = self.drop_after_lines {
            if self.lines_seen >= limit {
                return Ok(&[]);
            }
        }
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        if let Ok(buf) = self.inner.fill_buf() {
            let take = amt.min(buf.len());
            for &b in &buf[..take] {
                if b == b'\n' {
                    assert!(
                        self.current_line_len <= MAX_FRAME_BYTES,
                        "frame exceeded MAX_FRAME_BYTES: {} > {MAX_FRAME_BYTES}",
                        self.current_line_len
                    );
                    self.current_line_len = 0;
                    self.lines_seen += 1;
                } else {
                    self.current_line_len += 1;
                }
            }
        }
        self.inner.consume(amt);
    }
}

struct DroppingDaemonTransport {
    default_repo: Option<PathBuf>,
    opens: AtomicU64,
    /// If > 0, abruptly drop the connection on the FIRST session once this many
    /// NDJSON lines (including handshake = line 1) have been read.
    drop_after_lines: usize,
    dropped_once: AtomicBool,
}

impl DroppingDaemonTransport {
    fn new(default_repo: Option<PathBuf>, drop_after_non_handshake_calls: usize) -> Self {
        Self {
            default_repo,
            opens: AtomicU64::new(0),
            // +1 for the initial daemon.handshake frame.
            drop_after_lines: if drop_after_non_handshake_calls > 0 {
                drop_after_non_handshake_calls + 1
            } else {
                0
            },
            dropped_once: AtomicBool::new(false),
        }
    }
}

impl TunnelTransport for DroppingDaemonTransport {
    fn open(&self) -> Result<TransportStream, TunnelError> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        let c2s = MemPipe::new();
        let s2c = MemPipe::new();
        let c2s_w = MemPipeWriter(c2s.clone());
        let c2s_r = MemPipeReader(c2s);
        let s2c_w = MemPipeWriter(s2c.clone());
        let s2c_r = MemPipeReader(s2c);

        let should_drop =
            self.drop_after_lines > 0 && !self.dropped_once.swap(true, Ordering::SeqCst);
        let drop_limit = if should_drop {
            Some(self.drop_after_lines)
        } else {
            None
        };
        let cfg = DaemonConfig::new(self.default_repo.clone());

        std::thread::spawn(move || {
            let reader = DropAfterFramesReader {
                inner: BufReader::new(c2s_r),
                drop_after_lines: drop_limit,
                lines_seen: 0,
                current_line_len: 0,
            };
            let _ = serve_streams(reader, s2c_w, &cfg);
        });

        Ok(TransportStream {
            writer: Box::new(c2s_w),
            reader: Box::new(BufReader::new(s2c_r)),
            close_hook: None,
        })
    }
}

fn fast_reconnect_policy() -> ReconnectPolicy {
    ReconnectPolicy {
        max_attempts: 3,
        initial_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(40),
        multiplier: 2,
    }
}

// ===========================================================================
// Acceptance Criterion 1:
// 100 MiB chunked transfer within MAX_FRAME_BYTES surviving mid-transfer SSH
// drop via ReconnectPolicy, plus SHA-256 verification, 0600 permissions,
// untrusted repo refusal, and pre-open symlink/FIFO guards.
// ===========================================================================

#[test]
fn upload_stream_resumable_100mib_survives_mid_transfer_ssh_drop_and_verifies_sha256() {
    assert!(SUPPORTED_METHODS.contains(&"workspace.sync_status"));
    assert!(SUPPORTED_METHODS.contains(&"workspace.put_chunk"));
    assert!(SUPPORTED_METHODS.contains(&"workspace.get_chunk"));
    assert!(SUPPORTED_METHODS.contains(&"workspace.review_page"));

    let tmp = tempfile::tempdir().unwrap();
    init_repo(tmp.path());
    let trusted_repo = trust_repo(tmp.path());

    // Drop the SSH stream abruptly on the 40th chunk (40 MiB into a 100 MiB transfer).
    let transport = Arc::new(DroppingDaemonTransport::new(
        Some(PathBuf::from(&trusted_repo)),
        40,
    ));
    let client = RemoteWorkspaceClient::connect_with_transport(
        Arc::clone(&transport) as Arc<dyn TunnelTransport>,
        Duration::from_secs(30),
        fast_reconnect_policy(),
    )
    .expect("connect client");

    // Generate a deterministic 100 MiB payload via streaming reader (constant RAM).
    const TOTAL_BYTES: u64 = 100 * 1024 * 1024;
    struct DeterministicStream {
        remaining: u64,
        pos: u64,
    }
    impl Read for DeterministicStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let n = (buf.len() as u64).min(self.remaining) as usize;
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = ((self.pos + i as u64).wrapping_mul(31).wrapping_add(7)) as u8;
            }
            self.pos += n as u64;
            self.remaining -= n as u64;
            Ok(n)
        }
    }

    // Compute expected SHA-256 in a streaming pass.
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut hash_src = DeterministicStream {
        remaining: TOTAL_BYTES,
        pos: 0,
    };
    let mut scratch = vec![0u8; 256 * 1024];
    loop {
        let n = hash_src.read(&mut scratch).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&scratch[..n]);
    }
    let expected_sha256: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let mut upload_src = DeterministicStream {
        remaining: TOTAL_BYTES,
        pos: 0,
    };
    let ack = client
        .upload_stream_resumable(
            &trusted_repo,
            "transfer-100mib-drop-test",
            &mut upload_src,
            TOTAL_BYTES,
            &expected_sha256,
            MAX_SYNC_CHUNK_BYTES,
        )
        .expect("100 MiB resumable upload should succeed across mid-transfer drop");

    assert!(ack.completed);
    assert_eq!(ack.received_bytes, TOTAL_BYTES);
    assert_eq!(
        ack.verified_sha256.as_deref(),
        Some(expected_sha256.as_str())
    );
    assert_eq!(transport.opens.load(Ordering::Relaxed), 2);
    assert_eq!(client.stats().successful_reconnects, 1);

    // Verify the staged file exists on disk with exact size & 0600 permissions.
    let staged = PathBuf::from(&trusted_repo)
        .join(".git")
        .join("waylode-sync")
        .join("transfer-100mib-drop-test.bin");
    let meta = std::fs::symlink_metadata(&staged).expect("staged transfer file exists");
    assert_eq!(meta.len(), TOTAL_BYTES);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    client.shutdown();
}

#[test]
fn download_stream_resumable_survives_drop_and_enforces_0600_and_symlink_fifo_guards() {
    let tmp = tempfile::tempdir().unwrap();
    init_repo(tmp.path());
    let trusted_repo = trust_repo(tmp.path());

    // Upload a 3 MiB payload first (3 chunks of 1 MiB).
    let payload: Vec<u8> = (0..(3 * 1024 * 1024))
        .map(|i| ((i * 17 + 3) & 0xff) as u8)
        .collect();
    let expected_sha = sha256_hex(&payload);

    let upload_transport = Arc::new(DroppingDaemonTransport::new(
        Some(PathBuf::from(&trusted_repo)),
        0,
    ));
    let up_client = RemoteWorkspaceClient::connect_with_transport(
        upload_transport,
        Duration::from_secs(10),
        fast_reconnect_policy(),
    )
    .unwrap();
    let mut cursor = Cursor::new(&payload);
    let up_ack = up_client
        .upload_stream_resumable(
            &trusted_repo,
            "download-roundtrip",
            &mut cursor,
            payload.len() as u64,
            &expected_sha,
            MAX_SYNC_CHUNK_BYTES,
        )
        .unwrap();
    assert!(up_ack.completed);
    up_client.shutdown();

    // Now download with a mid-transfer drop on the 2nd chunk!
    let dl_transport = Arc::new(DroppingDaemonTransport::new(
        Some(PathBuf::from(&trusted_repo)),
        2,
    ));
    let dl_client = RemoteWorkspaceClient::connect_with_transport(
        Arc::clone(&dl_transport) as Arc<dyn TunnelTransport>,
        Duration::from_secs(10),
        fast_reconnect_policy(),
    )
    .unwrap();

    let dest_dir = tempfile::tempdir().unwrap();
    let dest = dest_dir.path().join("downloaded.bin");
    let dl = dl_client
        .download_stream_resumable(
            &trusted_repo,
            "download-roundtrip",
            None,
            false,
            &dest,
            MAX_SYNC_CHUNK_BYTES,
        )
        .expect("resumable download should recover from mid-transfer drop");
    assert_eq!(dl.verified_sha256, expected_sha);
    assert_eq!(dl.total_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert_eq!(dl_transport.opens.load(Ordering::Relaxed), 2);
    assert_eq!(dl_client.stats().successful_reconnects, 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&dest)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "downloaded file must be 0600");

        // Pre-open symlink guard must refuse downloading onto a symlink.
        let sym_target = dest_dir.path().join("real.txt");
        std::fs::write(&sym_target, b"keep").unwrap();
        let sym_dest = dest_dir.path().join("link.bin");
        std::os::unix::fs::symlink(&sym_target, &sym_dest).unwrap();
        let err = dl_client
            .download_stream_resumable(
                &trusted_repo,
                "download-roundtrip",
                None,
                false,
                &sym_dest,
                MAX_SYNC_CHUNK_BYTES,
            )
            .unwrap_err();
        assert!(
            matches!(err, TunnelError::Protocol(ref msg) if msg.contains("non-regular")),
            "expected symlink refusal, got {err:?}"
        );
        assert_eq!(std::fs::read(&sym_target).unwrap(), b"keep");
    }

    dl_client.shutdown();
}

#[test]
fn put_chunk_enforces_trust_sha256_and_symlink_fifo_guards() {
    let tmp = tempfile::tempdir().unwrap();
    init_repo(tmp.path());
    // Intentionally DO NOT trust the repo yet.
    let untrusted = tmp
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let transport = Arc::new(DroppingDaemonTransport::new(
        Some(PathBuf::from(&untrusted)),
        0,
    ));
    let client = RemoteWorkspaceClient::connect_with_transport(
        transport,
        Duration::from_secs(10),
        fast_reconnect_policy(),
    )
    .unwrap();

    // 1. Untrusted repo must fail with RpcError::trust_required (-32001).
    let data = b"hello world";
    let sha = sha256_hex(data);
    let err = client
        .workspace_put_chunk(&WorkspacePutChunkParams {
            repo_path: Some(untrusted.clone()),
            transfer_id: "untrusted-test".to_string(),
            seq: 0,
            total_chunks: 1,
            offset: 0,
            total_bytes: data.len() as u64,
            chunk_sha256: sha.clone(),
            final_sha256: sha.clone(),
            payload_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data),
            is_last: true,
        })
        .unwrap_err();
    assert!(
        matches!(
            err,
            TunnelError::Rpc(ref rpc)
                if rpc.code == -32001 && rpc.kind == "repository_trust_required"
        ),
        "expected trust_required (-32001), got {err:?}"
    );

    // 2. Trust the repo; corrupt chunk_sha256 must be rejected fail-closed.
    let trusted = trust_repo(tmp.path());
    let err = client
        .workspace_put_chunk(&WorkspacePutChunkParams {
            repo_path: Some(trusted.clone()),
            transfer_id: "bad-sha-test".to_string(),
            seq: 0,
            total_chunks: 1,
            offset: 0,
            total_bytes: data.len() as u64,
            chunk_sha256: "0".repeat(64),
            final_sha256: sha.clone(),
            payload_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data),
            is_last: true,
        })
        .unwrap_err();
    assert!(
        matches!(err, TunnelError::Rpc(_)),
        "expected SHA-256 mismatch error, got {err:?}"
    );

    // 3. Pre-placed symlink at staging temp path must be refused before open.
    #[cfg(unix)]
    {
        let sync_dir = PathBuf::from(&trusted).join(".git").join("waylode-sync");
        std::fs::create_dir_all(&sync_dir).unwrap();
        let victim = tmp.path().join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        let staging_part = sync_dir.join(".sym-attack.part");
        std::os::unix::fs::symlink(&victim, &staging_part).unwrap();

        let err = client
            .workspace_put_chunk(&WorkspacePutChunkParams {
                repo_path: Some(trusted.clone()),
                transfer_id: "sym-attack".to_string(),
                seq: 0,
                total_chunks: 1,
                offset: 0,
                total_bytes: data.len() as u64,
                chunk_sha256: sha.clone(),
                final_sha256: sha.clone(),
                payload_b64: base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    data,
                ),
                is_last: true,
            })
            .unwrap_err();
        assert!(
            matches!(err, TunnelError::Rpc(_)),
            "expected symlink staging refusal, got {err:?}"
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");

        // 4. Pre-placed FIFO at staging temp path must be refused without blocking.
        let fifo_part = sync_dir.join(".fifo-attack.part");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_part)
            .status_locked()
            .expect("mkfifo");
        assert!(status.success());

        let err = client
            .workspace_put_chunk(&WorkspacePutChunkParams {
                repo_path: Some(trusted),
                transfer_id: "fifo-attack".to_string(),
                seq: 0,
                total_chunks: 1,
                offset: 0,
                total_bytes: data.len() as u64,
                chunk_sha256: sha.clone(),
                final_sha256: sha,
                payload_b64: base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    data,
                ),
                is_last: true,
            })
            .unwrap_err();
        assert!(
            matches!(err, TunnelError::Rpc(_)),
            "expected FIFO staging refusal, got {err:?}"
        );
    }

    client.shutdown();
}

// ===========================================================================
// Acceptance Criterion 2:
// Streaming outbound secret & env scanning past the old 40 MiB ceiling.
// ===========================================================================

#[test]
fn streaming_secret_scan_passes_45mib_clean_blobs_and_blocks_env_and_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    init_repo(tmp.path());

    // Create 5 clean text files of 9.2 MiB each = 46 MiB (> old 40 MiB scan cap).
    let line = "pub const CLEAN_DATA_LINE_FOR_STREAMING_SCAN_TEST: &str = \"hello\";\n";
    let mut big = String::with_capacity(9_400_000);
    while big.len() < 9_200_000 {
        big.push_str(line);
    }
    for i in 0..5 {
        std::fs::write(tmp.path().join(format!("clean_{i}.rs")), &big).unwrap();
    }

    let built = build_snapshot_into(
        tmp.path(),
        "refs/gitpulse/snap/test-45mib",
        1_700_000_000_000,
        false,
    )
    .expect("46 MiB of clean blobs must pass streaming secret scan without hitting 40 MiB cap")
    .expect("snapshot should be non-empty");
    assert!(built.bundle.exists());
    let _ = git(
        tmp.path(),
        &["update-ref", "-d", "refs/gitpulse/snap/test-45mib"],
    );

    // Now add a `.env` file -> must be refused fail-closed before any transfer.
    std::fs::write(
        tmp.path().join(".env"),
        "DATABASE_URL=postgres://user:pass@localhost/db\n",
    )
    .unwrap();
    let err = build_snapshot_into(
        tmp.path(),
        "refs/gitpulse/snap/test-env",
        1_700_000_000_000,
        false,
    )
    .err()
    .expect(".env file must be refused fail-closed");
    assert!(
        matches!(err, LocalBundleError::SnapshotRefused(ref msg) if msg.contains(".env")),
        "expected SnapshotRefused mentioning .env, got {err:?}"
    );
    std::fs::remove_file(tmp.path().join(".env")).unwrap();

    // Now add a file with a credential matched by dc_redact::redact_secrets -> refused fail-closed.
    std::fs::write(
        tmp.path().join("leaked.txt"),
        "token = ghp_1234567890abcdefghijklmnopqrstuvwxyz1234\n",
    )
    .unwrap();
    let err = build_snapshot_into(
        tmp.path(),
        "refs/gitpulse/snap/test-secret",
        1_700_000_000_000,
        false,
    )
    .err()
    .expect("dc_redact secret must be refused fail-closed");
    assert!(
        matches!(err, LocalBundleError::SecretsFound(_)),
        "expected SecretsFound for leaked token, got {err:?}"
    );
}

// ===========================================================================
// Acceptance Criterion 3:
// Probe detection of wayloded/waylode-ptyd/devmap + legacy SSH fallback +
// consent-gated bootstrap refusing silent BackgroundReconnect.
// ===========================================================================

#[test]
fn probe_detects_daemon_tools_and_bootstrap_enforces_user_consent() {
    // 1. Host WITH wayloded, waylode-ptyd, and devmap installed.
    let stdout_with_daemon = format!(
        "{BEGIN}\n\
         os=Linux\n\
         arch=x86_64\n\
         login_path=/usr/local/bin:/usr/bin:/bin\n\
         login_path_helpers=ok\n\
         git_path=/usr/bin/git\n\
         git_version=git version 2.43.0\n\
         git_receive_pack=/usr/lib/git-core/git-receive-pack\n\
         git_upload_pack=/usr/lib/git-core/git-upload-pack\n\
         tmux_path=/usr/bin/tmux\n\
         tmux_version=tmux 3.4\n\
         claude_path=/home/dev/.local/bin/claude\n\
         claude_version=2.1.0 (Claude Code)\n\
         codex_path=\n\
         free_kib=52428800\n\
         runner_dir=ok\n\
         load1=0.42\n\
         wayloded_path=/home/dev/.waylode/bin/wayloded\n\
         wayloded_version=wayloded 0.2.0\n\
         waylode_ptyd_path=/home/dev/.waylode/bin/waylode-ptyd\n\
         waylode_ptyd_version=waylode-ptyd 0.2.0\n\
         devmap_path=/home/dev/.waylode/bin/devmap\n\
         devmap_version=devmap 0.2.5\n\
         {END}\n"
    );
    let facts = probe::parse(stdout_with_daemon.as_bytes()).expect("parse probe with daemon");
    let eval = probe::evaluate(&facts, "2026-01-01T00:00:00Z".to_string());
    assert!(eval.probe.ready, "host with daemon tools should be ready");
    let tools = eval.tools.expect("ready host must populate Tools");
    assert_eq!(
        tools.wayloded.as_deref(),
        Some("/home/dev/.waylode/bin/wayloded")
    );
    assert_eq!(
        tools.waylode_ptyd.as_deref(),
        Some("/home/dev/.waylode/bin/waylode-ptyd")
    );
    assert_eq!(
        tools.devmap.as_deref(),
        Some("/home/dev/.waylode/bin/devmap")
    );
    assert!(
        eval.probe
            .checks
            .iter()
            .any(|c| c.id == "daemon_tools" && !c.required),
        "expected non-required daemon_tools check"
    );

    // 2. Host WITHOUT wayloded -> still ready via legacy SSH fallback.
    let stdout_without_daemon = format!(
        "{BEGIN}\n\
         os=Linux\n\
         arch=x86_64\n\
         login_path=/usr/local/bin:/usr/bin:/bin\n\
         login_path_helpers=ok\n\
         git_path=/usr/bin/git\n\
         git_version=git version 2.43.0\n\
         git_receive_pack=/usr/lib/git-core/git-receive-pack\n\
         git_upload_pack=/usr/lib/git-core/git-upload-pack\n\
         tmux_path=/usr/bin/tmux\n\
         tmux_version=tmux 3.4\n\
         claude_path=/home/dev/.local/bin/claude\n\
         claude_version=2.1.0 (Claude Code)\n\
         codex_path=\n\
         free_kib=52428800\n\
         runner_dir=ok\n\
         load1=0.42\n\
         {END}\n"
    );
    let legacy_facts = probe::parse(stdout_without_daemon.as_bytes()).unwrap();
    let legacy_eval = probe::evaluate(&legacy_facts, "2026-01-01T00:00:00Z".to_string());
    assert!(
        legacy_eval.probe.ready,
        "host without wayloded must remain ready for legacy SSH fallback"
    );
    assert!(legacy_eval.tools.unwrap().wayloded.is_none());

    // 3. Consent-gated bootstrap for wayloded, waylode-ptyd, and devmap.
    let valid_sha = "a".repeat(64);
    for tool in [
        BootstrapTool::Wayloded,
        BootstrapTool::WaylodePtyd,
        BootstrapTool::Devmap,
    ] {
        // UserConsented + user_consented=true succeeds with SHA-256 verification and tmux fallback.
        let plan = build_bootstrap_plan(&BootstrapPlanRequest {
            tool,
            arch: LinuxArch::X86_64,
            version: "0.2.0".to_string(),
            expected_sha256: valid_sha.clone(),
            install_dir: "/home/dev/.waylode/bin".to_string(),
            trigger: BootstrapTrigger::UserConsented,
            user_consented: true,
            tmux_fallback_path: "/usr/bin/tmux".to_string(),
        })
        .expect("consented bootstrap should succeed");
        assert_eq!(plan.tool, tool);
        assert!(plan.remote_binary_path.ends_with(tool.binary_name()));
        assert!(plan.install_script.contains(&valid_sha));
        assert_eq!(
            plan.fallback,
            BootstrapFallback::Tmux {
                tmux_path: "/usr/bin/tmux".to_string()
            }
        );

        // BackgroundReconnect MUST be refused fail-closed even if user_consented=true.
        let bg_err = build_bootstrap_plan(&BootstrapPlanRequest {
            tool,
            arch: LinuxArch::X86_64,
            version: "0.2.0".to_string(),
            expected_sha256: valid_sha.clone(),
            install_dir: "/home/dev/.waylode/bin".to_string(),
            trigger: BootstrapTrigger::BackgroundReconnect,
            user_consented: true,
            tmux_fallback_path: "/usr/bin/tmux".to_string(),
        })
        .unwrap_err();
        assert_eq!(bg_err.code, Code::Declined);

        // user_consented=false MUST be refused fail-closed.
        let declined_err = build_bootstrap_plan(&BootstrapPlanRequest {
            tool,
            arch: LinuxArch::X86_64,
            version: "0.2.0".to_string(),
            expected_sha256: valid_sha.clone(),
            install_dir: "/home/dev/.waylode/bin".to_string(),
            trigger: BootstrapTrigger::UserConsented,
            user_consented: false,
            tmux_fallback_path: "/usr/bin/tmux".to_string(),
        })
        .unwrap_err();
        assert_eq!(declined_err.code, Code::Declined);
    }
}

// ===========================================================================
// Acceptance Criterion 4:
// Submodule gitlinks (160000) without running repo hooks, divergence-aware
// quarantine import of rebased commits, and paginated review past 500 files.
// ===========================================================================

#[test]
fn sync_status_and_review_page_and_quarantine_handle_submodules_rebase_and_over_500_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("main-repo");
    let sub = tmp.path().join("sub-repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&sub).unwrap();

    // Initialize submodule repo with two commits.
    let sub_c1 = init_repo(&sub);
    std::fs::write(sub.join("sub.txt"), "v2\n").unwrap();
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "-m", "sub v2"]);
    let sub_c2 = git(&sub, &["rev-parse", "HEAD"]);

    // Initialize main repo and add a 160000 gitlink pointing to sub_c1.
    let root_commit = init_repo(&repo);
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sub_c1},deps/sub"),
        ],
    );
    git(&repo, &["commit", "-m", "add submodule gitlink"]);
    let base_commit = git(&repo, &["rev-parse", "HEAD"]);

    // Install hostile hooks in main-repo that MUST NEVER execute during daemon sync.
    let hook_sentinel = tmp.path().join("hook-ran");
    let hooks_dir = repo.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    for hook in [
        "post-checkout",
        "post-merge",
        "pre-commit",
        "reference-transaction",
    ] {
        let p = hooks_dir.join(hook);
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho ran > {}\nexit 0\n",
                hook_sentinel.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    // Create a DIVERGED (rebased) branch starting from root_commit (so base_commit
    // is NOT an ancestor of tip!) that modifies 520 files AND updates the 160000
    // submodule gitlink to sub_c2.
    git(&repo, &["checkout", "-b", "rebased-work", &root_commit]);
    let _ = std::fs::remove_file(&hook_sentinel);

    let batch_dir = repo.join("many");
    std::fs::create_dir_all(&batch_dir).unwrap();
    for i in 0..520 {
        std::fs::write(
            batch_dir.join(format!("file_{i:04}.txt")),
            format!("content {i}\n"),
        )
        .unwrap();
    }
    git(&repo, &["add", "many"]);
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sub_c2},deps/sub"),
        ],
    );
    git(
        &repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "rebased 520 files + submodule",
        ],
    );
    let rebased_tip = git(&repo, &["rev-parse", "HEAD"]);
    // Make working tree dirty to verify sync_status dirty detection.
    std::fs::write(repo.join("README.md"), "# dirty edit\n").unwrap();

    let _ = std::fs::remove_file(&hook_sentinel);

    let trusted_repo = trust_repo(&repo);
    let transport = Arc::new(DroppingDaemonTransport::new(
        Some(PathBuf::from(&trusted_repo)),
        0,
    ));
    let client = RemoteWorkspaceClient::connect_with_transport(
        transport,
        Duration::from_secs(30),
        fast_reconnect_policy(),
    )
    .unwrap();

    // 1. workspace.sync_status reports dirty tree, diverged HEAD, and 160000 submodule.
    let status = client
        .workspace_sync_status(&trusted_repo, Some(&base_commit))
        .expect("workspace.sync_status");
    assert_eq!(status.head_oid, rebased_tip);
    assert!(status.dirty, "working tree should be reported dirty");
    assert!(
        status.diverged,
        "rebased HEAD vs base_commit must be reported as diverged"
    );
    assert!(
        status
            .submodules
            .iter()
            .any(|s| s.path == "deps/sub" && s.mode == "160000" && s.recorded_oid == sub_c2),
        "expected 160000 submodule gitlink in sync_status, got {:?}",
        status.submodules
    );

    // 2. workspace.review_page paginates past 500 entries and reports divergence + submodule change.
    let page1 = client
        .workspace_review_page(&WorkspaceReviewPageParams {
            repo_path: Some(trusted_repo.clone()),
            base_oid: base_commit.clone(),
            tip_oid: rebased_tip.clone(),
            offset: 0,
            limit: Some(DEFAULT_REVIEW_PAGE_LIMIT),
        })
        .expect("review page 1");
    assert!(page1.diverged);
    assert_eq!(page1.files_total, 521); // 520 files + 1 submodule gitlink
    assert_eq!(page1.files.len(), 500);
    assert!(page1.has_more);
    assert_eq!(page1.next_offset, Some(500));
    assert!(
        page1
            .submodules_changed
            .iter()
            .any(|s| { s.path == "deps/sub" && s.old_oid == sub_c1 && s.new_oid == sub_c2 }),
        "expected submodule change from sub_c1 to sub_c2, got {:?}",
        page1.submodules_changed
    );

    let page2 = client
        .workspace_review_page(&WorkspaceReviewPageParams {
            repo_path: Some(trusted_repo.clone()),
            base_oid: base_commit.clone(),
            tip_oid: rebased_tip.clone(),
            offset: 500,
            limit: Some(DEFAULT_REVIEW_PAGE_LIMIT),
        })
        .expect("review page 2");
    assert_eq!(page2.files_total, 521);
    assert_eq!(page2.files.len(), 21);
    assert!(!page2.has_more);
    assert_eq!(page2.next_offset, None);

    // 3. workspace.get_chunk on-demand snapshot bundle preserves 160000 gitlink without running hooks.
    let chunk0 = client
        .workspace_get_chunk(&WorkspaceGetChunkParams {
            repo_path: Some(trusted_repo.clone()),
            transfer_id: "snap-check".to_string(),
            seq: 0,
            offset: 0,
            chunk_size: Some(MAX_SYNC_CHUNK_BYTES),
            base_oid: Some(base_commit.clone()),
            prepare_snapshot: true,
        })
        .expect("workspace.get_chunk on-demand snapshot");
    assert!(chunk0.total_bytes > 0);
    assert!(!chunk0.payload_b64.is_empty());

    // Hostile hooks must NEVER have executed during any daemon RPC!
    assert!(
        !hook_sentinel.exists(),
        "daemon sync must never execute repository hooks (core.hooksPath=/dev/null)"
    );
    client.shutdown();

    // 4. Local divergence-aware import_into_quarantine + review_quarantine_page:
    let bundle_dir = tempfile::tempdir().unwrap();
    let bundle_path = bundle_dir.path().join("rebased.bundle");
    git(
        &repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "bundle",
            "create",
            bundle_path.to_str().unwrap(),
            "refs/heads/rebased-work",
        ],
    );
    let manifest = SnapshotManifest {
        format_version: FORMAT_VERSION,
        source_repo_fingerprint: root_commit.clone(),
        lane: "rebased-work".to_string(),
        base_oid: base_commit.clone(),
        tip_oid: rebased_tip.clone(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        files_changed: 521,
    };
    write_manifest(&bundle_path, &manifest).unwrap();

    let review = import_into_quarantine(&trusted_repo, &bundle_path).expect(
        "rebased/diverged bundle must import into refs/gitpulse/quarantine/ instead of refusing",
    );
    assert!(review
        .quarantine_ref
        .starts_with("refs/gitpulse/quarantine/"));
    assert!(
        review.diverged,
        "review must mark rebased commit as diverged"
    );
    assert_eq!(review.merge_base, root_commit);
    assert_eq!(review.files_total, 521);
    assert!(review.files_truncated);
    assert_eq!(review.files.len(), 500);

    // Paginate past 500 entries locally on the imported quarantine ref!
    let local_page2 = review_quarantine_page(
        &trusted_repo,
        &review.manifest.base_oid,
        &review.manifest.tip_oid,
        500,
        DEFAULT_REVIEW_PAGE_LIMIT,
    )
    .expect("local review_quarantine_page page 2");
    assert_eq!(local_page2.files_total, 521);
    assert_eq!(local_page2.files.len(), 21);
    assert!(!local_page2.has_more);
    assert!(local_page2.diverged);
}
