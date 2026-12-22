// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scoped host-side Git signing broker for OS-sandboxed and container lanes.
//!
//! Security invariants:
//! - Raw `SSH_AUTH_SOCK`, `GPG_AGENT_INFO`, `XDG_RUNTIME_DIR`, and host keyring
//!   sockets NEVER enter any sandbox or container.
//! - Opt-in and fail-closed by default: when disabled or unavailable, signing
//!   fails closed and no extra sandbox socket/port allow rule is emitted.
//! - Every signing request requires a per-lane session token verified in
//!   constant time.
//! - The broker strictly validates that the payload is a well-formed Git commit
//!   or tag object (and when bound to a lane repository, verifies the referenced
//!   `tree` or `object` OID exists in that repository). Non-Git payloads,
//!   arbitrary SSH auth requests, and oversized buffers are rejected and audited.
//! - Actual SSH (`ssh-keygen -Y sign -n git`) or GPG (`gpg --status-fd=2 -bsa`)
//!   execution happens ONLY on the host using host-configured keys.
//! - Broker Unix socket paths are validated against symlinks and path traversal
//!   before any Seatbelt or bubblewrap allow rule is emitted.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{oneshot, Semaphore};

/// Environment variable naming the lane-scoped broker endpoint inside a lane.
/// Either `unix://<absolute-socket-path>` or `tcp://<host>:<port>`.
pub const SIGNING_BROKER_ENV: &str = "WAYLODE_SIGNING_BROKER";
/// Environment variable carrying the per-lane broker authentication token.
pub const SIGNING_TOKEN_ENV: &str = "WAYLODE_SIGNING_TOKEN";
/// Environment variable selecting the signing format (`ssh` or `openpgp`).
pub const SIGNING_FORMAT_ENV: &str = "WAYLODE_SIGNING_FORMAT";

pub const DEFAULT_SIGNING_AUDIT_CAPACITY: usize = 1024;
/// Maximum raw Git commit/tag object payload accepted by the broker (1 MiB).
pub const MAX_SIGNING_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Maximum JSON request line length (base64 overhead + metadata).
const MAX_REQUEST_LINE_BYTES: usize = 1536 * 1024;
const MAX_CONCURRENT_SIGNING_CONNS: usize = 32;
const SIGNING_IO_TIMEOUT: Duration = Duration::from_secs(15);
const HOST_SIGN_TIMEOUT: Duration = Duration::from_secs(15);
/// `gpg` may ask the person for a passphrase first.
const HOST_GPG_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a request waits for its signature: longer than any host signer has,
/// so the signer's own answer arrives.
const SIGNING_ANSWER_TIMEOUT: Duration = Duration::from_secs(135);

static SIGNING_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningFormat {
    Ssh,
    OpenPgp,
}

impl SigningFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::OpenPgp => "openpgp",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" => Some(Self::Ssh),
            "openpgp" | "gpg" => Some(Self::OpenPgp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitObjectKind {
    Commit,
    Tag,
}

impl GitObjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tag => "tag",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningDecision {
    Signed,
    RejectedUnauthorized,
    RejectedInvalidPayload,
    RejectedRepoMismatch,
    RejectedUnsupportedFormat,
    RejectedHostSigningFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningAuditEntry {
    pub timestamp_secs: u64,
    pub lane_id: String,
    pub repo_root: String,
    pub object_kind: String,
    pub format: String,
    pub decision: SigningDecision,
    pub detail: String,
}

/// Bounded in-memory ring buffer of host Git signing broker audit entries.
#[derive(Debug, Clone)]
pub struct SigningAuditLog {
    capacity: usize,
    entries: Arc<Mutex<VecDeque<SigningAuditEntry>>>,
}

impl Default for SigningAuditLog {
    fn default() -> Self {
        Self::new(DEFAULT_SIGNING_AUDIT_CAPACITY)
    }
}

impl SigningAuditLog {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(16);
        Self {
            capacity: cap,
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(cap))),
        }
    }

    pub fn record(&self, entry: SigningAuditEntry) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    pub fn snapshot(&self, limit: usize) -> Vec<SigningAuditEntry> {
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        let take = limit.min(guard.len());
        guard.iter().rev().take(take).cloned().collect()
    }
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Constant-time byte slice equality for session token checks.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validates a broker Unix domain socket path against relative paths, path
/// traversal (`..`), control characters, and symlinks along the path or any
/// existing parent directory component.
pub fn validate_broker_socket_path(path: &Path) -> Result<PathBuf, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| "Fail-closed: broker socket path is not valid UTF-8".to_owned())?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(
            "Fail-closed: broker socket path is empty or contains control chars".to_owned(),
        );
    }
    if !path.is_absolute() {
        return Err(format!(
            "Fail-closed: broker socket path must be absolute: {raw}"
        ));
    }
    // On the text: `Path::components` drops a `.` anywhere but at the start.
    if raw
        .split(std::path::is_separator)
        .any(|part| part == "." || part == "..")
    {
        return Err(format!(
            "Fail-closed: broker socket path must not contain traversal components: {raw}"
        ));
    }
    // Check every prefix along the path for symlinks so a symlinked parent
    // directory or symlinked socket entry cannot redirect the sandbox rule.
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        prefix.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&prefix) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Fail-closed: broker socket path traverses symlink at '{}'",
                    prefix.display()
                ));
            }
        }
    }
    // If the socket itself already exists, it must be a socket (not a regular file or dir).
    #[cfg(unix)]
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        use std::os::unix::fs::FileTypeExt as _;
        if !meta.file_type().is_socket() {
            return Err(format!(
                "Fail-closed: broker socket path '{}' exists and is not a Unix socket",
                path.display()
            ));
        }
    }
    Ok(path.to_path_buf())
}

/// Parses a broker endpoint string (`unix:///path/to.sock` or `tcp://127.0.0.1:PORT`
/// or bare `127.0.0.1:PORT`) into a validated representation for sandbox rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerEndpointKind {
    UnixSocket(PathBuf),
    LoopbackTcp { port: u16 },
}

