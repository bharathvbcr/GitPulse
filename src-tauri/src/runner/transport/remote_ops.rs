//! Consent-gated static Linux bootstrap plans and remote operations
//! (`put`, Manvi-gated non-PTY `exec`, and FIFO-safe atomic `file read`/`edit`).
//!
//! # Security invariants
//!
//! - **Consent-gated bootstrap:** installing `waylode-ptyd` or `devmap` on a
//!   remote Linux host requires explicit user consent and is ALWAYS refused on
//!   [`BootstrapTrigger::BackgroundReconnect`]. Every binary artifact is
//!   SHA-256 verified before moving into place, and existing `tmux` fallback
//!   remains intact when bootstrap is declined or unsupported.
//! - **Chunked non-blocking `put`:** hard 16 MiB cap (`MAX_PUT_BYTES`),
//!   chunked base64 framing, SHA-256 verification, `0600` temp path, atomic
//!   rename swap, and pre-open rejection of FIFOs/symlinks/devices.
//! - **Manvi-gated non-PTY `exec`:** never allocates a PTY, enforces
//!   [`RemotePosture::check_permission_mode`], and binds every invocation to a
//!   validated crash-recovery sweep token + `0600` pidfile.
//! - **FIFO-safe atomic `file read` / `file edit`:** performs a `stat`
//!   pre-open check refusing FIFOs, sockets, devices, directories, and
//!   symlinks before opening; edits write to a `0600` sibling temp file and
//!   atomically rename into place.

use super::{sh_quote_posix, valid_remote_dir, RemotePosture};
use crate::runner::error::{Code, RunnerRefusal};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::Path;

/// Maximum payload size for chunked `put` and remote file read/edit (16 MiB).
pub const MAX_PUT_BYTES: usize = 16 * 1024 * 1024;

/// Default chunk size for non-blocking `put` framing (64 KiB).
pub const DEFAULT_PUT_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum single chunk size accepted by [`plan_chunked_put`] (1 MiB).
pub const MAX_PUT_CHUNK_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Consent-gated static Linux bootstrap (waylode-ptyd / devmap) + tmux fallback
// ---------------------------------------------------------------------------

/// Which static Linux helper binary is being bootstrapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapTool {
    WaylodePtyd,
    Devmap,
}

impl BootstrapTool {
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::WaylodePtyd => "waylode-ptyd",
            Self::Devmap => "devmap",
        }
    }
}

/// Supported static Linux target architectures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxArch {
    X86_64,
    Aarch64,
}

impl LinuxArch {
    pub const fn target_triple(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-unknown-linux-musl",
            Self::Aarch64 => "aarch64-unknown-linux-musl",
        }
    }
}

/// What triggered a bootstrap request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapTrigger {
    /// Explicit interactive user action.
    UserConsented,
    /// Automatic background reconnect (ALWAYS refused for binary bootstrap!).
    BackgroundReconnect,
}

/// Explicit fallback plan keeping `tmux` transport intact when static Linux
/// bootstrap is declined or unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BootstrapFallback {
    Tmux { tmux_path: String },
}

/// Input parameters for [`build_bootstrap_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapPlanRequest {
    pub tool: BootstrapTool,
    pub arch: LinuxArch,
    pub version: String,
    /// Required 64-character lowercase hex SHA-256 digest of the static binary.
    pub expected_sha256: String,
    /// Remote installation directory (e.g. `~/.waylode/bin`).
    pub install_dir: String,
    pub trigger: BootstrapTrigger,
    pub user_consented: bool,
    /// Fallback `tmux` binary path kept intact if bootstrap is skipped.
    pub tmux_fallback_path: String,
}

/// Validated, SHA-256-verified remote installation plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapPlan {
    pub tool: BootstrapTool,
    pub target_triple: String,
    pub remote_binary_path: String,
    pub expected_sha256: String,
    pub install_script: String,
    pub fallback: BootstrapFallback,
}

