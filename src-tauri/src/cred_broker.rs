// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-VM ephemeral in-memory credential broker client (Unix domain socket or
//! inherited `socketpair` FD).
//!
//! Strictly Unix-only (zero Windows Named Pipes, zero third-party secret-store
//! crates). When configured via `WAYLODE_CRED_BROKER_SOCKET` or
//! `WAYLODE_CRED_BROKER_FD`, authorized binaries (`wayloded`, `waylode-mcp`, and
//! the desktop `waylode` app) retrieve scoped trust anchors, Claude keys, and
//! forge tokens from the in-memory broker without touching disk, `secret-tool`,
//! D-Bus, or macOS `SecItems`.
//!
//! Agent-lane binaries (`waylode-hook`, `waylode-ptyd`) NEVER call
//! [`declare_broker_reader`] and are additionally rejected by the broker's
//! `SO_PEERCRED` + executable allowlist policy.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::Mutex;
use zeroize::Zeroizing;

/// Environment variable naming the `0600` Unix domain socket path of the broker.
pub const BROKER_SOCKET_ENV: &str = "WAYLODE_CRED_BROKER_SOCKET";
/// Environment variable naming an inherited pre-connected `socketpair` FD (>= 3).
pub const BROKER_FD_ENV: &str = "WAYLODE_CRED_BROKER_FD";
/// Optional fallback scoped role token presented to the broker alongside
/// `SO_PEERCRED` when a per-scope token variable is unset.
pub const BROKER_TOKEN_ENV: &str = "WAYLODE_CRED_BROKER_TOKEN";
/// Per-scope role token for `trust_anchor` requests.
pub const BROKER_TOKEN_TRUST_ANCHOR_ENV: &str = "WAYLODE_CRED_BROKER_TOKEN_TRUST_ANCHOR";
/// Per-scope role token for `claude_key` requests.
pub const BROKER_TOKEN_CLAUDE_KEY_ENV: &str = "WAYLODE_CRED_BROKER_TOKEN_CLAUDE_KEY";
/// Per-scope role token for `forge_token` requests.
pub const BROKER_TOKEN_FORGE_TOKEN_ENV: &str = "WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN";

#[cfg(unix)]
const BROKER_TOKEN_ENV_VARS: [&str; 4] = [
    BROKER_TOKEN_TRUST_ANCHOR_ENV,
    BROKER_TOKEN_CLAUDE_KEY_ENV,
    BROKER_TOKEN_FORGE_TOKEN_ENV,
    BROKER_TOKEN_ENV,
];

/// Enables strict descriptor-only mode when set to a truthy value (`1`/`true`/`yes`/`on`),
/// refusing filesystem socket handoff and failing closed if no inherited `socketpair` FD is present.
pub const BROKER_FD_ONLY_ENV: &str = "WAYLODE_CRED_BROKER_FD_ONLY";

/// All broker environment variables across Waylode and Manvi that must be
/// stripped from agent-lane child processes (`waylode-hook`, `waylode-ptyd`).
pub const ALL_BROKER_ENV_VARS: &[&str] = &[
    BROKER_SOCKET_ENV,
    BROKER_FD_ENV,
    BROKER_TOKEN_ENV,
    BROKER_TOKEN_TRUST_ANCHOR_ENV,
    BROKER_TOKEN_CLAUDE_KEY_ENV,
    BROKER_TOKEN_FORGE_TOKEN_ENV,
    BROKER_FD_ONLY_ENV,
    "MANVI_CRED_BROKER_SOCKET",
    "MANVI_CRED_BROKER_FD",
    "MANVI_CRED_BROKER_TOKEN",
    "MANVI_CRED_BROKER_FD_ONLY",
];

/// Programmatic toggle for strict descriptor-only broker mode (mirrors
/// `Manvi/manvi/credentials/brokersource_unix.go` `SetBrokerFDOnly`).
static BROKER_FD_ONLY: AtomicBool = AtomicBool::new(false);

/// Enables or disables strict descriptor-only credential broker mode.
pub fn set_broker_fd_only(strict: bool) {
    BROKER_FD_ONLY.store(strict, Ordering::SeqCst);
}