pub fn parse_and_validate_broker_endpoint(endpoint: &str) -> Result<BrokerEndpointKind, String> {
    let trimmed = endpoint.trim();
    if let Some(sock) = trimmed.strip_prefix("unix://") {
        let valid = validate_broker_socket_path(Path::new(sock))?;
        return Ok(BrokerEndpointKind::UnixSocket(valid));
    }
    let tcp_raw = trimmed.strip_prefix("tcp://").unwrap_or(trimmed);
    if let Ok(addr) = tcp_raw.parse::<SocketAddr>() {
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err(format!(
                "Fail-closed: signing broker TCP endpoint must be loopback with non-zero port: {endpoint}"
            ));
        }
        return Ok(BrokerEndpointKind::LoopbackTcp { port: addr.port() });
    }
    if let Some((host, port_str)) = tcp_raw.rsplit_once(':') {
        if host.eq_ignore_ascii_case("localhost")
            || host.eq_ignore_ascii_case("host.docker.internal")
        {
            if let Ok(port) = port_str.parse::<u16>() {
                if port != 0 {
                    return Ok(BrokerEndpointKind::LoopbackTcp { port });
                }
            }
        }
    }
    Err(format!(
        "Fail-closed: invalid signing broker endpoint '{endpoint}'"
    ))
}

fn is_valid_git_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_git_ident_line(rest: &str) -> bool {
    // Format: `<name> <<email>> <unix-timestamp> <+/-HHMM>`
    let Some((name_part, after_lt)) = rest.split_once(" <") else {
        return false;
    };
    if name_part.trim().is_empty() || name_part.chars().any(char::is_control) {
        return false;
    }
    let Some((email_part, time_part)) = after_lt.split_once("> ") else {
        return false;
    };
    if email_part.is_empty()
        || email_part.contains('<')
        || email_part.contains('>')
        || email_part.chars().any(char::is_control)
    {
        return false;
    }
    let mut parts = time_part.split_whitespace();
    let Some(ts) = parts.next() else {
        return false;
    };
    let Some(tz) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    if ts.is_empty() || !ts.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let tz_bytes = tz.as_bytes();
    tz_bytes.len() == 5
        && (tz_bytes[0] == b'+' || tz_bytes[0] == b'-')
        && tz_bytes[1..].iter().all(u8::is_ascii_digit)
}

/// Strictly validates that `payload` is a Git commit or tag object header+body
/// and, when `lane_repo_dir` is provided, verifies that the referenced `tree`
/// (for commits) or `object` (for tags) exists in that lane's repository.
pub fn validate_git_signing_payload(
    payload: &[u8],
    lane_repo_dir: Option<&Path>,
) -> Result<(GitObjectKind, String), String> {
    if payload.is_empty() {
        return Err("empty signing payload".to_owned());
    }
    if payload.len() > MAX_SIGNING_PAYLOAD_BYTES {
        return Err(format!(
            "signing payload exceeds maximum size ({} bytes)",
            MAX_SIGNING_PAYLOAD_BYTES
        ));
    }
    if payload.contains(&0) {
        return Err("signing payload contains NUL byte".to_owned());
    }

    // Find the blank line separating Git headers from the message body.
    let header_end = payload
        .windows(2)
        .position(|w| w == b"\n\n")
        .ok_or_else(|| "payload missing Git header/body separator".to_owned())?;
    let header_bytes = &payload[..header_end];
    let header_str = std::str::from_utf8(header_bytes)
        .map_err(|_| "Git object headers are not valid UTF-8".to_owned())?;
    let lines: Vec<&str> = header_str.split('\n').collect();
    if lines.is_empty() {
        return Err("empty Git object header".to_owned());
    }

    if let Some(tree_oid) = lines[0].strip_prefix("tree ") {
        if !is_valid_git_oid(tree_oid) {
            return Err("commit header has invalid tree OID".to_owned());
        }
        let mut saw_author = false;
        let mut saw_committer = false;
        for &line in &lines[1..] {
            if let Some(parent_oid) = line.strip_prefix("parent ") {
                if saw_author || saw_committer || !is_valid_git_oid(parent_oid) {
                    return Err("commit header has invalid parent OID".to_owned());
                }
            } else if let Some(author) = line.strip_prefix("author ") {
                if saw_author || saw_committer || !is_valid_git_ident_line(author) {
                    return Err("commit header has invalid author line".to_owned());
                }
                saw_author = true;
            } else if let Some(committer) = line.strip_prefix("committer ") {
                if !saw_author || saw_committer || !is_valid_git_ident_line(committer) {
                    return Err("commit header has invalid committer line".to_owned());
                }
                saw_committer = true;
            } else if let Some(enc) = line.strip_prefix("encoding ") {
                if !saw_committer || enc.trim().is_empty() || enc.chars().any(char::is_control) {
                    return Err("commit header has invalid encoding line".to_owned());
                }
            } else {
                return Err(format!(
                    "commit header contains disallowed line: '{}'",
                    line.chars().take(32).collect::<String>()
                ));
            }
        }
        if !saw_author || !saw_committer {
            return Err("commit header missing author or committer".to_owned());
        }
        if let Some(repo_dir) = lane_repo_dir {
            verify_object_in_repo(repo_dir, tree_oid, Some("tree"))?;
        }
        return Ok((GitObjectKind::Commit, tree_oid.to_owned()));
    }

    if let Some(obj_oid) = lines[0].strip_prefix("object ") {
        if lines.len() != 4 || !is_valid_git_oid(obj_oid) {
            return Err("tag header has invalid structure or object OID".to_owned());
        }
        let Some(obj_type) = lines[1].strip_prefix("type ") else {
            return Err("tag header missing type line".to_owned());
        };
        if !matches!(obj_type, "commit" | "tree" | "blob" | "tag") {
            return Err("tag header has invalid object type".to_owned());
        }
        let Some(tag_name) = lines[2].strip_prefix("tag ") else {
            return Err("tag header missing tag name".to_owned());
        };
        if tag_name.is_empty()
            || tag_name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("tag header has invalid tag name".to_owned());
        }
        let Some(tagger) = lines[3].strip_prefix("tagger ") else {
            return Err("tag header missing tagger line".to_owned());
        };
        if !is_valid_git_ident_line(tagger) {
            return Err("tag header has invalid tagger line".to_owned());
        }
        if let Some(repo_dir) = lane_repo_dir {
            verify_object_in_repo(repo_dir, obj_oid, Some(obj_type))?;
        }
        return Ok((GitObjectKind::Tag, obj_oid.to_owned()));
    }

    Err("payload is neither a Git commit nor a Git tag object".to_owned())
}