/// Validates SHA-256 hex format (64 hex chars) and normalizes to lowercase.
pub fn normalize_sha256_hex(hex: &str) -> Result<String, RunnerRefusal> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Expected a 64-character hexadecimal SHA-256 digest.",
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Computes lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Verifies `data` against `expected_hex` (constant-length digest check).
pub fn verify_sha256_bytes(data: &[u8], expected_hex: &str) -> Result<(), RunnerRefusal> {
    let expected = normalize_sha256_hex(expected_hex)?;
    let actual = sha256_hex(data);
    if actual != expected {
        return Err(RunnerRefusal::new(
            Code::RemoteFailed,
            format!("SHA-256 verification failed: expected {expected}, got {actual}."),
        ));
    }
    Ok(())
}

/// Builds a consent-gated, SHA-256-verified static Linux bootstrap plan for
/// `waylode-ptyd` or `devmap`, refusing any silent background reconnect trigger.
pub fn build_bootstrap_plan(req: &BootstrapPlanRequest) -> Result<BootstrapPlan, RunnerRefusal> {
    if req.trigger == BootstrapTrigger::BackgroundReconnect || !req.user_consented {
        return Err(RunnerRefusal::new(
            Code::Declined,
            "Remote binary bootstrap requires explicit user consent and never runs silently on \
             background reconnect; keeping tmux fallback.",
        ));
    }
    let sha = normalize_sha256_hex(&req.expected_sha256)?;
    if req.version.is_empty()
        || req.version.len() > 64
        || !req
            .version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid bootstrap binary version string.",
        ));
    }
    if !valid_remote_dir(&req.install_dir) || has_parent_traversal(&req.install_dir) {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid remote bootstrap install directory.",
        ));
    }
    if !super::is_recorded_path(&req.tmux_fallback_path) {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid tmux fallback path.",
        ));
    }

    let bin = req.tool.binary_name();
    let dir_clean = req.install_dir.trim_end_matches('/');
    let remote_binary_path = format!("{dir_clean}/{bin}");
    let quoted_dir = quote_remote_path(dir_clean);
    let quoted_final = quote_remote_path(&remote_binary_path);
    let quoted_tmp = quote_remote_path(&format!("{dir_clean}/.{bin}.{}.tmp", req.version));

    // Remote POSIX script receives the binary stream on stdin, writes it with
    // umask 077, verifies exact SHA-256 before making it executable, and swaps
    // atomically into place. On any verification failure it deletes the temp file.
    let install_script = format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "set -eu; umask 077; \
             mkdir -p {quoted_dir}; chmod 700 {quoted_dir}; \
             if [ -L {quoted_final} ] || [ -p {quoted_final} ]; then echo 'refusing unsafe target' >&2; exit 2; fi; \
             cat > {quoted_tmp}; \
             if command -v sha256sum >/dev/null 2>&1; then \
               got=$(sha256sum {quoted_tmp} | awk '{{print $1}}'); \
             elif command -v shasum >/dev/null 2>&1; then \
               got=$(shasum -a 256 {quoted_tmp} | awk '{{print $1}}'); \
             else \
               rm -f {quoted_tmp}; echo 'no sha256 tool on remote' >&2; exit 3; \
             fi; \
             if [ \"$got\" != '{sha}' ]; then \
               rm -f {quoted_tmp}; echo 'sha256 mismatch' >&2; exit 4; \
             fi; \
             chmod 700 {quoted_tmp}; \
             mv -f {quoted_tmp} {quoted_final}"
        ))
    );

    Ok(BootstrapPlan {
        tool: req.tool,
        target_triple: req.arch.target_triple().to_string(),
        remote_binary_path,
        expected_sha256: sha,
        install_script,
        fallback: BootstrapFallback::Tmux {
            tmux_path: req.tmux_fallback_path.clone(),
        },
    })
}

// ---------------------------------------------------------------------------
// Chunked non-blocking `put` framing (<= 16 MiB, 0600 remote temp path)
// ---------------------------------------------------------------------------

/// One non-blocking upload frame in a chunked `put` transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutFrame {
    pub seq: u32,
    pub total_chunks: u32,
    pub offset: usize,
    pub payload_b64: String,
    pub is_last: bool,
}

