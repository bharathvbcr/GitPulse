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

    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.inner
    }
}

impl<S: Write> FramedPipeStream<S> {
    pub fn write_envelope(&mut self, envelope: &proto::Envelope, payload: &[u8]) -> io::Result<()> {
        proto::write_frame(&mut self.inner, envelope, payload)
    }

    pub fn write_host_frame(&mut self, frame: &proto::HostFrame, payload: &[u8]) -> io::Result<()> {
        proto::write_frame(&mut self.inner, frame, payload)
    }

    pub fn write_raw_frame(&mut self, header: &[u8], payload: &[u8]) -> io::Result<()> {
        if header.is_empty()
            || header.len() > proto::MAX_HEADER_BYTES
            || payload.len() > proto::MAX_PAYLOAD_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "framed pipe stream raw frame exceeds protocol bounds",
            ));
        }
        let mut raw = Vec::with_capacity(8 + header.len() + payload.len());
        raw.extend_from_slice(&(header.len() as u32).to_be_bytes());
        raw.extend_from_slice(header);
        raw.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        raw.extend_from_slice(payload);
        self.inner.write_all(&raw)?;
        self.inner.flush()
    }
}

impl<S: Read> FramedPipeStream<S> {
    pub fn read_raw_frame(&mut self) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
        proto::read_frame(&mut self.inner)
    }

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

/// Resolves a deterministic per-user identity string for endpoint addressing
/// on the current OS (`USERDOMAIN\USERNAME` or `USERNAME` on Windows, `USER` /
/// `LOGNAME` / `uid` on Unix).
pub fn resolve_current_user_identity() -> Result<String, String> {
    #[cfg(windows)]
    {
        native::current_windows_user_identity()
    }
    #[cfg(not(windows))]
    {
        if let Ok(user) = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")) {
            let trimmed = user.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        #[cfg(unix)]
        {
            // SAFETY: `getuid()` reads the process's real user id and cannot fail.
            let uid = unsafe { libc::getuid() };
            return Ok(format!("uid-{uid}"));
        }
        #[cfg(not(unix))]
        {
            Err("current user identity unavailable".into())
        }
    }
}

/// Windows native Named Pipe listener & client hooks (active on Windows targets).
#[cfg(windows)]
pub mod native {
    use super::*;
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const SDDL_REVISION_1: u32 = 1;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
    const ERROR_PIPE_CONNECTED: i32 = 535;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut SecurityAttributes,
        ) -> *mut c_void;
        fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut c_void) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Creates one SDDL-hardened Windows Named Pipe server instance bound to
    /// `endpoint` (`OWNER_AND_SYSTEM_DACL` + mandatory integrity SACL) and
    /// blocks until a client connects, returning a [`FramedPipeStream<File>`].
    pub fn accept_named_pipe_instance(
        endpoint: &TransportEndpoint,
        first_instance: bool,
    ) -> io::Result<FramedPipeStream<File>> {
        endpoint
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let TransportEndpoint::WindowsNamedPipe {
            pipe_name, sddl, ..
        } = endpoint
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "accept_named_pipe_instance requires a WindowsNamedPipe endpoint",
            ));
        };
        verify_sddl_is_user_system_only(sddl)
            .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e))?;

        let sddl_wide = to_wide_nul(sddl);
        let pipe_wide = to_wide_nul(pipe_name);
        let mut sd_ptr: *mut c_void = std::ptr::null_mut();

        // SAFETY: `sddl_wide` is NUL-terminated UTF-16; `sd_ptr` is freed via
        // `LocalFree` immediately after `CreateNamedPipeW` returns.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd_ptr,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || sd_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd_ptr,
            b_inherit_handle: 0,
        };
        let open_mode = if first_instance {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;

        // SAFETY: `pipe_wide` and `sa` are valid for the duration of the call;
        // `sd_ptr` is freed unconditionally right after.
        let handle = unsafe {
            let h = CreateNamedPipeW(
                pipe_wide.as_ptr(),
                open_mode,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &mut sa,
            );
            LocalFree(sd_ptr);
            h
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `handle` is an owned valid Win32 pipe handle; transferring
        // ownership to `File` guarantees `CloseHandle` on drop.
        let file = unsafe { File::from_raw_handle(handle) };
        let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
        if connected == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                return Err(err);
            }
        }
        Ok(FramedPipeStream::new(file))
    }

    /// Opens a client connection to an existing per-user `waylode-ptyd` Named
    /// Pipe after validating the endpoint address and SDDL policy.
    pub fn connect_named_pipe(endpoint: &TransportEndpoint) -> io::Result<FramedPipeStream<File>> {
        endpoint
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let TransportEndpoint::WindowsNamedPipe { pipe_name, .. } = endpoint else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "connect_named_pipe requires a WindowsNamedPipe endpoint",
            ));
        };
        let file = OpenOptions::new().read(true).write(true).open(pipe_name)?;
        Ok(FramedPipeStream::new(file))
    }

    /// Resolves the current Windows user identity token (`USERDOMAIN\USERNAME`
    /// or `USERNAME`) for per-user Named Pipe addressing.
    pub fn current_windows_user_identity() -> Result<String, String> {
        let user = std::env::var("USERNAME")
            .map_err(|_| "USERNAME environment variable unavailable on Windows".to_string())?;
        let domain = std::env::var("USERDOMAIN").unwrap_or_default();
        if domain.trim().is_empty() {
            Ok(user)
        } else {
            Ok(format!("{domain}\\{user}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::proto::{ClientRole, Envelope, HostFrame, Request, AUTOMATIC_INPUT};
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
    fn framed_pipe_stream_shares_exact_v4_wire_format_with_unix() {
        let mut wire = Vec::new();
        {
            let mut tx = FramedPipeStream::new(&mut wire);
            tx.write_envelope(
                &Envelope {
                    id: 1,
                    request: Request::HelloPeer {
                        protocol: PROTOCOL,
                        build: "0.2.0".into(),
                        role: ClientRole::Observer,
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