fn verify_object_in_repo(
    repo_dir: &Path,
    oid: &str,
    expected_type: Option<&str>,
) -> Result<(), String> {
    let repo_arg = repo_dir
        .to_str()
        .ok_or_else(|| "lane repository path is not valid UTF-8".to_owned())?;
    let run = crate::engine::git_cli::git_global_observed_with_env(
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
            repo_arg,
            "cat-file",
            "-t",
            oid,
        ],
        Duration::from_secs(5),
        &mut (),
        &[("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0")],
    )
    .map_err(|e| format!("repo object check failed: {}", e.message()))?;
    if !run.success {
        return Err(format!(
            "object {oid} not found in lane repository '{}'",
            repo_dir.display()
        ));
    }
    if let Some(want) = expected_type {
        let got = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        if got != want {
            return Err(format!(
                "object {oid} in lane repo has type '{got}', expected '{want}'"
            ));
        }
    }
    Ok(())
}

/// Host-side signing backend executed exclusively on the host.
#[derive(Debug, Clone)]
pub enum HostSigner {
    /// Signs via host `ssh-keygen -Y sign -n git -f <key_path>`.
    SshKeygen { key_path: PathBuf, program: PathBuf },
    /// Signs via host `gpg --status-fd=2 -bsa [-u <key_id>]`.
    Gpg {
        key_id: Option<String>,
        program: PathBuf,
    },
}

impl HostSigner {
    pub fn format(&self) -> SigningFormat {
        match self {
            Self::SshKeygen { .. } => SigningFormat::Ssh,
            Self::Gpg { .. } => SigningFormat::OpenPgp,
        }
    }

    /// Resolves the host's configured Git signing backend from `repo_root`
    /// (`gpg.format`, `user.signingkey`, `gpg.ssh.program`, `gpg.program`).
    /// Fails closed if no usable host signing configuration is found.
    pub fn from_host_git_config(repo_root: &Path) -> Result<Self, String> {
        let read_cfg = |key: &str| -> Option<String> {
            let run = crate::engine::git_cli::git_captured_with_env(
                repo_root,
                &["config", "--get", key],
                Duration::from_secs(5),
                &[("GIT_CONFIG_NOSYSTEM", "1")],
            )
            .ok()?;
            if !run.success {
                return None;
            }
            let val = String::from_utf8_lossy(&run.stdout).trim().to_owned();
            if val.is_empty() {
                None
            } else {
                Some(val)
            }
        };

        let format = read_cfg("gpg.format")
            .and_then(|v| SigningFormat::parse(&v))
            .unwrap_or(SigningFormat::OpenPgp);
        match format {
            SigningFormat::Ssh => {
                let raw_key = read_cfg("user.signingkey").ok_or_else(|| {
                    "Fail-closed: gpg.format=ssh is set but user.signingkey is not configured on host"
                        .to_owned()
                })?;
                if raw_key.starts_with("key::") {
                    return Err(
                        "Fail-closed: literal key:: user.signingkey requires a key file path for host signing broker"
                            .to_owned(),
                    );
                }
                let expanded = expand_tilde(&raw_key);
                if !expanded.is_file() {
                    return Err(format!(
                        "Fail-closed: host SSH signing key '{}' does not exist",
                        expanded.display()
                    ));
                }
                let program = read_cfg("gpg.ssh.program")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("ssh-keygen"));
                Ok(Self::SshKeygen {
                    key_path: expanded,
                    program,
                })
            }
            SigningFormat::OpenPgp => {
                let key_id = read_cfg("user.signingkey");
                let program = read_cfg("gpg.program")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("gpg"));
                Ok(Self::Gpg { key_id, program })
            }
        }
    }

    pub fn sign(&self, payload: &[u8]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
        match self {
            Self::SshKeygen { key_path, program } => {
                sign_with_ssh_keygen(program, key_path, payload)
            }
            Self::Gpg { key_id, program } => {
                sign_with_gpg(program, key_id.as_deref(), payload, HOST_GPG_TIMEOUT)
            }
        }
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn sign_with_ssh_keygen(
    program: &Path,
    key_path: &Path,
    payload: &[u8],
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let seq = SIGNING_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir();
    let buf_path = tmp_dir.join(format!("waylode-sign-{}-{seq}.buf", std::process::id()));
    let sig_path = tmp_dir.join(format!("waylode-sign-{}-{seq}.buf.sig", std::process::id()));

    struct Cleanup(PathBuf, PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(&self.1);
        }
    }
    let _cleanup = Cleanup(buf_path.clone(), sig_path.clone());

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&buf_path)
        .map_err(|e| format!("failed to create temp signing buffer: {e}"))?;
    f.write_all(payload)
        .and_then(|()| f.flush())
        .map_err(|e| format!("failed to write temp signing buffer: {e}"))?;
    drop(f);

    let key_str = key_path
        .to_str()
        .ok_or_else(|| "host SSH key path is not valid UTF-8".to_owned())?;
    let buf_str = buf_path
        .to_str()
        .ok_or_else(|| "temp buffer path is not valid UTF-8".to_owned())?;
    let prog_str = program
        .to_str()
        .ok_or_else(|| "ssh-keygen program path is not valid UTF-8".to_owned())?;

    let out = crate::engine::process::capture_command(
        prog_str,
        &["-Y", "sign", "-n", "git", "-f", key_str, buf_str],
        None,
        HOST_SIGN_TIMEOUT,
        &[],
    )
    .map_err(|e| format!("host ssh-keygen spawn failed: {}", e.message()))?;

    if !out.success {
        return Err(format!(
            "host ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let sig = std::fs::read(&sig_path)
        .map_err(|e| format!("failed to read host ssh signature output: {e}"))?;
    Ok((sig, None))
}

fn sign_with_gpg(
    program: &Path,
    key_id: Option<&str>,
    payload: &[u8],
    timeout: Duration,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let program = program
        .to_str()
        .ok_or_else(|| "gpg program path is not valid UTF-8".to_owned())?;
    let mut args = vec!["--status-fd=2", "-bsa"];
    if let Some(key) = key_id.map(str::trim).filter(|k| !k.is_empty()) {
        args.extend(["-u", key]);
    }
    let out = crate::engine::process::capture_command_with_stdin(
        program,
        &args,
        None,
        timeout,
        &[],
        payload,
    )
    .map_err(|e| format!("host gpg did not sign: {}", e.message()))?;
    if !out.success {
        return Err(format!(
            "host gpg failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok((out.stdout, Some(out.stderr)))
}

#[derive(Debug, Clone)]
pub struct SigningBrokerConfig {
    pub lane_id: String,
    pub lane_repo_dir: Option<PathBuf>,
    pub auth_token: String,
    pub signer: HostSigner,
    pub audit: SigningAuditLog,
}

#[derive(Debug, Deserialize, Serialize)]
struct SigningRequestWire {
    token: String,
    format: String,
    payload_b64: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct SigningResponseWire {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub struct SigningBrokerHandle {
    pub endpoint: String,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    #[cfg(unix)]
    socket_path: Option<PathBuf>,
}

impl SigningBrokerHandle {
    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.shutdown_tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(());
            }
        }
        #[cfg(unix)]
        if let Some(ref sock) = self.socket_path {
            let _ = std::fs::remove_file(sock);
        }
    }
}

impl Drop for SigningBrokerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct SigningBrokerServer {
    listener: BrokerListener,
    config: Arc<SigningBrokerConfig>,
    shutdown_rx: oneshot::Receiver<()>,
    conn_sem: Arc<Semaphore>,
}

enum BrokerListener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(UnixListener),
}

/// Starts a per-lane host Git signing broker bound to loopback TCP (`127.0.0.1:0`).
pub async fn start_signing_broker_tcp(
    config: SigningBrokerConfig,
) -> Result<(SigningBrokerHandle, SigningBrokerServer), String> {
    if config.auth_token.trim().is_empty() {
        return Err(
            "Fail-closed: signing broker requires a non-empty lane session token".to_owned(),
        );
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind signing broker TCP listener: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read signing broker local addr: {e}"))?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = SigningBrokerHandle {
        endpoint: format!("tcp://{addr}"),
        shutdown_tx: Mutex::new(Some(shutdown_tx)),
        #[cfg(unix)]
        socket_path: None,
    };
    let server = SigningBrokerServer {
        listener: BrokerListener::Tcp(listener),
        config: Arc::new(config),
        shutdown_rx,
        conn_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_SIGNING_CONNS)),
    };
    Ok((handle, server))
}

/// Starts a per-lane host Git signing broker bound to a validated Unix domain socket.
#[cfg(unix)]
pub async fn start_signing_broker_unix(
    socket_path: &Path,
    config: SigningBrokerConfig,
) -> Result<(SigningBrokerHandle, SigningBrokerServer), String> {
    use std::os::unix::fs::PermissionsExt as _;

    if config.auth_token.trim().is_empty() {
        return Err(
            "Fail-closed: signing broker requires a non-empty lane session token".to_owned(),
        );
    }
    let valid_path = validate_broker_socket_path(socket_path)?;
    if let Some(parent) = valid_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create signing broker socket dir: {e}"))?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if valid_path.exists() {
        let _ = std::fs::remove_file(&valid_path);
    }
    let listener = UnixListener::bind(&valid_path)
        .map_err(|e| format!("failed to bind signing broker Unix socket: {e}"))?;
    let _ = std::fs::set_permissions(&valid_path, std::fs::Permissions::from_mode(0o600));
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = SigningBrokerHandle {
        endpoint: format!("unix://{}", valid_path.display()),
        shutdown_tx: Mutex::new(Some(shutdown_tx)),
        socket_path: Some(valid_path),
    };
    let server = SigningBrokerServer {
        listener: BrokerListener::Unix(listener),
        config: Arc::new(config),
        shutdown_rx,
        conn_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_SIGNING_CONNS)),
    };
    Ok((handle, server))
}