/// Complete chunked upload plan with `0600` temp path, SHA-256 verification,
/// and FIFO/symlink guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutPlan {
    pub remote_path: String,
    pub temp_path: String,
    pub total_bytes: usize,
    pub sha256_hex: String,
    pub chunks: Vec<PutFrame>,
    pub remote_receiver_script: String,
}

/// Plans a chunked, non-blocking upload (`put`) of `data` to `remote_path`
/// capped at [`MAX_PUT_BYTES`] (16 MiB), staging to a `0600` remote temp path
/// and verifying SHA-256 before atomic rename.
pub fn plan_chunked_put(
    remote_path: &str,
    data: &[u8],
    chunk_size: usize,
) -> Result<PutPlan, RunnerRefusal> {
    validate_remote_file_path(remote_path)?;
    if data.len() > MAX_PUT_BYTES {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!(
                "File upload ({} bytes) exceeds the {} MiB limit.",
                data.len(),
                MAX_PUT_BYTES / (1024 * 1024)
            ),
        ));
    }
    let effective_chunk = chunk_size.clamp(1024, MAX_PUT_CHUNK_BYTES);
    let digest = sha256_hex(data);
    let short_digest = &digest[..12];
    let (parent_dir, file_name) = split_remote_parent_and_name(remote_path)?;
    let temp_path = format!("{parent_dir}/.{file_name}.waylode-put-{short_digest}.tmp");

    let mut chunks = Vec::new();
    if data.is_empty() {
        chunks.push(PutFrame {
            seq: 0,
            total_chunks: 1,
            offset: 0,
            payload_b64: String::new(),
            is_last: true,
        });
    } else {
        let total = data.len().div_ceil(effective_chunk) as u32;
        for (idx, slice) in data.chunks(effective_chunk).enumerate() {
            let seq = idx as u32;
            chunks.push(PutFrame {
                seq,
                total_chunks: total,
                offset: idx * effective_chunk,
                payload_b64: STANDARD.encode(slice),
                is_last: seq + 1 == total,
            });
        }
    }

    let quoted_parent = quote_remote_path(&parent_dir);
    let quoted_target = quote_remote_path(remote_path);
    let quoted_temp = quote_remote_path(&temp_path);

    // Reads newline-delimited base64 chunks from stdin until EOF, writes to a
    // `0600` temp file, verifies SHA-256, and atomically swaps into place.
    let remote_receiver_script = format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "set -eu; umask 077; \
             if [ -L {quoted_target} ] || [ -p {quoted_target} ] || [ -S {quoted_target} ] || [ -b {quoted_target} ] || [ -c {quoted_target} ] || [ -d {quoted_target} ]; then \
               echo 'refusing non-regular target' >&2; exit 2; \
             fi; \
             mkdir -p {quoted_parent}; \
             rm -f {quoted_temp}; \
             base64 -d > {quoted_temp}; \
             chmod 600 {quoted_temp}; \
             if command -v sha256sum >/dev/null 2>&1; then \
               got=$(sha256sum {quoted_temp} | awk '{{print $1}}'); \
             elif command -v shasum >/dev/null 2>&1; then \
               got=$(shasum -a 256 {quoted_temp} | awk '{{print $1}}'); \
             else \
               rm -f {quoted_temp}; echo 'no sha256 tool' >&2; exit 3; \
             fi; \
             if [ \"$got\" != '{digest}' ]; then \
               rm -f {quoted_temp}; echo 'put sha256 mismatch' >&2; exit 4; \
             fi; \
             mv -f {quoted_temp} {quoted_target}"
        ))
    );

    Ok(PutPlan {
        remote_path: remote_path.to_string(),
        temp_path,
        total_bytes: data.len(),
        sha256_hex: digest,
        chunks,
        remote_receiver_script,
    })
}

