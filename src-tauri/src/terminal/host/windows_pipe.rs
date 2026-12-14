//! Windows Named-Pipe + ConPTY transport abstraction for `waylode-ptyd`.
//!
//! Provides the cross-platform endpoint model, deterministic per-user Windows
//! Named Pipe naming (`\\.\pipe\waylode-ptyd-v<PROTOCOL>-<user-hash>`), hardened SDDL
//! user+SYSTEM-only ACL construction (`D:(A;;GA;;;OW)(A;;GA;;;SY)` with
//! mandatory integrity label), and ConPTY host parameters so `waylode-ptyd`
//! speaks the exact same framed protocol (`proto::write_frame` /
//! `proto::read_frame`) across Unix domain sockets and Windows Named Pipes.
//!
//! All SDDL, pipe-address, ConPTY configuration, and `TransportEndpoint` logic
//! compiles and is unit-tested on every OS (macOS, Linux, Windows); native
//! Win32 Named Pipe / ConPTY syscall hooks are gated behind `#[cfg(windows)]`.

use super::proto::{self, PROTOCOL};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Windows Named Pipe prefix required by Win32 `CreateNamedPipeW` / `CreateFileW`.
pub const WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\";

/// Maximum Windows Named Pipe path length (Win32 `MAX_PATH` - 4 safety margin).
pub const MAX_PIPE_NAME_CHARS: usize = 256;

/// Base DACL granting Generic All (`GA`) strictly to Owner Rights (`OW`) and
/// Local System (`SY`) — never Everyone (`WD`), Authenticated Users (`AU`), or
/// Anonymous (`AN`).
pub const OWNER_AND_SYSTEM_DACL: &str = "D:(A;;GA;;;OW)(A;;GA;;;SY)";

/// Mandatory integrity level applied to the Named Pipe SACL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MandatoryIntegrityLevel {
    /// Medium integrity (`ME`): standard desktop user processes; blocks
    /// low-integrity sandboxes (e.g. AppContainer / browser renderers) from
    /// opening the pipe (`NW` = No Write-Up).
    #[default]
    Medium,
    /// High integrity (`HI`): elevated user processes only.
    High,
}

impl MandatoryIntegrityLevel {
    /// Returns the SDDL integrity SID token (`ME` or `HI`).
    pub const fn sddl_sid(self) -> &'static str {
        match self {
            Self::Medium => "ME",
            Self::High => "HI",
        }
    }

    /// Returns the SDDL mandatory label SACL clause (`S:(ML;;NW;;;ME)` / `S:(ML;;NW;;;HI)`).
    pub const fn sddl_sacl(self) -> &'static str {
        match self {
            Self::Medium => "S:(ML;;NW;;;ME)",
            Self::High => "S:(ML;;NW;;;HI)",
        }
    }
}