impl SigningBrokerServer {
    /// Answers until the lane's handle is shut down or dropped. The connections
    /// are this future's: those still open end with it, and one that is done is
    /// let go of while it runs.
    pub async fn serve(mut self) {
        let mut open = tokio::task::JoinSet::new();
        loop {
            match &self.listener {
                BrokerListener::Tcp(listener) => {
                    tokio::select! {
                        _ = &mut self.shutdown_rx => break,
                        Some(ended) = open.join_next(), if !open.is_empty() => note_ended(ended),
                        res = listener.accept() => {
                            if let Ok((stream, _)) = res {
                                open.spawn(self.connection(stream));
                            }
                        }
                    }
                }
                #[cfg(unix)]
                BrokerListener::Unix(listener) => {
                    tokio::select! {
                        _ = &mut self.shutdown_rx => break,
                        Some(ended) = open.join_next(), if !open.is_empty() => note_ended(ended),
                        res = listener.accept() => {
                            if let Ok((stream, _)) = res {
                                open.spawn(self.connection(stream));
                            }
                        }
                    }
                }
            }
        }
    }

    fn connection<S>(&self, stream: S) -> impl std::future::Future<Output = ()> + Send + 'static
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let cfg = Arc::clone(&self.config);
        let sem = Arc::clone(&self.conn_sem);
        async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            handle_signing_connection(stream, cfg).await;
        }
    }
}

/// A connection that panicked is said in Diagnostics like any other thread.
fn note_ended(ended: Result<(), tokio::task::JoinError>) {
    if let Err(error) = ended {
        if error.is_panic() {
            crate::supervisor::note_stopped("git signing broker", &*error.into_panic());
        }
    }
}

async fn handle_signing_connection<S>(stream: S, cfg: Arc<SigningBrokerConfig>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut limited = tokio::io::BufReader::new(reader.take((MAX_REQUEST_LINE_BYTES + 1) as u64));
    let mut line = String::new();
    let read_res = tokio::time::timeout(SIGNING_IO_TIMEOUT, limited.read_line(&mut line)).await;
    let resp = match read_res {
        Ok(Ok(0)) => return,
        Ok(Ok(_)) if line.len() > MAX_REQUEST_LINE_BYTES => {
            record_audit(
                &cfg,
                "unknown",
                "unknown",
                SigningDecision::RejectedInvalidPayload,
                "request exceeds maximum line size",
            );
            err_response("request exceeds maximum size")
        }
        Ok(Ok(_)) => process_signing_request(line.trim(), &cfg).await,
        _ => {
            record_audit(
                &cfg,
                "unknown",
                "unknown",
                SigningDecision::RejectedInvalidPayload,
                "request read failed or timed out",
            );
            err_response("request read failed or timed out")
        }
    };
    if let Ok(mut json) = serde_json::to_vec(&resp) {
        json.push(b'\n');
        let _ = tokio::time::timeout(SIGNING_IO_TIMEOUT, writer.write_all(&json)).await;
        let _ = writer.flush().await;
    }
}