/// Reassembles and SHA-256-verifies frames produced by [`plan_chunked_put`].
pub fn reassemble_put_frames(
    frames: &[PutFrame],
    expected_sha256: &str,
) -> Result<Vec<u8>, RunnerRefusal> {
    if frames.is_empty() {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Put frame stream cannot be empty.",
        ));
    }
    let total = frames[0].total_chunks as usize;
    if total != frames.len() {
        return Err(RunnerRefusal::new(
            Code::RemoteFailed,
            format!(
                "Incomplete put stream: expected {total} chunks, received {}.",
                frames.len()
            ),
        ));
    }
    let mut out = Vec::new();
    for (idx, frame) in frames.iter().enumerate() {
        if frame.seq as usize != idx {
            return Err(RunnerRefusal::new(
                Code::RemoteFailed,
                format!(
                    "Out-of-order put chunk: expected seq {idx}, got {}.",
                    frame.seq
                ),
            ));
        }
        if frame.offset != out.len() {
            return Err(RunnerRefusal::new(
                Code::RemoteFailed,
                format!(
                    "Offset mismatch on put chunk {idx}: expected {}, got {}.",
                    out.len(),
                    frame.offset
                ),
            ));
        }
        let decoded = STANDARD.decode(&frame.payload_b64).map_err(|_| {
            RunnerRefusal::new(Code::RemoteFailed, "Invalid base64 payload in put chunk.")
        })?;
        if out.len().saturating_add(decoded.len()) > MAX_PUT_BYTES {
            return Err(RunnerRefusal::new(
                Code::SnapshotRefused,
                "Reassembled put payload exceeds the 16 MiB limit.",
            ));
        }
        out.extend_from_slice(&decoded);
    }
    verify_sha256_bytes(&out, expected_sha256)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Manvi-gated non-PTY `exec` builder with crash-recovery sweep token
// ---------------------------------------------------------------------------

/// Request for building a Manvi-gated non-PTY remote `exec` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub workdir: String,
    pub argv: Vec<String>,
    pub posture: RemotePosture,
    pub permission_mode: Option<String>,
    /// Verified Manvi gate decision token (required when `posture == Gated`).
    pub manvi_gate_token: Option<String>,
    /// Unique hexadecimal sweep token binding the child pidfile for crash
    /// recovery without broad process-name matching.
    pub sweep_token: String,
}

/// Validated non-PTY remote execution script + crash-recovery sweep script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteExecSpec {
    pub remote_script: String,
    pub recovery_sweep_script: String,
    pub sweep_token: String,
    pub posture: RemotePosture,
    /// Always `false`: non-PTY execution over clean pipes.
    pub allocate_tty: bool,
}

/// Validates `sweep_token`: lowercase hex, 16..=64 chars.
pub fn validate_sweep_token(token: &str) -> Result<(), RunnerRefusal> {
    let ok = (16..=64).contains(&token.len())
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if ok {
        Ok(())
    } else {
        Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Crash-recovery sweep token must be 16 to 64 lowercase hex characters.",
        ))
    }
}

/// Builds a Manvi-gated non-PTY remote `exec` command + matching
/// crash-recovery sweep script.
pub fn build_remote_exec(req: &ExecRequest) -> Result<RemoteExecSpec, RunnerRefusal> {
    if !valid_remote_dir(&req.workdir) {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid remote working directory for exec.",
        ));
    }
    if req.argv.is_empty() {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote exec argv cannot be empty.",
        ));
    }
    for arg in &req.argv {
        if arg.contains('\0') {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Remote exec argv contains a NUL byte.",
            ));
        }
    }
    req.posture
        .check_permission_mode(req.permission_mode.as_deref())?;
    if req.posture == RemotePosture::Gated {
        let token = req.manvi_gate_token.as_deref().map(str::trim).unwrap_or("");
        if token.is_empty()
            || token.len() > 128
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Gated remote exec requires a valid Manvi gate token.",
            ));
        }
    }
    validate_sweep_token(&req.sweep_token)?;

    let quoted_dir = quote_remote_path(&req.workdir);
    let quoted_argv: String = req
        .argv
        .iter()
        .map(|a| sh_quote_posix(a))
        .collect::<Vec<_>>()
        .join(" ");
    let pid_file = format!("\"$HOME/.waylode/run/exec-{}.pid\"", req.sweep_token);

    let remote_script = format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "set -eu; umask 077; \
             mkdir -p \"$HOME/.waylode/run\"; chmod 700 \"$HOME/.waylode/run\"; \
             cd {quoted_dir} || exit 97; \
             export WAYLODE_SWEEP_TOKEN='{}'; \
             printf '%s\\n' \"$$\" > {pid_file}; \
             trap 'rm -f {pid_file}' EXIT INT TERM; \
             {quoted_argv}",
            req.sweep_token
        ))
    );

    // Crash-recovery sweep reads only the exact pid recorded in the token's
    // 0600 pidfile and removes it cleanly after signalling.
    let recovery_sweep_script = format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "set -eu; pidf={pid_file}; \
             if [ -f \"$pidf\" ] && [ ! -L \"$pidf\" ]; then \
               pid=$(cat \"$pidf\" 2>/dev/null || true); \
               case \"$pid\" in ''|*[!0-9]*) ;; *) kill -TERM \"$pid\" 2>/dev/null || true ;; esac; \
               rm -f \"$pidf\"; \
             fi"
        ))
    );

    Ok(RemoteExecSpec {
        remote_script,
        recovery_sweep_script,
        sweep_token: req.sweep_token.clone(),
        posture: req.posture,
        allocate_tty: false,
    })
}