/// Computes a deterministic 16-hex-char lowercase SHA-256 hash of a normalized
/// user identity (Windows SID such as `S-1-5-21-...`, `DOMAIN\user`, or POSIX
/// uid/username) for per-user Named Pipe isolation.
pub fn user_identity_hash(user_identity: &str) -> Result<String, String> {
    let trimmed = user_identity.trim();
    if trimmed.is_empty() {
        return Err("user identity must not be empty".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("user identity contains forbidden control characters".into());
    }
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-ptyd-pipe-user/v1\0");
    hasher.update(trimmed.to_ascii_lowercase().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Generates the versioned per-user Windows Named Pipe address:
/// `\\.\pipe\waylode-ptyd-v{protocol}-<user-hash>`.
pub fn pipe_name_for_user(protocol: u32, user_identity: &str) -> Result<String, String> {
    let hash = user_identity_hash(user_identity)?;
    let name = format!("{WINDOWS_PIPE_PREFIX}waylode-ptyd-v{protocol}-{hash}");
    validate_pipe_name(&name)?;
    Ok(name)
}

/// Generates the versioned Windows Named Pipe address for a given host
/// directory `dir`.
///
/// When `dir` matches [`super::default_dir()`], returns the canonical per-user
/// pipe name `\\.\pipe\waylode-ptyd-v{protocol}-<user-hash>`. When `dir` is a
/// custom directory (such as `--dir <tempdir>` in tests or isolated hosts),
/// mixes the normalized directory path into the hash so distinct `--dir`
/// instances never collide on the same pipe name while preserving the exact
/// `\\.\pipe\waylode-ptyd-v{protocol}-<16-hex>` format.
pub fn pipe_name_for_dir(dir: &Path, protocol: u32, user_identity: &str) -> Result<String, String> {
    if is_default_host_dir(dir) {
        return pipe_name_for_user(protocol, user_identity);
    }
    let user_hash = user_identity_hash(user_identity)?;
    let norm_dir = normalize_dir_key(dir);
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-ptyd-pipe-dir/v1\0");
    hasher.update(user_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(norm_dir.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let name = format!("{WINDOWS_PIPE_PREFIX}waylode-ptyd-v{protocol}-{hex}");
    validate_pipe_name(&name)?;
    Ok(name)
}

fn is_default_host_dir(dir: &Path) -> bool {
    let Some(default) = super::default_dir() else {
        return false;
    };
    normalize_dir_key(dir) == normalize_dir_key(&default)
}

fn normalize_dir_key(dir: &Path) -> String {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let text = resolved.to_string_lossy();
    let trimmed = text.strip_prefix(r"\\?\").unwrap_or(&text);
    trimmed.trim_end_matches(['\\', '/']).to_ascii_lowercase()
}

/// Generates the per-user Windows Named Pipe address for the current [`PROTOCOL`].
pub fn current_protocol_pipe_name(user_identity: &str) -> Result<String, String> {
    pipe_name_for_user(PROTOCOL, user_identity)
}

/// Validates a Windows Named Pipe path for `waylode-ptyd`.
pub fn validate_pipe_name(pipe_name: &str) -> Result<(), String> {
    if pipe_name.len() > MAX_PIPE_NAME_CHARS {
        return Err(format!(
            "named pipe path length {} exceeds {MAX_PIPE_NAME_CHARS}",
            pipe_name.len()
        ));
    }
    let Some(leaf) = pipe_name.strip_prefix(WINDOWS_PIPE_PREFIX) else {
        return Err(format!(
            "named pipe path must start with {WINDOWS_PIPE_PREFIX:?}"
        ));
    };
    if leaf.is_empty()
        || leaf.contains('\\')
        || leaf.contains('/')
        || leaf.contains("..")
        || leaf.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err("named pipe leaf contains invalid path or control characters".into());
    }
    if !leaf.starts_with("waylode-ptyd-v") {
        return Err("named pipe leaf must use versioned waylode-ptyd-v<N>-<hash> naming".into());
    }
    Ok(())
}

/// Parses the protocol version from a `\\.\pipe\waylode-ptyd-v<N>-<hash>` address.
pub fn pipe_protocol(pipe_name: &str) -> Option<u32> {
    let leaf = pipe_name.strip_prefix(WINDOWS_PIPE_PREFIX)?;
    let rest = leaf.strip_prefix("waylode-ptyd-v")?;
    let (proto_str, hash) = rest.split_once('-')?;
    if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    proto_str.parse().ok()
}

/// Builds the hardened SDDL security descriptor string granting full access
/// (`GA`) strictly to the pipe owner (`OW`) and `SYSTEM` (`SY`), with a
/// mandatory integrity label (`S:(ML;;NW;;;ME)` or `HI`).
pub fn build_owner_system_sddl(integrity: MandatoryIntegrityLevel) -> String {
    format!("{OWNER_AND_SYSTEM_DACL}{}", integrity.sddl_sacl())
}

/// Builds a hardened SDDL security descriptor pinned to a specific validated
/// Windows user SID (e.g. `S-1-5-21-...`) plus `SYSTEM` (`SY`) and a mandatory
/// integrity label.
pub fn build_sid_system_sddl(
    user_sid: &str,
    integrity: MandatoryIntegrityLevel,
) -> Result<String, String> {
    validate_windows_user_sid(user_sid)?;
    Ok(format!(
        "D:(A;;GA;;;{user_sid})(A;;GA;;;SY){}",
        integrity.sddl_sacl()
    ))
}

/// Validates a Windows user SID (`S-1-5-21-...` or `OW`). Refuses well-known
/// broad principals (`WD` Everyone, `AU` Authenticated Users, `AN` Anonymous,
/// `BG`/`BU` Builtin Guests/Users).
pub fn validate_windows_user_sid(sid: &str) -> Result<(), String> {
    let trimmed = sid.trim();
    if trimmed == "OW" {
        return Ok(());
    }
    let Some(rest) = trimmed.strip_prefix("S-1-5-21-") else {
        return Err(format!(
            "user SID must be a domain/local user SID (S-1-5-21-...), got {trimmed:?}"
        ));
    };
    let parts: Vec<&str> = rest.split('-').collect();
    if parts.len() < 4 || parts.len() > 8 {
        return Err(format!("malformed Windows user SID {trimmed:?}"));
    }
    if parts.iter().any(|p| {
        p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u32>().is_err()
    }) {
        return Err(format!("invalid numeric sub-authority in SID {trimmed:?}"));
    }
    Ok(())
}

/// Audits an SDDL string to guarantee it restricts access to owner/user +
/// `SYSTEM` only, includes a mandatory integrity label, and grants zero access
/// to broad principals (`WD`, `AU`, `AN`, `NU`, `BU`, `BG`).
pub fn verify_sddl_is_user_system_only(sddl: &str) -> Result<(), String> {
    if !sddl.starts_with("D:") {
        return Err("SDDL must start with a DACL (D:)".into());
    }
    if !sddl.contains("(A;;GA;;;SY)") {
        return Err("SDDL must grant SYSTEM (SY) access".into());
    }
    let has_owner_or_sid = sddl.contains("(A;;GA;;;OW)") || sddl.contains("(A;;GA;;;S-1-5-21-");
    if !has_owner_or_sid {
        return Err("SDDL must grant Owner (OW) or explicit user SID access".into());
    }
    if !sddl.contains("S:(ML;;NW;;;ME)") && !sddl.contains("S:(ML;;NW;;;HI)") {
        return Err("SDDL must carry a mandatory integrity label (ME or HI)".into());
    }
    for forbidden in [
        ";WD)", ";AU)", ";AN)", ";NU)", ";BU)", ";BG)", ";IU)", ";DU)",
    ] {
        if sddl.contains(forbidden) {
            return Err(format!("SDDL grants forbidden broad principal {forbidden}"));
        }
    }
    Ok(())
}

/// ConPTY pseudo-console configuration for Windows `waylode-ptyd` sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConPtyHostConfig {
    pub cols: u16,
    pub rows: u16,
    /// Enables VT100/ANSI escape processing (`ENABLE_VIRTUAL_TERMINAL_PROCESSING`).
    pub enable_vt_sequences: bool,
    /// Preserves cursor position on initial ConPTY attach (`PSEUDOCONSOLE_INHERIT_CURSOR`).
    pub inherit_cursor: bool,
    /// Allocates a dedicated console process group (`CREATE_NEW_PROCESS_GROUP`)
    /// so Ctrl-C signals target only the hosted child, never `waylode-ptyd`.
    pub isolate_ctrl_c: bool,
    /// Suppresses console window flashes (`CREATE_NO_WINDOW`).
    pub no_window: bool,
}

impl Default for ConPtyHostConfig {
    fn default() -> Self {
        Self {
            cols: 120,
            rows: 36,
            enable_vt_sequences: true,
            inherit_cursor: false,
            isolate_ctrl_c: true,
            no_window: true,
        }
    }
}

impl ConPtyHostConfig {
    /// Validates ConPTY dimensions and security flags before spawning.
    pub fn validate(&self) -> Result<(), String> {
        if self.cols == 0 || self.rows == 0 {
            return Err("ConPTY dimensions must be non-zero".into());
        }
        if self.cols > 1000 || self.rows > 500 {
            return Err(format!(
                "ConPTY dimensions {}x{} exceed sane bounds",
                self.cols, self.rows
            ));
        }
        if !self.isolate_ctrl_c {
            return Err(
                "ConPTY host must enable isolate_ctrl_c to protect daemon lifecycle".into(),
            );
        }
        Ok(())
    }
}

/// Cross-platform `waylode-ptyd` transport endpoint abstraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportEndpoint {
    /// Private `0600` Unix domain socket inside a `0700` directory with
    /// `getpeereid` / `SO_PEERCRED` same-UID verification.
    UnixSocket { path: PathBuf, protocol: u32 },
    /// Per-user Windows Named Pipe with owner+SYSTEM SDDL + mandatory integrity
    /// label and ConPTY backend configuration.
    WindowsNamedPipe {
        pipe_name: String,
        protocol: u32,
        sddl: String,
        conpty: ConPtyHostConfig,
    },
}

impl TransportEndpoint {
    /// Constructs a Unix domain socket endpoint inside `host_dir`.
    pub fn unix_socket(host_dir: &Path, protocol: u32) -> Self {
        Self::UnixSocket {
            path: host_dir.join(super::socket_name(protocol)),
            protocol,
        }
    }

    /// Constructs a hardened Windows Named Pipe endpoint for `user_identity`.
    pub fn windows_named_pipe(
        protocol: u32,
        user_identity: &str,
        integrity: MandatoryIntegrityLevel,
    ) -> Result<Self, String> {
        let pipe_name = pipe_name_for_user(protocol, user_identity)?;
        let sddl = build_owner_system_sddl(integrity);
        let endpoint = Self::WindowsNamedPipe {
            pipe_name,
            protocol,
            sddl,
            conpty: ConPtyHostConfig::default(),
        };
        endpoint.validate()?;
        Ok(endpoint)
    }

    /// Constructs a hardened Windows Named Pipe endpoint scoped to `host_dir`.
    pub fn windows_named_pipe_for_dir(
        host_dir: &Path,
        protocol: u32,
        user_identity: &str,
        sddl: String,
    ) -> Result<Self, String> {
        let pipe_name = pipe_name_for_dir(host_dir, protocol, user_identity)?;
        let endpoint = Self::WindowsNamedPipe {
            pipe_name,
            protocol,
            sddl,
            conpty: ConPtyHostConfig::default(),
        };
        endpoint.validate()?;
        Ok(endpoint)
    }

    /// Resolves the canonical endpoint for the current OS platform.
    pub fn for_current_platform(
        host_dir: &Path,
        user_identity: &str,
        protocol: u32,
    ) -> Result<Self, String> {
        if cfg!(windows) {
            Self::windows_named_pipe(protocol, user_identity, MandatoryIntegrityLevel::Medium)
        } else {
            Ok(Self::unix_socket(host_dir, protocol))
        }
    }

    pub fn protocol(&self) -> u32 {
        match self {
            Self::UnixSocket { protocol, .. } | Self::WindowsNamedPipe { protocol, .. } => {
                *protocol
            }
        }
    }

    pub fn is_windows_pipe(&self) -> bool {
        matches!(self, Self::WindowsNamedPipe { .. })
    }

    pub fn is_unix_socket(&self) -> bool {
        matches!(self, Self::UnixSocket { .. })
    }

    pub fn address_display(&self) -> String {
        match self {
            Self::UnixSocket { path, .. } => path.display().to_string(),
            Self::WindowsNamedPipe { pipe_name, .. } => pipe_name.clone(),
        }
    }

    /// Validates endpoint invariants (pipe naming, SDDL hardening, ConPTY config).
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::UnixSocket { path, protocol } => {
                let expected = super::socket_name(*protocol);
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| "unix socket path missing filename".to_string())?;
                if name != expected {
                    return Err(format!(
                        "unix socket filename {name:?} does not match protocol {protocol} ({expected:?})"
                    ));
                }
                Ok(())
            }
            Self::WindowsNamedPipe {
                pipe_name,
                protocol,
                sddl,
                conpty,
            } => {
                validate_pipe_name(pipe_name)?;
                if pipe_protocol(pipe_name) != Some(*protocol) {
                    return Err(format!(
                        "pipe name {pipe_name:?} does not encode protocol {protocol}"
                    ));
                }
                verify_sddl_is_user_system_only(sddl)?;
                conpty.validate()?;
                Ok(())
            }
        }
    }
}