async fn process_signing_request(raw_json: &str, cfg: &SigningBrokerConfig) -> SigningResponseWire {
    let req: SigningRequestWire = match serde_json::from_str(raw_json) {
        Ok(r) => r,
        Err(_) => {
            record_audit(
                cfg,
                "unknown",
                "unknown",
                SigningDecision::RejectedInvalidPayload,
                "malformed JSON signing request",
            );
            return err_response("malformed signing request");
        }
    };

    if !ct_eq(req.token.as_bytes(), cfg.auth_token.as_bytes()) {
        record_audit(
            cfg,
            "unknown",
            &req.format,
            SigningDecision::RejectedUnauthorized,
            "invalid lane session token",
        );
        return err_response("unauthorized");
    }

    let Some(req_fmt) = SigningFormat::parse(&req.format) else {
        record_audit(
            cfg,
            "unknown",
            &req.format,
            SigningDecision::RejectedUnsupportedFormat,
            "unsupported signing format",
        );
        return err_response("unsupported signing format");
    };
    if req_fmt != cfg.signer.format() {
        record_audit(
            cfg,
            "unknown",
            req_fmt.as_str(),
            SigningDecision::RejectedUnsupportedFormat,
            "signing format does not match host broker configuration",
        );
        return err_response("signing format mismatch");
    }

    let payload = match base64::engine::general_purpose::STANDARD.decode(req.payload_b64.trim()) {
        Ok(b) => b,
        Err(_) => {
            record_audit(
                cfg,
                "unknown",
                req_fmt.as_str(),
                SigningDecision::RejectedInvalidPayload,
                "invalid base64 payload",
            );
            return err_response("invalid base64 payload");
        }
    };

    let (kind, oid) = match validate_git_signing_payload(&payload, cfg.lane_repo_dir.as_deref()) {
        Ok(v) => v,
        Err(reason) => {
            let decision = if reason.contains("not found in lane repository")
                || reason.contains("in lane repo has type")
            {
                SigningDecision::RejectedRepoMismatch
            } else {
                SigningDecision::RejectedInvalidPayload
            };
            record_audit(cfg, "unknown", req_fmt.as_str(), decision, &reason);
            return err_response(&reason);
        }
    };

    let signer = cfg.signer.clone();
    let payload_owned = payload;
    let sign_result = tokio::task::spawn_blocking(move || signer.sign(&payload_owned)).await;
    match sign_result {
        Ok(Ok((sig, status))) => {
            record_audit(
                cfg,
                kind.as_str(),
                req_fmt.as_str(),
                SigningDecision::Signed,
                &format!(
                    "signed {} object (ref {})",
                    kind.as_str(),
                    &oid[..oid.len().min(12)]
                ),
            );
            SigningResponseWire {
                ok: true,
                signature_b64: Some(base64::engine::general_purpose::STANDARD.encode(sig)),
                status_b64: status.map(|s| base64::engine::general_purpose::STANDARD.encode(s)),
                error: None,
            }
        }
        Ok(Err(err)) => {
            record_audit(
                cfg,
                kind.as_str(),
                req_fmt.as_str(),
                SigningDecision::RejectedHostSigningFailed,
                &err,
            );
            err_response(&err)
        }
        Err(_) => {
            record_audit(
                cfg,
                kind.as_str(),
                req_fmt.as_str(),
                SigningDecision::RejectedHostSigningFailed,
                "host signing task panicked",
            );
            err_response("host signing task failed")
        }
    }
}

fn record_audit(
    cfg: &SigningBrokerConfig,
    object_kind: &str,
    format: &str,
    decision: SigningDecision,
    detail: &str,
) {
    let repo_root = cfg
        .lane_repo_dir
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if decision == SigningDecision::Signed {
        log::info!(
            target: "git_signing_broker",
            "lane={} kind={} format={} decision=signed detail={}",
            cfg.lane_id,
            object_kind,
            format,
            detail
        );
    } else {
        log::warn!(
            target: "git_signing_broker",
            "lane={} kind={} format={} decision={:?} detail={}",
            cfg.lane_id,
            object_kind,
            format,
            decision,
            detail
        );
    }
    cfg.audit.record(SigningAuditEntry {
        timestamp_secs: unix_secs_now(),
        lane_id: cfg.lane_id.clone(),
        repo_root,
        object_kind: object_kind.to_owned(),
        format: format.to_owned(),
        decision,
        detail: detail.to_owned(),
    });
}

fn err_response(msg: &str) -> SigningResponseWire {
    SigningResponseWire {
        ok: false,
        signature_b64: None,
        status_b64: None,
        error: Some(msg.to_owned()),
    }
}

/// Builds the environment variables injected into an isolated lane so Git
/// invokes `helper_program` via `gpg.ssh.program` or `gpg.program` without ever
/// exposing `SSH_AUTH_SOCK` or `GPG_AGENT_INFO`.
pub fn signing_lane_env(
    endpoint: &str,
    token: &str,
    format: SigningFormat,
    helper_program: &Path,
) -> Vec<(String, String)> {
    let helper_str = helper_program.to_string_lossy().into_owned();
    let mut pairs: Vec<(String, String)> = vec![
        (SIGNING_BROKER_ENV.to_owned(), endpoint.to_owned()),
        (SIGNING_TOKEN_ENV.to_owned(), token.to_owned()),
        (SIGNING_FORMAT_ENV.to_owned(), format.as_str().to_owned()),
    ];
    let git_cfg: Vec<(&str, String)> = match format {
        SigningFormat::Ssh => vec![
            ("gpg.format", "ssh".to_owned()),
            ("gpg.ssh.program", helper_str),
            // Placeholder so Git invokes gpg.ssh.program without needing any
            // host key path inside the sandbox; the host broker uses its own key.
            ("user.signingkey", "key::waylode-broker".to_owned()),
        ],
        SigningFormat::OpenPgp => vec![
            ("gpg.format", "openpgp".to_owned()),
            ("gpg.program", helper_str),
        ],
    };
    pairs.push(("GIT_CONFIG_COUNT".to_owned(), git_cfg.len().to_string()));
    for (idx, (k, v)) in git_cfg.into_iter().enumerate() {
        pairs.push((format!("GIT_CONFIG_KEY_{idx}"), k.to_owned()));
        pairs.push((format!("GIT_CONFIG_VALUE_{idx}"), v));
    }
    pairs
}