// ---------------------------------------------------------------------------
// FIFO-safe atomic `file read` / `file edit` helpers
// ---------------------------------------------------------------------------

/// Builds a remote POSIX `file read` script that runs a `stat` pre-open guard
/// (refusing FIFOs, sockets, devices, directories, and symlinks) and enforces
/// `max_bytes <= MAX_PUT_BYTES` before reading.
pub fn build_remote_file_read_script(
    remote_path: &str,
    max_bytes: usize,
) -> Result<String, RunnerRefusal> {
    validate_remote_file_path(remote_path)?;
    if max_bytes == 0 || max_bytes > MAX_PUT_BYTES {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!("max_bytes must be between 1 and {MAX_PUT_BYTES}."),
        ));
    }
    let quoted = quote_remote_path(remote_path);
    Ok(format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "set -eu; p={quoted}; \
             if [ -L \"$p\" ] || [ -p \"$p\" ] || [ -S \"$p\" ] || [ -b \"$p\" ] || [ -c \"$p\" ] || [ -d \"$p\" ] || [ ! -f \"$p\" ]; then \
               echo 'refusing non-regular file (FIFO/symlink/device/dir)' >&2; exit 2; \
             fi; \
             size=$(wc -c < \"$p\" | tr -d '[:space:]'); \
             if [ \"$size\" -gt {max_bytes} ]; then \
               echo 'file exceeds max_bytes limit' >&2; exit 3; \
             fi; \
             cat \"$p\""
        ))
    ))
}

/// Plan for a FIFO-safe atomic `file edit` (`0600` temp file + atomic swap).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFileEditPlan {
    pub remote_path: String,
    pub temp_path: String,
    pub sha256_hex: String,
    pub payload_b64: String,
    pub remote_script: String,
}

/// Builds a remote FIFO-safe atomic `file edit` plan: refuses FIFOs, symlinks,
/// devices, sockets, and directories pre-open, stages to a `0600` temp path,
/// checks SHA-256, and swaps atomically via `mv`.
pub fn build_remote_file_edit_plan(
    remote_path: &str,
    new_content: &[u8],
) -> Result<RemoteFileEditPlan, RunnerRefusal> {
    let put = plan_chunked_put(remote_path, new_content, MAX_PUT_CHUNK_BYTES)?;
    Ok(RemoteFileEditPlan {
        remote_path: put.remote_path,
        temp_path: put.temp_path,
        sha256_hex: put.sha256_hex,
        payload_b64: STANDARD.encode(new_content),
        remote_script: put.remote_receiver_script,
    })
}