/// Framed byte-stream adapter over any bidirectional pipe/socket stream,
/// ensuring Windows Named Pipes and Unix domain sockets share identical
/// `proto::write_frame` / `proto::read_frame` wire semantics.
pub struct FramedPipeStream<S> {
    inner: S,
}

impl<S> FramedPipeStream<S> {
    pub fn new(inner: S) -> Self {
        Self { inner }
    }

    pub fn into_inner(self) -> S {
        self.inner
    }
}

impl<S: Write> FramedPipeStream<S> {
    pub fn write_envelope(&mut self, envelope: &proto::Envelope, payload: &[u8]) -> io::Result<()> {
        proto::write_frame(&mut self.inner, envelope, payload)
    }

    pub fn write_host_frame(&mut self, frame: &proto::HostFrame, payload: &[u8]) -> io::Result<()> {
        proto::write_frame(&mut self.inner, frame, payload)
    }
}

impl<S: Read> FramedPipeStream<S> {
    pub fn read_envelope(&mut self) -> io::Result<Option<(proto::Envelope, Vec<u8>)>> {
        let Some((header, payload)) = proto::read_frame(&mut self.inner)? else {
            return Ok(None);
        };
        Ok(Some((proto::decode::<proto::Envelope>(&header)?, payload)))
    }

    pub fn read_host_frame(&mut self) -> io::Result<Option<(proto::HostFrame, Vec<u8>)>> {
        let Some((header, payload)) = proto::read_frame(&mut self.inner)? else {
            return Ok(None);
        };
        Ok(Some((proto::decode::<proto::HostFrame>(&header)?, payload)))
    }
}