/// Reports whether strict descriptor-only broker mode is enabled either
/// programmatically via [`set_broker_fd_only`] or via `WAYLODE_CRED_BROKER_FD_ONLY`.
pub fn is_broker_fd_only() -> bool {
    if BROKER_FD_ONLY.load(Ordering::SeqCst) {
        return true;
    }
    #[cfg(unix)]
    {
        env_non_empty(BROKER_FD_ONLY_ENV)
            .as_deref()
            .is_some_and(parse_env_opt_in)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Strips all Waylode and Manvi credential broker environment variables from `cmd`.
pub fn strip_broker_env(cmd: &mut std::process::Command) {
    for var in ALL_BROKER_ENV_VARS {
        cmd.env_remove(var);
    }
}

#[cfg(unix)]
fn parse_env_opt_in(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether this process is an authorized headless broker reader (`wayloded` or
/// `waylode-mcp`). Never set by `waylode-hook` or `waylode-ptyd`.
static BROKER_READER: AtomicBool = AtomicBool::new(false);

/// Declares this process authorized to read scoped credentials from the
/// per-VM ephemeral credential broker and loads + scrubs broker role token
/// environment variables into [`Zeroizing`] memory. Called ONLY by `wayloded`
/// and `waylode-mcp` (pinned by contract test).
pub fn declare_broker_reader() {
    BROKER_READER.store(true, Ordering::SeqCst);
    let _ = load_and_scrub_env_tokens();
}

/// Whether [`declare_broker_reader`] ran in this process.
pub fn is_broker_reader() -> bool {
    BROKER_READER.load(Ordering::SeqCst)
}

/// Whether this process may read from the broker: either the desktop app
/// (`declare_key_owner`) or an explicitly authorized headless daemon
/// (`wayloded` / `waylode-mcp`).
pub(crate) fn is_authorized_reader() -> bool {
    crate::harness::claude_key::is_key_owner() || is_broker_reader()
}

/// Result of a non-blocking sub-millisecond broker liveness probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerHealth {
    /// No broker socket or inherited FD is configured in the environment.
    Unconfigured,
    /// Broker socket/FD passed ownership/mode checks and answered `ping`.
    Ready,
    /// Broker is configured but unreachable, misconfigured, or rejected `ping`.
    Unavailable(String),
}

/// Returns `true` when a broker socket path, inherited FD, or strict
/// descriptor-only mode (`WAYLODE_CRED_BROKER_FD_ONLY`) is configured.
/// Always `false` off Unix, where the broker does not exist, so callers need no
/// platform gate of their own.
pub fn is_configured() -> bool {
    #[cfg(unix)]
    {
        env_non_empty(BROKER_FD_ENV).is_some()
            || env_non_empty(BROKER_SOCKET_ENV).is_some()
            || is_broker_fd_only()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum BrokerRequest<'a> {
    Ping,
    Get {
        scope: &'a str,
        key: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        role_token: Option<&'a str>,
    },
    Exists {
        scope: &'a str,
        key: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        role_token: Option<&'a str>,
    },
}

#[derive(Debug, Deserialize)]
struct BrokerResponse {
    ok: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    present: Option<bool>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Per-scope role tokens held strictly in [`Zeroizing`] memory.
///
/// Each scope looks up its dedicated token first and falls back to `fallback`
/// (`WAYLODE_CRED_BROKER_TOKEN`) only when the per-scope token is unset.
#[derive(Clone, Default)]
pub struct ScopeRoleTokens {
    pub trust_anchor: Option<Zeroizing<String>>,
    pub claude_key: Option<Zeroizing<String>>,
    pub forge_token: Option<Zeroizing<String>>,
    pub fallback: Option<Zeroizing<String>>,
}

impl ScopeRoleTokens {
    /// Resolves the role token to present for `scope`, falling back to
    /// `fallback` only when the per-scope token is unset.
    pub fn token_for_scope(&self, scope: &str) -> Option<&str> {
        let scoped = match scope {
            "trust_anchor" => self.trust_anchor.as_deref(),
            "claude_key" => self.claude_key.as_deref(),
            "forge_token" => self.forge_token.as_deref(),
            _ => None,
        };
        scoped.or(self.fallback.as_deref()).map(String::as_str)
    }
}

impl fmt::Debug for ScopeRoleTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeRoleTokens")
            .field(
                "trust_anchor",
                &self.trust_anchor.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "claude_key",
                &self.claude_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "forge_token",
                &self.forge_token.as_ref().map(|_| "<redacted>"),
            )
            .field("fallback", &self.fallback.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[cfg(unix)]
static CACHED_ENV_TOKENS: Mutex<Option<ScopeRoleTokens>> = Mutex::new(None);

/// Loads broker role tokens from the process environment into [`Zeroizing`]
/// memory, caches them for subsequent [`BrokerClient::from_env`] calls, and
/// scrubs all broker token environment variables from the process environment.
pub fn load_and_scrub_env_tokens() -> ScopeRoleTokens {
    #[cfg(unix)]
    {
        let mut guard = CACHED_ENV_TOKENS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let any_env_present = BROKER_TOKEN_ENV_VARS
            .iter()
            .any(|key| std::env::var_os(key).is_some());
        if any_env_present {
            let loaded = ScopeRoleTokens {
                trust_anchor: env_non_empty(BROKER_TOKEN_TRUST_ANCHOR_ENV).map(Zeroizing::new),
                claude_key: env_non_empty(BROKER_TOKEN_CLAUDE_KEY_ENV).map(Zeroizing::new),
                forge_token: env_non_empty(BROKER_TOKEN_FORGE_TOKEN_ENV).map(Zeroizing::new),
                fallback: env_non_empty(BROKER_TOKEN_ENV).map(Zeroizing::new),
            };
            for key in BROKER_TOKEN_ENV_VARS {
                std::env::remove_var(key);
            }
            *guard = Some(loaded.clone());
            loaded
        } else {
            guard.clone().unwrap_or_default()
        }
    }
    #[cfg(not(unix))]
    {
        ScopeRoleTokens::default()
    }
}

/// Clears cached in-memory environment tokens (intended for hermetic tests).
pub fn clear_cached_env_tokens() {
    #[cfg(unix)]
    {
        let mut guard = CACHED_ENV_TOKENS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }
}

/// Client bound to a specific Unix domain socket path (or the environment's
/// configured socket / inherited FD).
#[derive(Debug, Clone)]
pub struct BrokerClient {
    socket_path: Option<PathBuf>,
    tokens: ScopeRoleTokens,
    fd_only: bool,
}

impl BrokerClient {
    /// Constructs a client targeting the environment's configured broker.
    ///
    /// Inherited `socketpair` descriptors (`WAYLODE_CRED_BROKER_FD`) take
    /// precedence over deprecated filesystem socket paths
    /// (`WAYLODE_CRED_BROKER_SOCKET`). When `WAYLODE_CRED_BROKER_FD_ONLY` (or
    /// [`set_broker_fd_only`]) is active, filesystem socket handoff is refused
    /// and the client fails closed if no inherited descriptor is present.
    ///
    /// Loads per-scope role tokens (`WAYLODE_CRED_BROKER_TOKEN_TRUST_ANCHOR`,
    /// `WAYLODE_CRED_BROKER_TOKEN_CLAUDE_KEY`,
    /// `WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN`) and the fallback
    /// `WAYLODE_CRED_BROKER_TOKEN` into [`Zeroizing`] memory and scrubs them
    /// from the process environment.
    pub fn from_env() -> Self {
        #[cfg(unix)]
        {
            let fd_only = is_broker_fd_only();
            let has_fd = env_non_empty(BROKER_FD_ENV).is_some();
            Self {
                socket_path: if fd_only || has_fd {
                    None
                } else {
                    env_non_empty(BROKER_SOCKET_ENV).map(PathBuf::from)
                },
                tokens: load_and_scrub_env_tokens(),
                fd_only,
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                socket_path: None,
                tokens: ScopeRoleTokens::default(),
                fd_only: false,
            }
        }
    }

    /// Constructs a client targeting an explicit Unix domain socket path with a
    /// single fallback role token.
    pub fn for_socket(socket_path: PathBuf, role_token: Option<String>) -> Self {
        Self {
            socket_path: Some(socket_path),
            tokens: ScopeRoleTokens {
                fallback: role_token.map(Zeroizing::new),
                ..ScopeRoleTokens::default()
            },
            fd_only: false,
        }
    }

    /// Constructs a client targeting an explicit Unix domain socket path with
    /// distinct per-scope role tokens.
    pub fn for_socket_with_tokens(socket_path: PathBuf, tokens: ScopeRoleTokens) -> Self {
        Self {
            socket_path: Some(socket_path),
            tokens,
            fd_only: false,
        }
    }

    /// Enables or disables strict descriptor-only mode on this client instance.
    pub fn with_fd_only(mut self, strict: bool) -> Self {
        self.fd_only = strict;
        if strict {
            self.socket_path = None;
        }
        self
    }

    /// Sub-millisecond non-blocking health probe (`op: "ping"`).
    pub fn probe(&self) -> BrokerHealth {
        if !self.fd_only && self.socket_path.is_none() && !is_configured() {
            return BrokerHealth::Unconfigured;
        }
        match self.send_request(&BrokerRequest::Ping, std::time::Duration::from_millis(50)) {
            Ok(resp) if resp.ok => BrokerHealth::Ready,
            Ok(resp) => BrokerHealth::Unavailable(
                resp.error
                    .unwrap_or_else(|| "credential broker rejected health probe".into()),
            ),
            Err(reason) => BrokerHealth::Unavailable(reason),
        }
    }

    /// Fetches a 32-byte trust anchor key from the `trust_anchor` scope.
    pub fn fetch_trust_anchor_32(&self, account: &str) -> Result<Zeroizing<[u8; 32]>, String> {
        let resp = self.send_request(
            &BrokerRequest::Get {
                scope: "trust_anchor",
                key: account,
                role_token: self.tokens.token_for_scope("trust_anchor"),
            },
            std::time::Duration::from_millis(250),
        )?;
        if !resp.ok {
            return Err(resp.error.unwrap_or_else(|| {
                format!(
                    "credential broker denied trust_anchor '{account}' ({})",
                    resp.code.as_deref().unwrap_or("error")
                )
            }));
        }
        let raw =
            Zeroizing::new(resp.value.ok_or_else(|| {
                format!("credential broker returned empty trust_anchor '{account}'")
            })?);
        decode_32_bytes(&raw, account)
    }

    /// Fetches a Claude API key or setup token from the `claude_key` scope.
    /// Returns `Ok(None)` only when the broker explicitly reports `not_found`.
    pub fn fetch_claude_key(&self, key: &str) -> Result<Option<Zeroizing<String>>, String> {
        let resp = self.send_request(
            &BrokerRequest::Get {
                scope: "claude_key",
                key,
                role_token: self.tokens.token_for_scope("claude_key"),
            },
            std::time::Duration::from_millis(250),
        )?;
        if !resp.ok {
            if resp.code.as_deref() == Some("not_found") {
                return Ok(None);
            }
            return Err(resp
                .error
                .unwrap_or_else(|| format!("credential broker refused claude_key '{key}'")));
        }
        Ok(resp.value.map(Zeroizing::new))
    }

    /// Checks whether a Claude key or setup token is provisioned without fetching secret bytes.
    pub fn exists_claude_key(&self, key: &str) -> Result<bool, String> {
        let resp = self.send_request(
            &BrokerRequest::Exists {
                scope: "claude_key",
                key,
                role_token: self.tokens.token_for_scope("claude_key"),
            },
            std::time::Duration::from_millis(250),
        )?;
        if !resp.ok {
            return Err(resp.error.unwrap_or_else(|| {
                format!("credential broker refused exists claude_key '{key}'")
            }));
        }
        Ok(resp.present.unwrap_or(false))
    }

    /// Fetches a forge or tracker token from the `forge_token` scope.
    /// Returns `Ok(None)` only when the broker explicitly reports `not_found`.
    pub fn fetch_forge_token(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let key = format!("{service}/{account}");
        let resp = self.send_request(
            &BrokerRequest::Get {
                scope: "forge_token",
                key: &key,
                role_token: self.tokens.token_for_scope("forge_token"),
            },
            std::time::Duration::from_millis(250),
        )?;
        if !resp.ok {
            if resp.code.as_deref() == Some("not_found") {
                return Ok(None);
            }
            return Err(resp
                .error
                .unwrap_or_else(|| format!("credential broker refused forge_token '{key}'")));
        }
        Ok(resp.value.map(Zeroizing::new))
    }

    #[cfg(unix)]
    fn send_request(
        &self,
        req: &BrokerRequest<'_>,
        timeout: std::time::Duration,
    ) -> Result<BrokerResponse, String> {
        if self.fd_only {
            let Some(fd_raw) = env_non_empty(BROKER_FD_ENV) else {
                return Err(format!(
                    "credential broker: strict descriptor-only mode ({BROKER_FD_ONLY_ENV}) requires an inherited socketpair descriptor via {BROKER_FD_ENV}; filesystem socket handoff is disabled"
                ));
            };
            return unix_transport::send_over_inherited_fd(&fd_raw, req, timeout);
        }
        if let Some(path) = &self.socket_path {
            return unix_transport::send_over_socket(path, req, timeout);
        }
        if let Some(fd_raw) = env_non_empty(BROKER_FD_ENV) {
            return unix_transport::send_over_inherited_fd(&fd_raw, req, timeout);
        }
        Err("credential broker is not configured".into())
    }

    #[cfg(not(unix))]
    fn send_request(
        &self,
        _req: &BrokerRequest<'_>,
        _timeout: std::time::Duration,
    ) -> Result<BrokerResponse, String> {
        Err("credential broker is supported only on Unix hosts".into())
    }
}

/// Probes the environment-configured broker.
pub fn probe_broker() -> BrokerHealth {
    BrokerClient::from_env().probe()
}

/// Fetches a forge token from the environment-configured broker.
pub fn fetch_forge_token(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    BrokerClient::from_env().fetch_forge_token(service, account)
}

fn decode_32_bytes(raw: &str, account: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Zeroizing::new([0u8; 32]);
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
                .map_err(|_| format!("trust anchor '{account}' has invalid hex encoding"))?;
        }
        return Ok(out);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| format!("trust anchor '{account}' has invalid base64 encoding"))?;
    if decoded.len() != 32 {
        return Err(format!(
            "trust anchor '{account}' expected 32 bytes, got {}",
            decoded.len()
        ));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&decoded);
    Ok(out)
}

#[cfg(unix)]
mod unix_transport {
    use super::{BrokerRequest, BrokerResponse};
    use std::io::{Read, Write};
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::io::FromRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use zeroize::Zeroizing;

    /// Maximum serialized JSON frame size accepted from the broker (64 KiB).
    const MAX_FRAME_BYTES: usize = 64 * 1024;

    /// Verifies that `path` is a real Unix socket owned by the current effective
    /// UID with mode `0600`, inside a `0700` directory owned by the same UID.
    /// Fails closed on symlinks, wrong ownership, or overly permissive modes.
    pub(super) fn verify_socket_security(path: &Path) -> Result<(), String> {
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let my_uid = unsafe { libc::geteuid() };

        let meta = std::fs::symlink_metadata(path).map_err(|e| {
            format!(
                "credential broker socket unreachable ({}): {e}",
                path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
            return Err(format!(
                "credential broker path {} is not a Unix domain socket",
                path.display()
            ));
        }
        if meta.uid() != my_uid {
            return Err(format!(
                "credential broker socket {} is owned by uid {}, expected {my_uid}",
                path.display(),
                meta.uid()
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(format!(
                "credential broker socket {} has mode {:04o}, required 0600",
                path.display(),
                mode
            ));
        }
        if let Some(parent) = path.parent() {
            let pmeta = std::fs::symlink_metadata(parent).map_err(|e| {
                format!(
                    "credential broker runtime directory unreadable ({}): {e}",
                    parent.display()
                )
            })?;
            if pmeta.file_type().is_symlink() || !pmeta.is_dir() {
                return Err(format!(
                    "credential broker runtime directory {} must not be a symlink",
                    parent.display()
                ));
            }
            if pmeta.uid() != my_uid {
                return Err(format!(
                    "credential broker runtime directory {} is owned by uid {}, expected {my_uid}",
                    parent.display(),
                    pmeta.uid()
                ));
            }
            let pmode = pmeta.permissions().mode() & 0o777;
            if pmode != 0o700 {
                return Err(format!(
                    "credential broker runtime directory {} has mode {:04o}, required 0700",
                    parent.display(),
                    pmode
                ));
            }
        }
        Ok(())
    }

    pub(super) fn send_over_socket(
        path: &Path,
        req: &BrokerRequest<'_>,
        timeout: Duration,
    ) -> Result<BrokerResponse, String> {
        verify_socket_security(path)?;
        let mut stream = UnixStream::connect(path).map_err(|e| {
            format!(
                "failed connecting to credential broker {}: {e}",
                path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        round_trip(&mut stream, req)
    }

    pub(super) fn send_over_inherited_fd(
        fd_raw: &str,
        req: &BrokerRequest<'_>,
        timeout: Duration,
    ) -> Result<BrokerResponse, String> {
        static INHERITED: OnceLock<Mutex<Option<(i32, UnixStream)>>> = OnceLock::new();
        let fd: i32 = fd_raw
            .parse()
            .ok()
            .filter(|&n| n >= 3)
            .ok_or_else(|| "invalid WAYLODE_CRED_BROKER_FD descriptor number".to_string())?;

        let lock = INHERITED.get_or_init(|| Mutex::new(None));
        let mut guard = lock
            .lock()
            .map_err(|_| "credential broker FD lock poisoned".to_string())?;

        if guard.as_ref().is_none_or(|(existing, _)| *existing != fd) {
            // Verify the descriptor is open and enforce FD_CLOEXEC so children
            // spawned by wayloded/waylode-mcp can never inherit the socketpair.
            // SAFETY: `fcntl(F_GETFD)` safely probes whether `fd` is open.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 {
                return Err(format!(
                    "credential broker: inherited descriptor {fd} is not open: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if (flags & libc::FD_CLOEXEC) == 0 {
                // SAFETY: `fd` was verified open above.
                if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
                    return Err(format!(
                        "credential broker: failed to enforce FD_CLOEXEC on descriptor {fd}: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            }
            // SAFETY: caller/supervisor passed an inherited connected socketpair FD >= 3
            // verified open with FD_CLOEXEC above.
            let stream = unsafe { UnixStream::from_raw_fd(fd) };
            *guard = Some((fd, stream));
        }

        let (_, stream) = guard.as_mut().expect("populated above");
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        round_trip(stream, req)
    }

    fn round_trip(
        stream: &mut UnixStream,
        req: &BrokerRequest<'_>,
    ) -> Result<BrokerResponse, String> {
        let payload = Zeroizing::new(
            serde_json::to_vec(req).map_err(|e| format!("serialize broker request: {e}"))?,
        );
        if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
            return Err("credential broker request exceeds maximum frame size".into());
        }
        let len_be = (payload.len() as u32).to_be_bytes();
        stream
            .write_all(&len_be)
            .and_then(|()| stream.write_all(&payload))
            .and_then(|()| stream.flush())
            .map_err(|e| format!("write to credential broker failed: {e}"))?;

        let mut hdr = [0u8; 4];
        stream
            .read_exact(&mut hdr)
            .map_err(|e| format!("read from credential broker failed: {e}"))?;
        let resp_len = u32::from_be_bytes(hdr) as usize;
        if resp_len == 0 || resp_len > MAX_FRAME_BYTES {
            return Err(format!(
                "credential broker response length {resp_len} outside 1..={MAX_FRAME_BYTES}"
            ));
        }
        let mut buf = Zeroizing::new(vec![0u8; resp_len]);
        stream
            .read_exact(&mut buf)
            .map_err(|e| format!("read credential broker body failed: {e}"))?;
        serde_json::from_slice::<BrokerResponse>(&buf)
            .map_err(|_| "credential broker returned malformed JSON".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Contract test: ONLY `wayloded` and `waylode-mcp` may declare themselves
    /// headless broker readers. `waylode-hook` and `waylode-ptyd` MUST NEVER
    /// call `declare_broker_reader()`.
    #[test]
    fn only_wayloded_and_waylode_mcp_declare_broker_reader() {
        let call = ["declare_broker_", "reader("].concat();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&src, &mut files);
        let mut holders: Vec<String> = files
            .iter()
            .filter(|p| p.file_name().is_some_and(|n| n != "cred_broker.rs"))
            .filter(|p| std::fs::read_to_string(p).unwrap().contains(&call))
            .map(|p| p.strip_prefix(&src).unwrap().to_string_lossy())
            .map(|p| p.replace('\\', "/"))
            .collect();
        holders.sort();
        assert_eq!(
            holders,
            ["bin/waylode-mcp.rs", "bin/wayloded.rs"],
            "only wayloded and waylode-mcp may declare_broker_reader()"
        );
    }

    #[cfg(unix)]
    #[test]
    fn socket_security_rejects_permissive_mode_and_missing_socket() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("nope.sock");
        let client = BrokerClient::for_socket(missing, None);
        assert!(matches!(client.probe(), BrokerHealth::Unavailable(_)));

        let runtime_dir = dir.path().join("run");
        std::fs::create_dir(&runtime_dir).unwrap();
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = runtime_dir.join("broker.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        // Overly permissive 0644 socket MUST fail closed.
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o644)).unwrap();
        let client = BrokerClient::for_socket(sock, None);
        match client.probe() {
            BrokerHealth::Unavailable(reason) => {
                assert!(reason.contains("0600"), "unexpected reason: {reason}");
            }
            other => panic!("expected Unavailable for 0644 socket, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn fd_only_mode_fails_closed_without_inherited_fd_and_works_over_socketpair() {
        use std::io::{Read, Write};
        use std::os::unix::io::{AsRawFd, IntoRawFd};
        use std::os::unix::net::UnixStream;

        let _env_guard = crate::test_support::env::env_serial();

        // 1. WAYLODE_CRED_BROKER_FD_ONLY=1 with missing FD (and even with SOCKET set)
        //    must mark broker configured and fail closed without touching the socket.
        let _fd_only = crate::test_support::env::bind_env(BROKER_FD_ONLY_ENV, Some("1"));
        let _fd_unset = crate::test_support::env::bind_env(BROKER_FD_ENV, None);
        let _sock_set =
            crate::test_support::env::bind_env(BROKER_SOCKET_ENV, Some("/tmp/ignored.sock"));
        let _tok_unset = crate::test_support::env::bind_env(BROKER_TOKEN_ENV, None);
        clear_cached_env_tokens();

        assert!(is_broker_fd_only());
        assert!(is_configured());
        let client = BrokerClient::from_env();
        match client.probe() {
            BrokerHealth::Unavailable(reason) => {
                assert!(
                    reason.contains(BROKER_FD_ONLY_ENV) && reason.contains(BROKER_FD_ENV),
                    "probe Unavailable reason must mention FD_ONLY and FD env vars"
                );
            }
            _ => panic!("expected Unavailable in FD_ONLY mode without FD"),
        }
        let err = client
            .fetch_claude_key("api_key")
            .expect_err("FD_ONLY without FD must fail closed");
        assert!(
            err.contains(BROKER_FD_ONLY_ENV),
            "fetch error must mention FD_ONLY env var"
        );

        // 2. WAYLODE_CRED_BROKER_FD_ONLY=1 with a valid inherited socketpair FD
        //    and NO SOCKET / NO TOKEN succeeds and sets FD_CLOEXEC.
        let (mut server_end, client_end) = UnixStream::pair().unwrap();
        let raw_fd = client_end.into_raw_fd();
        // Clear FD_CLOEXEC to verify send_over_inherited_fd enforces it.
        unsafe {
            let flags = libc::fcntl(raw_fd, libc::F_GETFD);
            libc::fcntl(raw_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
        }

        let srv = std::thread::spawn(move || {
            let mut hdr = [0u8; 4];
            server_end.read_exact(&mut hdr).unwrap();
            let len = u32::from_be_bytes(hdr) as usize;
            let mut body = vec![0u8; len];
            server_end.read_exact(&mut body).unwrap();
            let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(req["op"], "get");
            assert_eq!(req["scope"], "claude_key");
            assert!(req.get("role_token").is_none());

            let resp = br#"{"ok":true,"value":"sk-ant-fd-only-test"}"#;
            server_end
                .write_all(&(resp.len() as u32).to_be_bytes())
                .unwrap();
            server_end.write_all(resp).unwrap();
            server_end.flush().unwrap();
        });

        drop(_sock_set);
        let _sock_unset = crate::test_support::env::bind_env(BROKER_SOCKET_ENV, None);
        let _fd_set = crate::test_support::env::bind_env(BROKER_FD_ENV, Some(&raw_fd.to_string()));

        let client = BrokerClient::from_env();
        let key = client
            .fetch_claude_key("api_key")
            .expect("FD_ONLY with valid socketpair must succeed")
            .expect("key value");
        assert_eq!(key.as_str(), "sk-ant-fd-only-test");

        let flags_after = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
        assert_ne!(
            flags_after & libc::FD_CLOEXEC,
            0,
            "inherited broker FD must have FD_CLOEXEC enforced"
        );
        let _ = server_end_wait(srv);
        // Keep AsRawFd used only if needed; avoid unused import warning.
        let _ = raw_fd.as_raw_fd();
    }

    #[cfg(unix)]
    #[test]
    fn agent_lane_env_strip_covers_every_role_token_variable() {
        for var in BROKER_TOKEN_ENV_VARS {
            assert!(
                ALL_BROKER_ENV_VARS.contains(&var),
                "{var} is scrubbed from this process but not stripped from agent-lane children"
            );
        }
    }

    #[cfg(unix)]
    fn server_end_wait(handle: std::thread::JoinHandle<()>) -> std::thread::Result<()> {
        handle.join()
    }
}