/// Reads a regular file locally with a `lstat` pre-open check that refuses
/// FIFOs, symlinks, sockets, block/char devices, and directories BEFORE
/// calling `open()`, then verifies `(dev, ino)` after open and bounds reads to
/// `max_bytes`.
pub fn read_regular_file_fifo_safe(
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, RunnerRefusal> {
    if max_bytes == 0 || max_bytes > MAX_PUT_BYTES {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!("max_bytes must be between 1 and {MAX_PUT_BYTES}."),
        ));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        RunnerRefusal::new(
            Code::RemoteFailed,
            format!("stat pre-open check failed: {e}"),
        )
    })?;
    refuse_non_regular_metadata(&meta, "read")?;
    if meta.len() > max_bytes as u64 {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!("File exceeds maximum read size ({max_bytes} bytes)."),
        ));
    }
    let file = std::fs::File::open(path).map_err(|e| {
        RunnerRefusal::new(
            Code::RemoteFailed,
            format!("Failed to open regular file: {e}"),
        )
    })?;
    let opened_meta = file.metadata().map_err(|e| {
        RunnerRefusal::new(Code::RemoteFailed, format!("fstat failed after open: {e}"))
    })?;
    refuse_non_regular_metadata(&opened_meta, "read")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.dev() != opened_meta.dev() || meta.ino() != opened_meta.ino() {
            return Err(RunnerRefusal::new(
                Code::RemoteFailed,
                "File changed between pre-open stat and open (TOCTOU refusal).",
            ));
        }
    }
    let mut out = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take((max_bytes as u64) + 1)
        .read_to_end(&mut out)
        .map_err(|e| RunnerRefusal::new(Code::RemoteFailed, format!("Read failed: {e}")))?;
    if out.len() > max_bytes {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!("File grew past maximum read size ({max_bytes} bytes)."),
        ));
    }
    Ok(out)
}

fn normalize_atomic_write_target(path: &Path) -> Result<std::borrow::Cow<'_, Path>, RunnerRefusal> {
    let Some(parent) = path.parent() else {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Target file path has no parent directory.",
        ));
    };
    // A bare relative filename (e.g. `Path::new("notes.txt")`) has an empty
    // parent; qualify it with `.` so the shared writer stages it in the
    // current working directory as before.
    if parent.as_os_str().is_empty() {
        Ok(std::borrow::Cow::Owned(Path::new(".").join(path)))
    } else {
        Ok(std::borrow::Cow::Borrowed(path))
    }
}

/// Atomically writes `data` to `path` via a sibling `0600` temp file and
/// `rename`, refusing FIFOs, symlinks, sockets, devices, and directories at
/// `path` before touching disk.
pub fn write_file_atomic_0600(path: &Path, data: &[u8]) -> Result<(), RunnerRefusal> {
    if data.len() > MAX_PUT_BYTES {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!(
                "Write exceeds the {} MiB limit.",
                MAX_PUT_BYTES / (1024 * 1024)
            ),
        ));
    }
    if let Ok(existing) = std::fs::symlink_metadata(path) {
        refuse_non_regular_metadata(&existing, "edit")?;
    }
    let target = normalize_atomic_write_target(path)?;
    let options = crate::atomic_file::PrivateWriteOptions {
        create_parent_dir: false,
        ..crate::atomic_file::PrivateWriteOptions::DURABLE
    };
    crate::atomic_file::write_private_atomic(&target, data, options).map_err(|err| {
        use crate::atomic_file::AtomicWriteError;
        match err {
            AtomicWriteError::MissingParent { .. } => RunnerRefusal::new(
                Code::InvalidConfig,
                "Target file path has no parent directory.",
            ),
            AtomicWriteError::CreateDir { source, .. }
            | AtomicWriteError::OpenTemp { source, .. }
            | AtomicWriteError::WriteOrSync { source, .. } => RunnerRefusal::new(
                Code::RemoteFailed,
                format!("Failed to stage 0600 temp file: {source}"),
            ),
            AtomicWriteError::Rename { source, .. } => RunnerRefusal::new(
                Code::RemoteFailed,
                format!("Failed to atomically swap edited file: {source}"),
            ),
        }
    })
}