/// Writes a thin executable wrapper script that invokes `<waylode_hook_bin> git-sign "$@"`
/// because Git executes `gpg.program`/`gpg.ssh.program` directly via `execvp`
/// without shell word-splitting.
pub fn write_lane_signing_wrapper(dir: &Path, waylode_hook_bin: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create signing helper dir: {e}"))?;
    let wrapper = dir.join("waylode-git-sign");
    let escaped_bin = waylode_hook_bin.to_string_lossy().replace('\'', "'\\''");
    let script = format!("#!/bin/sh\nexec '{escaped_bin}' git-sign \"$@\"\n");
    std::fs::write(&wrapper, script)
        .map_err(|e| format!("failed to write signing helper wrapper: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod signing helper wrapper: {e}"))?;
    }
    Ok(wrapper)
}

/// Thin client helper invoked by Git via `gpg.ssh.program` or `gpg.program`
/// (`waylode-hook git-sign ...`). Sends ONLY the commit/tag buffer and lane
/// token to the host broker and fails closed on any error.
pub fn run_git_sign_helper(args: &[String]) -> i32 {
    match run_git_sign_helper_inner(args) {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("waylode-git-sign: {msg}");
            1
        }
    }
}

fn run_git_sign_helper_inner(args: &[String]) -> Result<(), String> {
    let endpoint = std::env::var(SIGNING_BROKER_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| "scoped git signing is not enabled (missing broker endpoint)".to_owned())?;
    let token = std::env::var(SIGNING_TOKEN_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| "scoped git signing is not enabled (missing lane token)".to_owned())?;
    let format = std::env::var(SIGNING_FORMAT_ENV)
        .ok()
        .and_then(|v| SigningFormat::parse(&v))
        .unwrap_or_else(|| {
            if args.iter().any(|a| a == "-Y") {
                SigningFormat::Ssh
            } else {
                SigningFormat::OpenPgp
            }
        });

    match format {
        SigningFormat::Ssh => {
            // Git invokes: <gpg.ssh.program> -Y sign -n git -f <keyfile> [-U] <buffer_file>
            let is_sign = args.windows(2).any(|w| w[0] == "-Y" && w[1] == "sign");
            if !is_sign {
                return Err("refusing non-signing ssh-keygen operation".to_owned());
            }
            let buf_path = args
                .last()
                .filter(|a| !a.starts_with('-'))
                .ok_or_else(|| "missing signing buffer file argument".to_owned())?;
            let payload = std::fs::read(buf_path)
                .map_err(|e| format!("failed to read signing buffer '{buf_path}': {e}"))?;
            let resp = send_signing_request(&endpoint, &token, SigningFormat::Ssh, &payload)?;
            let sig_b64 = resp
                .signature_b64
                .ok_or_else(|| "broker returned no signature".to_owned())?;
            let sig = base64::engine::general_purpose::STANDARD
                .decode(sig_b64.trim())
                .map_err(|_| "broker returned invalid base64 signature".to_owned())?;
            let sig_path = format!("{buf_path}.sig");
            std::fs::write(&sig_path, &sig)
                .map_err(|e| format!("failed to write signature file '{sig_path}': {e}"))?;
            Ok(())
        }
        SigningFormat::OpenPgp => {
            let mut payload = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut payload)
                .map_err(|e| format!("failed to read stdin signing buffer: {e}"))?;
            let resp = send_signing_request(&endpoint, &token, SigningFormat::OpenPgp, &payload)?;
            let sig_b64 = resp
                .signature_b64
                .ok_or_else(|| "broker returned no signature".to_owned())?;
            let sig = base64::engine::general_purpose::STANDARD
                .decode(sig_b64.trim())
                .map_err(|_| "broker returned invalid base64 signature".to_owned())?;
            if let Some(status_b64) = resp.status_b64 {
                if let Ok(status_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(status_b64.trim())
                {
                    let _ = std::io::stderr().write_all(&status_bytes);
                }
            } else {
                let _ = writeln!(std::io::stderr(), "[GNUPG:] SIG_CREATED ");
            }
            std::io::stdout()
                .write_all(&sig)
                .and_then(|()| std::io::stdout().flush())
                .map_err(|e| format!("failed writing signature to stdout: {e}"))?;
            Ok(())
        }
    }
}