/// Windows native Named Pipe listener & client hooks (active on Windows targets).
#[cfg(windows)]
pub mod native {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;
    #[cfg(test)]
    use windows_sys::Win32::Foundation::ERROR_SEM_TIMEOUT;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
        FALSE, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, TRUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// Pipe I/O buffer size (256 KiB) to absorb terminal bursts cleanly.
    const PIPE_BUFFER_BYTES: u32 = 256 * 1024;
    /// Default client wait timeout passed to `CreateNamedPipeW`.
    const DEFAULT_PIPE_TIMEOUT_MS: u32 = 5_000;
    /// Number of `ERROR_PIPE_BUSY` retries on client connect.
    const CONNECT_BUSY_RETRIES: usize = 8;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Queries the current process token's Windows user SID (`S-1-5-21-...`).
    pub fn current_windows_user_sid() -> Option<String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `token` is an
        // out-pointer to a local HANDLE.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                    // SAFETY: `self.0` is an owned token handle from `OpenProcessToken`.
                    unsafe { CloseHandle(self.0) };
                }
            }
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        // SAFETY: probing required buffer size with null buffer.
        unsafe {
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: `buf` is at least `needed` bytes and writable.
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return None;
        }
        // SAFETY: `GetTokenInformation(TokenUser)` initializes a `TOKEN_USER`
        // at the start of `buf`.
        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        let mut wide_sid: *mut u16 = null_mut();
        // SAFETY: `user.User.Sid` is valid for the lifetime of `buf`;
        // `ConvertSidToStringSidW` allocates `wide_sid` with LocalAlloc.
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut wide_sid) } == 0
            || wide_sid.is_null()
        {
            return None;
        }
        // SAFETY: `wide_sid` is a null-terminated UTF-16 string allocated by Win32.
        let sid_string = unsafe {
            let mut len = 0usize;
            while *wide_sid.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(wide_sid, len);
            let s = String::from_utf16_lossy(slice);
            LocalFree(wide_sid as HLOCAL);
            s
        };
        Some(sid_string)
    }

    /// Resolves the current Windows user identity token (prefers the process
    /// token SID, falling back to `USERDOMAIN\USERNAME` or `USERNAME`).
    pub fn current_windows_user_identity() -> Result<String, String> {
        if let Some(sid) = current_windows_user_sid() {
            if !sid.trim().is_empty() {
                return Ok(sid);
            }
        }
        let user = std::env::var("USERNAME")
            .map_err(|_| "USERNAME environment variable unavailable on Windows".to_string())?;
        let domain = std::env::var("USERDOMAIN").unwrap_or_default();
        if domain.trim().is_empty() {
            Ok(user)
        } else {
            Ok(format!("{domain}\\{user}"))
        }
    }

    /// Builds and audits the hardened SDDL for the current Windows user +
    /// `SYSTEM` + mandatory integrity label. Never falls back to a broad ACL.
    pub fn build_current_user_sddl(integrity: MandatoryIntegrityLevel) -> Result<String, String> {
        let sddl = match current_windows_user_sid() {
            Some(sid) if validate_windows_user_sid(&sid).is_ok() => {
                build_sid_system_sddl(&sid, integrity)?
            }
            _ => build_owner_system_sddl(integrity),
        };
        verify_sddl_is_user_system_only(&sddl)?;
        Ok(sddl)
    }

    /// Resolves the validated Named Pipe endpoint for `host_dir` and `protocol`.
    pub fn endpoint_for_dir(host_dir: &Path, protocol: u32) -> Result<TransportEndpoint, String> {
        let identity = current_windows_user_identity()?;
        let sddl = build_current_user_sddl(MandatoryIntegrityLevel::Medium)?;
        TransportEndpoint::windows_named_pipe_for_dir(host_dir, protocol, &identity, sddl)
    }

    /// RAII wrapper for a Win32 `PSECURITY_DESCRIPTOR` allocated by
    /// `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
    struct SecurityDescriptorGuard {
        ptr: PSECURITY_DESCRIPTOR,
    }

    impl SecurityDescriptorGuard {
        fn from_sddl(sddl: &str) -> Result<Self, String> {
            verify_sddl_is_user_system_only(sddl)?;
            let wide = to_wide_null(sddl);
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            // SAFETY: `wide` is null-terminated UTF-16; `sd` is an out-pointer.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    null_mut(),
                )
            };
            if ok == 0 || sd.is_null() {
                return Err(format!(
                    "ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {}",
                    io::Error::last_os_error()
                ));
            }
            Ok(Self { ptr: sd })
        }

        fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.ptr,
                bInheritHandle: FALSE,
            }
        }
    }

    impl Drop for SecurityDescriptorGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was allocated by
                // `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe { LocalFree(self.ptr as HLOCAL) };
            }
        }
    }

    struct EventGuard(HANDLE);

    impl EventGuard {
        fn new_manual_reset() -> io::Result<Self> {
            // SAFETY: creates an unnamed manual-reset unsignaled event.
            let handle = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for EventGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an owned event handle.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Manual-reset Win32 Event used to wake the accept loop on retire or
    /// connection departure.
    pub struct WinWake {
        event: HANDLE,
    }

    // SAFETY: Win32 event handles can be signaled/waited from any thread.
    unsafe impl Send for WinWake {}
    unsafe impl Sync for WinWake {}

    impl WinWake {
        pub fn new() -> Result<Self, String> {
            // SAFETY: creates an unnamed manual-reset unsignaled event.
            let event = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
            if event.is_null() {
                return Err(format!(
                    "CreateEventW failed: {}",
                    io::Error::last_os_error()
                ));
            }
            Ok(Self { event })
        }

        pub fn notify(&self) {
            // SAFETY: `self.event` is a valid event handle for the lifetime of `self`.
            unsafe {
                let _ = SetEvent(self.event);
            }
        }

        pub fn drain(&self) {
            // SAFETY: `self.event` is a valid event handle for the lifetime of `self`.
            unsafe {
                let _ = ResetEvent(self.event);
            }
        }

        pub(crate) fn raw_handle(&self) -> HANDLE {
            self.event
        }
    }

    impl Drop for WinWake {
        fn drop(&mut self) {
            if !self.event.is_null() && self.event != INVALID_HANDLE_VALUE {
                // SAFETY: `self.event` is owned exclusively by `self`.
                unsafe { CloseHandle(self.event) };
            }
        }
    }

    struct WinPipeInner {
        handle: HANDLE,
        is_server: bool,
        closed: AtomicBool,
        read_timeout: Mutex<Option<Duration>>,
        write_timeout: Mutex<Option<Duration>>,
    }

    // SAFETY: Overlapped Win32 pipe handles support concurrent `ReadFile`,
    // `WriteFile`, and `CancelIoEx` across threads.
    unsafe impl Send for WinPipeInner {}
    unsafe impl Sync for WinPipeInner {}

    impl Drop for WinPipeInner {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                // SAFETY: `self.handle` is owned by this `Arc` and no other
                // references remain when `Drop` runs.
                unsafe {
                    let _ = CancelIoEx(self.handle, null());
                    if self.is_server {
                        let _ = DisconnectNamedPipe(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// Overlapped Windows Named Pipe stream supporting concurrent reads and
    /// writes, per-operation timeouts, and cross-thread shutdown.
    #[derive(Clone)]
    pub struct WinPipeStream {
        inner: Arc<WinPipeInner>,
    }

    impl WinPipeStream {
        fn from_handle(handle: HANDLE, is_server: bool) -> Self {
            Self {
                inner: Arc::new(WinPipeInner {
                    handle,
                    is_server,
                    closed: AtomicBool::new(false),
                    read_timeout: Mutex::new(None),
                    write_timeout: Mutex::new(None),
                }),
            }
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(self.clone())
        }

        pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            *self
                .inner
                .read_timeout
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = dur;
            Ok(())
        }

        pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            *self
                .inner
                .write_timeout
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = dur;
            Ok(())
        }

        pub fn shutdown(&self) {
            if !self.inner.closed.swap(true, Ordering::AcqRel) {
                // SAFETY: `CancelIoEx` with a null OVERLAPPED pointer cancels
                // all pending overlapped I/O on this handle across all threads.
                unsafe {
                    let _ = CancelIoEx(self.inner.handle, null());
                    if self.inner.is_server {
                        let _ = DisconnectNamedPipe(self.inner.handle);
                    }
                }
            }
        }

        pub fn peer_hung_up_silently(&self) -> bool {
            if self.inner.closed.load(Ordering::Acquire) {
                return true;
            }
            let mut avail: u32 = 0;
            // SAFETY: `self.inner.handle` is a valid pipe handle.
            let ok = unsafe {
                PeekNamedPipe(
                    self.inner.handle,
                    null_mut(),
                    0,
                    null_mut(),
                    &mut avail,
                    null_mut(),
                )
            };
            if ok != 0 {
                return false;
            }
            matches!(
                io::Error::last_os_error().raw_os_error().map(|c| c as u32),
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
            )
        }

        fn timeout_ms(dur: Option<Duration>) -> u32 {
            match dur {
                None => INFINITE,
                Some(d) => u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1).max(1),
            }
        }

        fn read_impl(&self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            let event = EventGuard::new_manual_reset()?;
            // SAFETY: `OVERLAPPED` is a plain C struct; zero-initialization is valid.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.raw();
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read: u32 = 0;
            // SAFETY: `buf` and `overlapped` remain alive until the overlapped
            // operation completes or is cancelled and reaped via `GetOverlappedResult`.
            let ok = unsafe {
                ReadFile(
                    self.inner.handle,
                    buf.as_mut_ptr(),
                    to_read,
                    &mut read,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(read as usize);
            }
            let err = io::Error::last_os_error();
            let raw = err.raw_os_error().map(|c| c as u32);
            if matches!(
                raw,
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
            ) {
                return Ok(0);
            }
            if raw != Some(ERROR_IO_PENDING) {
                return Err(err);
            }
            let timeout = *self
                .inner
                .read_timeout
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // SAFETY: `event.raw()` is a valid event handle.
            let wait = unsafe { WaitForSingleObject(event.raw(), Self::timeout_ms(timeout)) };
            if wait == WAIT_TIMEOUT {
                // SAFETY: cancel this specific overlapped op and wait for the
                // kernel to finish touching `overlapped` and `buf`.
                unsafe {
                    let _ = CancelIoEx(self.inner.handle, &overlapped);
                    let mut transferred: u32 = 0;
                    if GetOverlappedResult(self.inner.handle, &overlapped, &mut transferred, TRUE)
                        != 0
                        && transferred > 0
                    {
                        return Ok(transferred as usize);
                    }
                }
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    let _ = CancelIoEx(self.inner.handle, &overlapped);
                    let mut ignored: u32 = 0;
                    let _ = GetOverlappedResult(self.inner.handle, &overlapped, &mut ignored, TRUE);
                }
                return Err(io::Error::last_os_error());
            }
            let mut transferred: u32 = 0;
            // SAFETY: `event` is signaled, so `GetOverlappedResult` retrieves the final status.
            if unsafe {
                GetOverlappedResult(self.inner.handle, &overlapped, &mut transferred, FALSE)
            } != 0
            {
                return Ok(transferred as usize);
            }
            let final_err = io::Error::last_os_error();
            let final_raw = final_err.raw_os_error().map(|c| c as u32);
            if matches!(
                final_raw,
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
            ) {
                return Ok(0);
            }
            if final_raw == Some(ERROR_OPERATION_ABORTED)
                && self.inner.closed.load(Ordering::Acquire)
            {
                return Ok(0);
            }
            Err(final_err)
        }

        fn write_impl(&self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            let event = EventGuard::new_manual_reset()?;
            // SAFETY: `OVERLAPPED` is a plain C struct; zero-initialization is valid.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.raw();
            let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written: u32 = 0;
            // SAFETY: `buf` and `overlapped` remain alive until the overlapped
            // operation completes or is cancelled and reaped via `GetOverlappedResult`.
            let ok = unsafe {
                WriteFile(
                    self.inner.handle,
                    buf.as_ptr(),
                    to_write,
                    &mut written,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(written as usize);
            }
            let err = io::Error::last_os_error();
            let raw = err.raw_os_error().map(|c| c as u32);
            if raw != Some(ERROR_IO_PENDING) {
                return Err(err);
            }
            let timeout = *self
                .inner
                .write_timeout
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // SAFETY: `event.raw()` is a valid event handle.
            let wait = unsafe { WaitForSingleObject(event.raw(), Self::timeout_ms(timeout)) };
            if wait == WAIT_TIMEOUT {
                // SAFETY: cancel this specific overlapped op and wait for completion
                // before `overlapped` and `buf` leave scope.
                unsafe {
                    let _ = CancelIoEx(self.inner.handle, &overlapped);
                    let mut transferred: u32 = 0;
                    if GetOverlappedResult(self.inner.handle, &overlapped, &mut transferred, TRUE)
                        != 0
                        && transferred > 0
                    {
                        return Ok(transferred as usize);
                    }
                }
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    let _ = CancelIoEx(self.inner.handle, &overlapped);
                    let mut ignored: u32 = 0;
                    let _ = GetOverlappedResult(self.inner.handle, &overlapped, &mut ignored, TRUE);
                }
                return Err(io::Error::last_os_error());
            }
            let mut transferred: u32 = 0;
            // SAFETY: `event` is signaled, so `GetOverlappedResult` retrieves the final status.
            if unsafe {
                GetOverlappedResult(self.inner.handle, &overlapped, &mut transferred, FALSE)
            } != 0
            {
                return Ok(transferred as usize);
            }
            Err(io::Error::last_os_error())
        }
    }

    impl Read for WinPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_impl(buf)
        }
    }

    impl Read for &WinPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_impl(buf)
        }
    }

    impl Write for WinPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_impl(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.inner.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            // SAFETY: `self.inner.handle` is a valid pipe handle.
            let _ = unsafe { FlushFileBuffers(self.inner.handle) };
            Ok(())
        }
    }

    impl Write for &WinPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_impl(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.inner.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            // SAFETY: `self.inner.handle` is a valid pipe handle.
            let _ = unsafe { FlushFileBuffers(self.inner.handle) };
            Ok(())
        }
    }

    /// Hardened Windows Named Pipe listener enforcing `FILE_FLAG_FIRST_PIPE_INSTANCE`
    /// on initial bind, owner+SYSTEM DACL + Medium integrity SACL, and
    /// `PIPE_REJECT_REMOTE_CLIENTS`.
    pub struct WinPipeListener {
        pipe_name_wide: Vec<u16>,
        sddl: String,
        pending_handle: HANDLE,
        connect_event: EventGuard,
        /// Heap-pinned OVERLAPPED so moving `WinPipeListener` never invalidates
        /// the pointer handed to `ConnectNamedPipe`.
        overlapped: Box<OVERLAPPED>,
        connect_pending: bool,
        already_connected: bool,
    }

    // SAFETY: `WinPipeListener` owns its Win32 handles exclusively and is only
    // driven from the accept loop thread.
    unsafe impl Send for WinPipeListener {}

    impl WinPipeListener {
        pub fn bind(endpoint: &TransportEndpoint) -> Result<Self, String> {
            endpoint.validate()?;
            let TransportEndpoint::WindowsNamedPipe {
                pipe_name, sddl, ..
            } = endpoint
            else {
                return Err("WinPipeListener requires a WindowsNamedPipe endpoint".into());
            };
            let pipe_name_wide = to_wide_null(pipe_name);
            let connect_event =
                EventGuard::new_manual_reset().map_err(|e| format!("CreateEventW: {e}"))?;
            let first_handle = Self::create_instance(&pipe_name_wide, sddl, true)?;
            // SAFETY: zero-initialized `OVERLAPPED` boxed so its address is stable.
            let overlapped = Box::new(unsafe { std::mem::zeroed::<OVERLAPPED>() });
            let mut listener = Self {
                pipe_name_wide,
                sddl: sddl.clone(),
                pending_handle: first_handle,
                connect_event,
                overlapped,
                connect_pending: false,
                already_connected: false,
            };
            listener.arm_connect()?;
            Ok(listener)
        }

        fn create_instance(
            pipe_name_wide: &[u16],
            sddl: &str,
            first_instance: bool,
        ) -> Result<HANDLE, String> {
            let sd = SecurityDescriptorGuard::from_sddl(sddl)?;
            let mut sa = sd.attributes();
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let pipe_mode =
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
            // SAFETY: `pipe_name_wide` is null-terminated UTF-16; `sa` points
            // to a valid `SECURITY_DESCRIPTOR` for the duration of the call.
            let handle = unsafe {
                CreateNamedPipeW(
                    pipe_name_wide.as_ptr(),
                    open_mode,
                    pipe_mode,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_BYTES,
                    PIPE_BUFFER_BYTES,
                    DEFAULT_PIPE_TIMEOUT_MS,
                    &mut sa,
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(format!(
                    "CreateNamedPipeW failed: {}",
                    io::Error::last_os_error()
                ));
            }
            Ok(handle)
        }

        fn arm_connect(&mut self) -> Result<(), String> {
            // SAFETY: reset the manual-reset connect event before arming.
            unsafe {
                let _ = ResetEvent(self.connect_event.raw());
                *self.overlapped = std::mem::zeroed();
            }
            self.overlapped.hEvent = self.connect_event.raw();
            self.connect_pending = false;
            self.already_connected = false;
            // SAFETY: `self.pending_handle` is a valid pipe instance and
            // `self.overlapped` is heap-pinned.
            let ok = unsafe { ConnectNamedPipe(self.pending_handle, &mut *self.overlapped) };
            if ok != 0 {
                self.already_connected = true;
                return Ok(());
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error().map(|c| c as u32) {
                Some(ERROR_IO_PENDING) => {
                    self.connect_pending = true;
                    Ok(())
                }
                Some(ERROR_PIPE_CONNECTED) => {
                    self.already_connected = true;
                    // Signal the event so `wait_or_woken` returns immediately.
                    unsafe {
                        let _ = SetEvent(self.connect_event.raw());
                    }
                    Ok(())
                }
                _ => Err(format!("ConnectNamedPipe failed: {err}")),
            }
        }

        /// Waits until a client connects, `wake` is signaled, or `timeout` elapses.
        pub fn wait_or_woken(&self, wake: &WinWake, timeout: Option<Duration>) -> (bool, bool) {
            if self.already_connected {
                return (true, false);
            }
            let handles = [self.connect_event.raw(), wake.raw_handle()];
            let millis = match timeout {
                None => INFINITE,
                Some(d) => u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1),
            };
            // SAFETY: `handles` contains two valid waitable event handles.
            let rc = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, millis) };
            if rc == WAIT_OBJECT_0 {
                (true, false)
            } else if rc == WAIT_OBJECT_0 + 1 {
                (false, true)
            } else {
                (false, false)
            }
        }

        /// Accepts the ready client connection and immediately arms the next
        /// server pipe instance.
        pub fn accept(&mut self) -> io::Result<WinPipeStream> {
            if !self.already_connected {
                if !self.connect_pending {
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                let mut ignored: u32 = 0;
                // SAFETY: `self.pending_handle` has a pending overlapped connect.
                let ok = unsafe {
                    GetOverlappedResult(self.pending_handle, &*self.overlapped, &mut ignored, FALSE)
                };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error().map(|c| c as u32) == Some(ERROR_IO_PENDING) {
                        return Err(io::Error::from(io::ErrorKind::WouldBlock));
                    }
                    return Err(err);
                }
            }
            let connected = self.pending_handle;
            self.connect_pending = false;
            self.already_connected = false;
            // Immediately create the next server instance so concurrent clients
            // never hit ERROR_FILE_NOT_FOUND.
            match Self::create_instance(&self.pipe_name_wide, &self.sddl, false) {
                Ok(next) => {
                    self.pending_handle = next;
                    if let Err(err) = self.arm_connect() {
                        log::warn!(target: "terminal_host", "failed to arm next named pipe instance: {err}");
                    }
                }
                Err(err) => {
                    self.pending_handle = INVALID_HANDLE_VALUE;
                    log::error!(target: "terminal_host", "failed to create next named pipe instance: {err}");
                }
            }
            Ok(WinPipeStream::from_handle(connected, true))
        }
    }

    impl Drop for WinPipeListener {
        fn drop(&mut self) {
            if !self.pending_handle.is_null() && self.pending_handle != INVALID_HANDLE_VALUE {
                // SAFETY: cancel any pending overlapped ConnectNamedPipe and wait
                // for kernel completion before dropping `self.overlapped` and closing handles.
                unsafe {
                    if self.connect_pending {
                        let _ = CancelIoEx(self.pending_handle, &*self.overlapped);
                        let mut ignored: u32 = 0;
                        let _ = GetOverlappedResult(
                            self.pending_handle,
                            &*self.overlapped,
                            &mut ignored,
                            TRUE,
                        );
                    }
                    CloseHandle(self.pending_handle);
                }
            }
        }
    }

    /// Opens an overlapped client connection to an existing per-user
    /// `waylode-ptyd` Named Pipe after validating the endpoint address and SDDL policy.
    pub fn connect_named_pipe_overlapped(
        endpoint: &TransportEndpoint,
    ) -> io::Result<WinPipeStream> {
        endpoint
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let TransportEndpoint::WindowsNamedPipe { pipe_name, .. } = endpoint else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "connect_named_pipe_overlapped requires a WindowsNamedPipe endpoint",
            ));
        };
        let wide = to_wide_null(pipe_name);
        for attempt in 0..CONNECT_BUSY_RETRIES {
            // SAFETY: `wide` is null-terminated UTF-16; `SECURITY_SQOS_PRESENT |
            // SECURITY_IDENTIFICATION` restricts impersonation to identification only.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                return Ok(WinPipeStream::from_handle(handle, false));
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error().map(|c| c as u32) == Some(ERROR_PIPE_BUSY)
                && attempt + 1 < CONNECT_BUSY_RETRIES
            {
                // SAFETY: wait briefly for a server pipe instance to become available.
                unsafe {
                    let _ = WaitNamedPipeW(wide.as_ptr(), 250);
                }
                continue;
            }
            return Err(err);
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "named pipe remained busy",
        ))
    }

    /// Opens a framed client connection to an existing per-user `waylode-ptyd`
    /// Named Pipe after validating the endpoint address and SDDL policy.
    pub fn connect_named_pipe(
        endpoint: &TransportEndpoint,
    ) -> io::Result<FramedPipeStream<WinPipeStream>> {
        let stream = connect_named_pipe_overlapped(endpoint)?;
        Ok(FramedPipeStream::new(stream))
    }

    /// Returns `true` if a Named Pipe instance currently exists for `endpoint`
    /// without consuming a client connection.
    #[cfg(test)]
    pub fn pipe_exists(endpoint: &TransportEndpoint) -> bool {
        let TransportEndpoint::WindowsNamedPipe { pipe_name, .. } = endpoint else {
            return false;
        };
        let wide = to_wide_null(pipe_name);
        // SAFETY: `wide` is a NUL-terminated UTF-16 pipe name. Passing 0
        // performs a non-blocking availability probe.
        let ok = unsafe { WaitNamedPipeW(wide.as_ptr(), 0) };
        if ok != 0 {
            return true;
        }
        matches!(
            io::Error::last_os_error().raw_os_error().map(|c| c as u32),
            Some(ERROR_SEM_TIMEOUT | ERROR_PIPE_BUSY)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::proto::{Envelope, HostFrame, Request, AUTOMATIC_INPUT};
    use std::io::Cursor;

    #[test]
    fn generates_versioned_per_user_windows_pipe_names() {
        let alice = current_protocol_pipe_name("CONTOSO\\Alice").unwrap();
        let alice_lower = current_protocol_pipe_name("contoso\\alice").unwrap();
        let bob = current_protocol_pipe_name("CONTOSO\\Bob").unwrap();

        assert_eq!(
            alice, alice_lower,
            "case-folded Windows identity must match"
        );
        assert_ne!(alice, bob, "different users must receive distinct pipes");
        assert!(
            alice.starts_with(&format!(r"\\.\pipe\waylode-ptyd-v{PROTOCOL}-")),
            "unexpected pipe name: {alice}"
        );
        assert_eq!(pipe_protocol(&alice), Some(PROTOCOL));
        assert!(validate_pipe_name(&alice).is_ok());

        // Rejects empty or control-char identities and path traversal.
        assert!(current_protocol_pipe_name("").is_err());
        assert!(current_protocol_pipe_name("alice\x00bob").is_err());
        assert!(validate_pipe_name(r"\\.\pipe\waylode-ptyd-v4-..\evil").is_err());
        assert!(validate_pipe_name(r"C:\temp\waylode-ptyd-v4-1234").is_err());
    }

    #[test]
    fn pipe_name_for_dir_isolates_custom_dirs_and_preserves_default_dir_naming() {
        let dir_a = Path::new("/tmp/waylode-test-a");
        let dir_b = Path::new("/tmp/waylode-test-b");
        let pipe_a = pipe_name_for_dir(dir_a, PROTOCOL, "CONTOSO\\Alice").unwrap();
        let pipe_b = pipe_name_for_dir(dir_b, PROTOCOL, "CONTOSO\\Alice").unwrap();
        assert_ne!(pipe_a, pipe_b, "distinct custom dirs must not collide");
        assert_eq!(pipe_protocol(&pipe_a), Some(PROTOCOL));
        assert!(validate_pipe_name(&pipe_a).is_ok());

        if let Some(default_dir) = super::super::default_dir() {
            let canonical = pipe_name_for_user(PROTOCOL, "CONTOSO\\Alice").unwrap();
            let from_default = pipe_name_for_dir(&default_dir, PROTOCOL, "CONTOSO\\Alice").unwrap();
            assert_eq!(
                from_default, canonical,
                "default host dir must use the canonical per-user pipe name"
            );
        }
    }

    #[test]
    fn sddl_builder_enforces_owner_system_only_and_mandatory_integrity_label() {
        let medium = build_owner_system_sddl(MandatoryIntegrityLevel::Medium);
        assert_eq!(medium, "D:(A;;GA;;;OW)(A;;GA;;;SY)S:(ML;;NW;;;ME)");
        assert!(verify_sddl_is_user_system_only(&medium).is_ok());

        let high = build_owner_system_sddl(MandatoryIntegrityLevel::High);
        assert_eq!(high, "D:(A;;GA;;;OW)(A;;GA;;;SY)S:(ML;;NW;;;HI)");
        assert!(verify_sddl_is_user_system_only(&high).is_ok());

        let sid_sddl = build_sid_system_sddl(
            "S-1-5-21-3623811015-3361044348-30300820-1013",
            MandatoryIntegrityLevel::Medium,
        )
        .unwrap();
        assert_eq!(
            sid_sddl,
            "D:(A;;GA;;;S-1-5-21-3623811015-3361044348-30300820-1013)(A;;GA;;;SY)S:(ML;;NW;;;ME)"
        );
        assert!(verify_sddl_is_user_system_only(&sid_sddl).is_ok());

        // Broad principals or missing integrity label must fail audit.
        for bad in [
            "D:(A;;GA;;;OW)(A;;GA;;;SY)",
            "D:(A;;GA;;;WD)(A;;GA;;;SY)S:(ML;;NW;;;ME)",
            "D:(A;;GA;;;OW)(A;;GA;;;AU)(A;;GA;;;SY)S:(ML;;NW;;;ME)",
            "D:(A;;GA;;;OW)S:(ML;;NW;;;ME)",
        ] {
            assert!(
                verify_sddl_is_user_system_only(bad).is_err(),
                "expected SDDL audit failure for {bad}"
            );
        }

        // Invalid SIDs are rejected.
        assert!(build_sid_system_sddl("WD", MandatoryIntegrityLevel::Medium).is_err());
        assert!(build_sid_system_sddl("S-1-1-0", MandatoryIntegrityLevel::Medium).is_err());
    }

    #[test]
    fn transport_endpoint_validates_both_unix_and_windows_variants() {
        let unix_ep = TransportEndpoint::unix_socket(Path::new("/tmp/waylode-pty"), PROTOCOL);
        assert!(unix_ep.is_unix_socket());
        assert!(!unix_ep.is_windows_pipe());
        assert_eq!(unix_ep.protocol(), PROTOCOL);
        assert!(unix_ep.validate().is_ok());

        let win_ep = TransportEndpoint::windows_named_pipe(
            PROTOCOL,
            "S-1-5-21-1000-2000-3000-1001",
            MandatoryIntegrityLevel::Medium,
        )
        .unwrap();
        assert!(win_ep.is_windows_pipe());
        assert!(!win_ep.is_unix_socket());
        assert_eq!(win_ep.protocol(), PROTOCOL);
        assert!(win_ep
            .address_display()
            .starts_with(&format!(r"\\.\pipe\waylode-ptyd-v{PROTOCOL}-")));
        assert!(win_ep.validate().is_ok());

        // Round-trips cleanly via serde JSON.
        let json = serde_json::to_string(&win_ep).unwrap();
        let back: TransportEndpoint = serde_json::from_str(&json).unwrap();
        assert_eq!(back, win_ep);

        // ConPTY validation refuses zero dimensions or disabled Ctrl-C isolation.
        let mut bad_conpty = ConPtyHostConfig {
            isolate_ctrl_c: false,
            ..ConPtyHostConfig::default()
        };
        assert!(bad_conpty.validate().is_err());
        bad_conpty.isolate_ctrl_c = true;
        bad_conpty.cols = 0;
        assert!(bad_conpty.validate().is_err());
    }

    #[test]
    fn framed_pipe_stream_shares_exact_wire_format_with_unix() {
        let mut wire = Vec::new();
        {
            let mut tx = FramedPipeStream::new(&mut wire);
            tx.write_envelope(
                &Envelope {
                    id: 1,
                    request: Request::Hello {
                        protocol: PROTOCOL,
                        build: "0.2.0".into(),
                    },
                },
                b"",
            )
            .unwrap();
            tx.write_envelope(
                &Envelope {
                    id: 2,
                    request: Request::Write {
                        session: "conpty-1".into(),
                        flags: AUTOMATIC_INPUT,
                    },
                },
                b"dir\r\n",
            )
            .unwrap();
        }

        let mut rx = FramedPipeStream::new(Cursor::new(wire));
        let (e1, p1) = rx.read_envelope().unwrap().unwrap();
        assert_eq!(e1.id, 1);
        assert!(p1.is_empty());
        let (e2, p2) = rx.read_envelope().unwrap().unwrap();
        assert_eq!(
            e2.request,
            Request::Write {
                session: "conpty-1".into(),
                flags: AUTOMATIC_INPUT,
            }
        );
        assert_eq!(p2, b"dir\r\n");
        assert!(rx.read_envelope().unwrap().is_none());

        // Also round-trip HostFrame replies.
        let mut reply_wire = Vec::new();
        FramedPipeStream::new(&mut reply_wire)
            .write_host_frame(
                &HostFrame::Output {
                    session: "conpty-1".into(),
                },
                b"\x1b[32mok\x1b[0m",
            )
            .unwrap();
        let (hf, out) = FramedPipeStream::new(Cursor::new(reply_wire))
            .read_host_frame()
            .unwrap()
            .unwrap();
        assert_eq!(
            hf,
            HostFrame::Output {
                session: "conpty-1".into()
            }
        );
        assert_eq!(out, b"\x1b[32mok\x1b[0m");
    }
}