fn refuse_non_regular_metadata(meta: &std::fs::Metadata, op: &str) -> Result<(), RunnerRefusal> {
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!("Refusing file {op} on symlink."),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        if ft.is_fifo() {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                format!("Refusing file {op} on FIFO / named pipe."),
            ));
        }
        if ft.is_socket() || ft.is_block_device() || ft.is_char_device() {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                format!("Refusing file {op} on special device/socket."),
            ));
        }
    }
    if !ft.is_file() {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!("Refusing file {op} on non-regular path."),
        ));
    }
    Ok(())
}

fn validate_remote_file_path(path: &str) -> Result<(), RunnerRefusal> {
    if !valid_remote_dir(path) || path == "/" || path == "~" || path.ends_with('/') {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote file path must be an absolute or ~/ file path.",
        ));
    }
    if has_parent_traversal(path) {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote file path must not contain '..' traversal segments.",
        ));
    }
    Ok(())
}

fn has_parent_traversal(path: &str) -> bool {
    path.split('/').any(|seg| seg == "..")
}

fn split_remote_parent_and_name(path: &str) -> Result<(String, String), RunnerRefusal> {
    let Some((parent, name)) = path.rsplit_once('/') else {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote file path has no directory separator.",
        ));
    };
    if name.is_empty() || name == "." || name == ".." {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid remote file name.",
        ));
    }
    let parent_dir = if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    };
    Ok((parent_dir, name.to_string()))
}