fn send_signing_request(
    endpoint: &str,
    token: &str,
    format: SigningFormat,
    payload: &[u8],
) -> Result<SigningResponseWire, String> {
    let req = SigningRequestWire {
        token: token.to_owned(),
        format: format.as_str().to_owned(),
        payload_b64: base64::engine::general_purpose::STANDARD.encode(payload),
    };
    let mut line = serde_json::to_vec(&req).map_err(|e| format!("serialize request: {e}"))?;
    line.push(b'\n');

    let resp_line = if let Some(sock) = endpoint.strip_prefix("unix://") {
        #[cfg(unix)]
        {
            let mut stream = std::os::unix::net::UnixStream::connect(sock)
                .map_err(|e| format!("cannot connect to signing broker socket: {e}"))?;
            let _ = stream.set_read_timeout(Some(SIGNING_ANSWER_TIMEOUT));
            let _ = stream.set_write_timeout(Some(SIGNING_IO_TIMEOUT));
            stream
                .write_all(&line)
                .and_then(|()| stream.flush())
                .map_err(|e| format!("failed writing to signing broker: {e}"))?;
            let mut reader = BufReader::new(stream);
            let mut resp = String::new();
            reader
                .read_line(&mut resp)
                .map_err(|e| format!("failed reading signing broker response: {e}"))?;
            resp
        }
        #[cfg(not(unix))]
        {
            let _ = sock;
            return Err("Unix socket signing broker is not supported on this platform".to_owned());
        }
    } else {
        let addr = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
        let mut stream = std::net::TcpStream::connect(addr)
            .map_err(|e| format!("cannot connect to signing broker TCP endpoint: {e}"))?;
        let _ = stream.set_read_timeout(Some(SIGNING_ANSWER_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SIGNING_IO_TIMEOUT));
        stream
            .write_all(&line)
            .and_then(|()| stream.flush())
            .map_err(|e| format!("failed writing to signing broker: {e}"))?;
        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader
            .read_line(&mut resp)
            .map_err(|e| format!("failed reading signing broker response: {e}"))?;
        resp
    };

    let parsed: SigningResponseWire = serde_json::from_str(resp_line.trim())
        .map_err(|e| format!("invalid response from signing broker: {e}"))?;
    if !parsed.ok {
        return Err(parsed
            .error
            .unwrap_or_else(|| "signing broker rejected request".to_owned()));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn as _;
    use std::process::Command;

    #[cfg(unix)]
    fn fake_gpg(dir: &Path, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let gpg = dir.join("gpg");
        std::fs::write(&gpg, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&gpg, std::fs::Permissions::from_mode(0o755)).unwrap();
        gpg
    }

    #[cfg(unix)]
    #[test]
    fn a_host_gpg_is_given_the_payload_and_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let gpg = fake_gpg(dir.path(), "cat; echo \" $*\"; echo SIG_CREATED >&2");
        let (signature, status) =
            sign_with_gpg(&gpg, Some(" KEY "), b"payload", HOST_GPG_TIMEOUT).expect("signed");
        assert_eq!(
            String::from_utf8_lossy(&signature),
            "payload --status-fd=2 -bsa -u KEY\n"
        );
        assert_eq!(status.as_deref(), Some(b"SIG_CREATED\n".as_slice()));
    }

    /// A signer that never answers is stopped, as the SSH signer is.
    #[cfg(unix)]
    #[test]
    fn a_host_gpg_that_never_answers_is_stopped_at_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let gpg = fake_gpg(dir.path(), "exec sleep 600");
        let asked = std::time::Instant::now();
        let refused = sign_with_gpg(&gpg, None, b"payload", Duration::from_secs(1))
            .expect_err("no signature was made");
        assert!(refused.contains("host gpg did not sign"), "{refused}");
        assert!(
            asked.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(120)),
            "waited {:?} for a signer with a one second deadline",
            asked.elapsed()
        );
    }

    #[test]
    fn validates_commit_and_tag_payloads_and_rejects_non_git_data() {
        let commit = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor Alice <alice@example.com> 1700000000 +0000\ncommitter Alice <alice@example.com> 1700000000 +0000\n\ninitial commit\n";
        let (kind, oid) = validate_git_signing_payload(commit, None).unwrap();
        assert_eq!(kind, GitObjectKind::Commit);
        assert_eq!(oid, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");

        let tag = b"object 4b825dc642cb6eb9a060e54bf8d69288fbee4904\ntype commit\ntag v1.0.0\ntagger Alice <alice@example.com> 1700000000 +0000\n\nrelease v1.0.0\n";
        let (kind, _) = validate_git_signing_payload(tag, None).unwrap();
        assert_eq!(kind, GitObjectKind::Tag);

        for bad in [
            b"SSH-2.0-OpenSSH_9.0\n\nchallenge".as_slice(),
            b"arbitrary message to sign\n\nplease".as_slice(),
            b"tree not-a-hex-oid\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nhi".as_slice(),
            b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor A <a@b> 1 +0000\n\nno committer".as_slice(),
            b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\x00\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nnul".as_slice(),
        ] {
            assert!(
                validate_git_signing_payload(bad, None).is_err(),
                "must reject non-Git or malformed payload: {:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn socket_path_validation_rejects_relative_traversal_and_symlinks() {
        assert!(validate_broker_socket_path(Path::new("relative.sock")).is_err());
        assert!(validate_broker_socket_path(Path::new("/tmp/../etc/broker.sock")).is_err());
        assert!(validate_broker_socket_path(Path::new("/tmp/./broker.sock")).is_err());

        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let real_dir = tmp.path().join("real");
            let link_dir = tmp.path().join("link");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
            let via_symlink = link_dir.join("broker.sock");
            let err = validate_broker_socket_path(&via_symlink).unwrap_err();
            assert!(err.contains("symlink"), "unexpected error: {err}");

            let clean = real_dir.join("broker.sock");
            // Canonicalize tmp path in case /tmp itself is a symlink (macOS /private/tmp).
            let clean_canon = real_dir.canonicalize().unwrap().join("broker.sock");
            assert!(validate_broker_socket_path(&clean_canon).is_ok());
            let _ = clean;
            // The same directory, no symlink in it: only the spelling is wrong.
            let dir = real_dir.canonicalize().unwrap();
            for spelled in ["./broker.sock", "../real/broker.sock", "broker.sock/."] {
                let path = PathBuf::from(format!("{}/{spelled}", dir.display()));
                let err = validate_broker_socket_path(&path).unwrap_err();
                assert!(err.contains("traversal"), "{spelled}: {err}");
            }
        }
    }

    #[test]
    fn host_broker_rejects_bad_token_and_non_git_payload_with_audit_entries() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let key_path = tmp.path().join("id_ed25519");
            let status = Command::new("ssh-keygen")
                .args([
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-f",
                    key_path.to_str().unwrap(),
                ])
                .status_locked()
                .unwrap();
            assert!(status.success(), "ssh-keygen must succeed");

            let audit = SigningAuditLog::new(32);
            let cfg = SigningBrokerConfig {
                lane_id: "lane-audit-test".to_owned(),
                lane_repo_dir: None,
                auth_token: "super-secret-lane-token".to_owned(),
                signer: HostSigner::SshKeygen {
                    key_path: key_path.clone(),
                    program: PathBuf::from("ssh-keygen"),
                },
                audit: audit.clone(),
            };
            let (handle, server) = start_signing_broker_tcp(cfg).await.unwrap();
            let endpoint = handle.endpoint.clone();
            let serve_task = tokio::spawn(server.serve());

            let commit = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor Alice <alice@example.com> 1700000000 +0000\ncommitter Alice <alice@example.com> 1700000000 +0000\n\nhello\n";

            // 1. Invalid token must fail closed and record RejectedUnauthorized.
            let ep1 = endpoint.clone();
            let err_tok = tokio::task::spawn_blocking(move || {
                send_signing_request(&ep1, "wrong-token", SigningFormat::Ssh, commit)
            })
            .await
            .unwrap()
            .unwrap_err();
            assert!(err_tok.contains("unauthorized"), "{err_tok}");

            // 2. Non-Git payload with valid token must fail closed and record RejectedInvalidPayload.
            let ep2 = endpoint.clone();
            let err_pay = tokio::task::spawn_blocking(move || {
                send_signing_request(
                    &ep2,
                    "super-secret-lane-token",
                    SigningFormat::Ssh,
                    b"not a git commit\n\nssh-auth-challenge",
                )
            })
            .await
            .unwrap()
            .unwrap_err();
            assert!(err_pay.contains("neither a Git commit"), "{err_pay}");

            // 3. Valid commit with valid token must succeed and return an SSH signature.
            let ep3 = endpoint.clone();
            let ok_resp = tokio::task::spawn_blocking(move || {
                send_signing_request(&ep3, "super-secret-lane-token", SigningFormat::Ssh, commit)
            })
            .await
            .unwrap()
            .unwrap();
            let sig_bytes = base64::engine::general_purpose::STANDARD
                .decode(ok_resp.signature_b64.unwrap())
                .unwrap();
            let sig_str = String::from_utf8_lossy(&sig_bytes);
            assert!(sig_str.contains("-----BEGIN SSH SIGNATURE-----"), "{sig_str}");

            let entries = audit.snapshot(10);
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[0].decision, SigningDecision::Signed);
            assert_eq!(entries[1].decision, SigningDecision::RejectedInvalidPayload);
            assert_eq!(entries[2].decision, SigningDecision::RejectedUnauthorized);

            handle.shutdown();
            let _ = serve_task.await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn git_commit_signed_via_host_broker_without_ssh_auth_sock() {
        use crate::test_support::git_in;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let tmp = tempfile::tempdir().unwrap();
            let tmp_canon = tmp.path().canonicalize().unwrap();
            let repo = tmp_canon.join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            git_in(&repo, &["init", "-b", "main"]);
            git_in(&repo, &["config", "user.name", "Broker Tester"]);
            git_in(&repo, &["config", "user.email", "broker@example.com"]);
            std::fs::write(repo.join("hello.txt"), "hello\n").unwrap();
            git_in(&repo, &["add", "hello.txt"]);

            // Generate an ephemeral host-only SSH signing key outside the repo.
            let key_path = tmp_canon.join("host_ed25519");
            let pub_path = tmp_canon.join("host_ed25519.pub");
            let st = Command::new("ssh-keygen")
                .args([
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-f",
                    key_path.to_str().unwrap(),
                ])
                .status_locked()
                .unwrap();
            assert!(st.success());

            let sock_path = tmp_canon.join("broker").join("sign.sock");
            let audit = SigningAuditLog::new(16);
            let token = "lane-token-e2e-0123456789abcdef".to_owned();
            let cfg = SigningBrokerConfig {
                lane_id: "lane-e2e".to_owned(),
                lane_repo_dir: Some(repo.clone()),
                auth_token: token.clone(),
                signer: HostSigner::SshKeygen {
                    key_path: key_path.clone(),
                    program: PathBuf::from("ssh-keygen"),
                },
                audit: audit.clone(),
            };
            let (handle, server) = start_signing_broker_unix(&sock_path, cfg).await.unwrap();
            let endpoint = handle.endpoint.clone();
            let serve_task = tokio::spawn(server.serve());

            // Build a tiny helper script that invokes `ssh-keygen`-style signing
            // by talking to our Unix socket broker (proving the exact wire contract
            // Git uses when SSH_AUTH_SOCK and GPG_AGENT_INFO are unset).
            let helper_script = tmp_canon.join("thin-sign-helper.py");
            std::fs::write(
                &helper_script,
                r#"#!/usr/bin/env python3
import base64, json, os, socket, sys

assert not os.environ.get("SSH_AUTH_SOCK"), "SSH_AUTH_SOCK must be unset"
assert not os.environ.get("GPG_AGENT_INFO"), "GPG_AGENT_INFO must be unset"

buf_path = sys.argv[-1]
with open(buf_path, "rb") as f:
    payload = f.read()

ep = os.environ["WAYLODE_SIGNING_BROKER"]
sock_path = ep[len("unix://"):]
req = json.dumps({
    "token": os.environ["WAYLODE_SIGNING_TOKEN"],
    "format": "ssh",
    "payload_b64": base64.b64encode(payload).decode("ascii"),
}) + "\n"

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.sendall(req.encode("utf-8"))
data = b""
while not data.endswith(b"\n"):
    chunk = s.recv(65536)
    if not chunk:
        break
    data += chunk
s.close()

resp = json.loads(data.decode("utf-8"))
if not resp.get("ok"):
    sys.stderr.write(resp.get("error", "rejected") + "\n")
    sys.exit(1)
with open(buf_path + ".sig", "wb") as f:
    f.write(base64.b64decode(resp["signature_b64"]))
"#,
            )
            .unwrap();
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&helper_script, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }

            let lane_env = signing_lane_env(&endpoint, &token, SigningFormat::Ssh, &helper_script);
            let repo_for_git = repo.clone();
            let commit_out = tokio::task::spawn_blocking(move || {
                let mut cmd = Command::new("git");
                cmd.current_dir(&repo_for_git)
                    .args(["commit", "-S", "-m", "signed via scoped host broker"])
                    .env_remove("SSH_AUTH_SOCK")
                    .env_remove("GPG_AGENT_INFO")
                    .env_remove("XDG_RUNTIME_DIR");
                for (k, v) in lane_env {
                    cmd.env(k, v);
                }
                cmd.output_locked().unwrap()
            })
            .await
            .unwrap();
            assert!(
                commit_out.status.success(),
                "git commit -S failed: {}",
                String::from_utf8_lossy(&commit_out.stderr)
            );

            // Verify the commit signature using Git + allowed_signers containing the host pubkey.
            let pub_key = std::fs::read_to_string(&pub_path).unwrap();
            let allowed_signers = tmp_canon.join("allowed_signers");
            std::fs::write(
                &allowed_signers,
                format!("broker@example.com {}\n", pub_key.trim()),
            )
            .unwrap();
            let verify = Command::new("git")
                .current_dir(&repo)
                .args([
                    "-c",
                    &format!("gpg.ssh.allowedSignersFile={}", allowed_signers.display()),
                    "verify-commit",
                    "HEAD",
                ])
                .output_locked()
                .unwrap();
            assert!(
                verify.status.success(),
                "git verify-commit HEAD failed: {}",
                String::from_utf8_lossy(&verify.stderr)
            );

            let entries = audit.snapshot(5);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].decision, SigningDecision::Signed);
            assert_eq!(entries[0].object_kind, "commit");

            handle.shutdown();
            let _ = serve_task.await;
        });
    }
}