fn quote_remote_path(path: &str) -> String {
    if path == "~" {
        "~".to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("~/{}", sh_quote_posix(rest))
    } else {
        sh_quote_posix(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn bootstrap_refuses_background_reconnect_and_unconsented_requests() {
        let mut req = BootstrapPlanRequest {
            tool: BootstrapTool::WaylodePtyd,
            arch: LinuxArch::X86_64,
            version: "0.2.0".into(),
            expected_sha256: SAMPLE_SHA.into(),
            install_dir: "~/.waylode/bin".into(),
            trigger: BootstrapTrigger::BackgroundReconnect,
            user_consented: true,
            tmux_fallback_path: "/usr/bin/tmux".into(),
        };
        assert_eq!(
            build_bootstrap_plan(&req).unwrap_err().code,
            Code::Declined,
            "background reconnect must never silently bootstrap"
        );

        req.trigger = BootstrapTrigger::UserConsented;
        req.user_consented = false;
        assert_eq!(
            build_bootstrap_plan(&req).unwrap_err().code,
            Code::Declined,
            "unconsented bootstrap must be declined"
        );

        req.user_consented = true;
        let plan = build_bootstrap_plan(&req).unwrap();
        assert_eq!(plan.remote_binary_path, "~/.waylode/bin/waylode-ptyd");
        assert_eq!(plan.target_triple, "x86_64-unknown-linux-musl");
        assert!(plan.install_script.contains(SAMPLE_SHA));
        assert!(plan.install_script.contains("umask 077"));
        assert_eq!(
            plan.fallback,
            BootstrapFallback::Tmux {
                tmux_path: "/usr/bin/tmux".into()
            }
        );
    }

    #[test]
    fn chunked_put_enforces_16_mib_cap_and_roundtrips_with_sha256() {
        let data: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        let plan = plan_chunked_put("~/work/payload.bin", &data, 4096).unwrap();
        assert_eq!(plan.total_bytes, data.len());
        assert_eq!(plan.chunks.len(), 3);
        assert!(plan.chunks.last().unwrap().is_last);
        assert!(plan.remote_receiver_script.contains("chmod 600"));
        assert!(plan.remote_receiver_script.contains(&plan.sha256_hex));

        let restored = reassemble_put_frames(&plan.chunks, &plan.sha256_hex).unwrap();
        assert_eq!(restored, data);

        // Tampered digest fails closed.
        assert_eq!(
            reassemble_put_frames(&plan.chunks, SAMPLE_SHA)
                .unwrap_err()
                .code,
            Code::RemoteFailed
        );

        // Over 16 MiB refused before framing.
        let oversized = vec![0u8; MAX_PUT_BYTES + 1];
        assert_eq!(
            plan_chunked_put("/tmp/big.bin", &oversized, DEFAULT_PUT_CHUNK_BYTES)
                .unwrap_err()
                .code,
            Code::SnapshotRefused
        );

        // Path traversal refused.
        assert!(plan_chunked_put("/tmp/../etc/passwd", b"x", 4096).is_err());
    }

    #[test]
    fn remote_exec_is_non_pty_enforces_posture_and_emits_sweep_token() {
        let ungated_bypass = ExecRequest {
            workdir: "/srv/app".into(),
            argv: vec!["cargo".into(), "test".into()],
            posture: RemotePosture::Ungated,
            permission_mode: Some("bypass".into()),
            manvi_gate_token: None,
            sweep_token: "0123456789abcdef".into(),
        };
        assert_eq!(
            build_remote_exec(&ungated_bypass).unwrap_err().code,
            Code::ModeNotAllowedRemotely
        );

        // Gated without Manvi token is refused.
        let missing_token = ExecRequest {
            posture: RemotePosture::Gated,
            permission_mode: Some("edit".into()),
            manvi_gate_token: None,
            ..ungated_bypass.clone()
        };
        assert_eq!(
            build_remote_exec(&missing_token).unwrap_err().code,
            Code::InvalidConfig
        );

        let valid = ExecRequest {
            posture: RemotePosture::Gated,
            permission_mode: Some("edit".into()),
            manvi_gate_token: Some("manvi-ok-12345".into()),
            ..ungated_bypass
        };
        let spec = build_remote_exec(&valid).unwrap();
        assert!(!spec.allocate_tty);
        assert!(spec.remote_script.contains("WAYLODE_SWEEP_TOKEN"));
        assert!(spec.remote_script.contains("0123456789abcdef"));
        assert!(spec
            .recovery_sweep_script
            .contains("exec-0123456789abcdef.pid"));
    }

    #[cfg(unix)]
    #[test]
    fn fifo_safe_read_and_atomic_0600_write_refuse_fifos_and_symlinks() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("notes.txt");
        write_file_atomic_0600(&target, b"hello remote ops").unwrap();
        let mode = std::fs::symlink_metadata(&target)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            read_regular_file_fifo_safe(&target, 1024).unwrap(),
            b"hello remote ops"
        );

        // Symlink refused on both read and write.
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            read_regular_file_fifo_safe(&link, 1024).unwrap_err().code,
            Code::InvalidConfig
        );
        assert_eq!(
            write_file_atomic_0600(&link, b"nope").unwrap_err().code,
            Code::InvalidConfig
        );

        // Real FIFO refused pre-open (never blocks!).
        let fifo = dir.path().join("pipe.fifo");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid C path to a temp directory we own.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_regular_file_fifo_safe(&fifo, 1024).unwrap_err().code,
            Code::InvalidConfig
        );
        assert_eq!(
            write_file_atomic_0600(&fifo, b"nope").unwrap_err().code,
            Code::InvalidConfig
        );

        // Remote read script also embeds pre-open FIFO/symlink check.
        let script = build_remote_file_read_script("/srv/app/file.txt", 4096).unwrap();
        assert!(script.contains("[ -p \"$p\" ]"));
        assert!(script.contains("[ -L \"$p\" ]"));
    }

    #[test]
    fn write_file_atomic_0600_normalizes_bare_relative_and_handles_long_basenames() {
        assert_eq!(
            normalize_atomic_write_target(Path::new(""))
                .unwrap_err()
                .code,
            Code::InvalidConfig
        );
        assert_eq!(
            normalize_atomic_write_target(Path::new("/"))
                .unwrap_err()
                .code,
            Code::InvalidConfig
        );
        assert_eq!(
            normalize_atomic_write_target(Path::new("notes.txt"))
                .unwrap()
                .as_ref(),
            Path::new("./notes.txt")
        );
        assert_eq!(
            normalize_atomic_write_target(Path::new("./notes.txt"))
                .unwrap()
                .as_ref(),
            Path::new("./notes.txt")
        );

        let dir = tempfile::tempdir().unwrap();
        let long_target = dir.path().join("x".repeat(250));
        write_file_atomic_0600(&long_target, b"long-name-ok").unwrap();
        assert_eq!(std::fs::read(&long_target).unwrap(), b"long-name-ok");
    }
}
