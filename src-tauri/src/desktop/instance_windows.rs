// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Windows Named Pipe transport for [`super`] (`desktop::instance`).
//!
//! Security boundary:
//! - Every pipe instance is created with `PIPE_REJECT_REMOTE_CLIENTS`, so no
//!   network or SMB client can reach the mailbox.
//! - Every pipe instance carries an explicit, protected `SECURITY_DESCRIPTOR`
//!   DACL (`D:P(A;;GA;;;<current-user-sid>)`) granting access **only** to the
//!   current user's SID. If ACL construction fails, the mailbox refuses to
//!   start (fail closed, returning [`Claim::Unavailable`]).
//! - Single-owner claim semantics are enforced atomically by the kernel via
//!   `FILE_FLAG_FIRST_PIPE_INSTANCE` on the first pipe instance.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE,
    ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, FALSE, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, IsValidSecurityDescriptor, TokenUser, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, WaitNamedPipeW,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{
    read_pid, Claim, Ended, HandlerPool, HandlerSlot, Paths, PlatformStream, Primary, Reach,
    Secondary, Shared, HANDLER_TIMEOUT, HELLO_TIMEOUT, MAX_FRAME, RETRY,
};

/// Pipe mode applied to every server pipe instance. `PIPE_REJECT_REMOTE_CLIENTS`
/// ensures the Windows kernel refuses any connection originating over SMB/network.
pub(super) const PIPE_MODE: u32 =
    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;

/// Pipe buffer size large enough to hold a full [`MAX_FRAME`] JSON-line frame
/// without blocking a single-frame write.
const PIPE_BUFFER_BYTES: u32 = (MAX_FRAME + 4096) as u32;

/// Maximum Windows named pipe path length (`256` UTF-16 code units).
#[cfg(test)]
const MAX_PIPE_NAME_CHARS: usize = 256;

/// Derives a deterministic per-profile named pipe path under `\\.\pipe\`.
pub(super) fn pipe_name_for_dir(dir: &Path) -> String {
    // Windows paths are case-insensitive; normalize to lowercase after
    // canonicalization so equivalent spellings map to the same pipe.
    let normalized = dir.to_string_lossy().to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-instance-{hex}")
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// RAII wrapper around a Win32 `HANDLE` that closes it on drop.
struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel handles are process-global and safe to transfer across threads.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is an owned, valid Win32 handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// RAII wrapper around a `LocalAlloc`-allocated Win32 pointer freed via `LocalFree`.
struct LocalMem(*mut core::ffi::c_void);

impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Win32 API that documents `LocalFree`.
            unsafe {
                LocalFree(self.0 as HLOCAL);
            }
        }
    }
}

/// Explicit, protected self-relative `SECURITY_DESCRIPTOR` whose DACL grants
/// access strictly to the current user's SID and denies all other users.
pub(super) struct UserOnlySecurityDescriptor {
    sd: PSECURITY_DESCRIPTOR,
}

// SAFETY: The self-relative `SECURITY_DESCRIPTOR` returned by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is immutable after
// construction and is only freed once in `Drop`.
unsafe impl Send for UserOnlySecurityDescriptor {}
unsafe impl Sync for UserOnlySecurityDescriptor {}

impl Drop for UserOnlySecurityDescriptor {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            // SAFETY: `self.sd` was allocated by
            // `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                LocalFree(self.sd as HLOCAL);
            }
        }
    }
}

impl UserOnlySecurityDescriptor {
    /// Builds the explicit current-user-SID-only DACL for this process.
    /// Fails closed if the token, user SID, or security descriptor cannot be built.
    pub(super) fn current_user() -> Result<Self, String> {
        let sid = current_user_sid_string()?;
        let sddl = build_user_only_sddl(&sid)?;
        Self::from_sddl(&sddl)
    }

    pub(super) fn from_sddl(sddl: &str) -> Result<Self, String> {
        let wide = to_wide_nul(sddl);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16; `sd` receives a newly
        // allocated self-relative security descriptor freed with `LocalFree`.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "cannot build named pipe security descriptor: {err}"
            ));
        }
        // SAFETY: `sd` was just returned non-null by
        // `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        if unsafe { IsValidSecurityDescriptor(sd) } == 0 {
            unsafe {
                LocalFree(sd as HLOCAL);
            }
            return Err("named pipe security descriptor failed validation".into());
        }
        Ok(Self { sd })
    }

    #[cfg(test)]
    pub(super) fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.sd
    }

    fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.sd,
            bInheritHandle: FALSE,
        }
    }
}

/// Validates `sid` and builds a protected SDDL DACL granting `GENERIC_ALL`
/// exclusively to that SID (`D:P(A;;GA;;;<sid>)`).
pub(super) fn build_user_only_sddl(sid: &str) -> Result<String, String> {
    if !sid.starts_with("S-1-")
        || sid.len() < 6
        || !sid.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return Err(format!("invalid Windows user SID '{sid}'"));
    }
    Ok(format!("D:P(A;;GA;;;{sid})"))
}

/// Queries the current process token for its user SID string (`S-1-5-21-...`).
pub(super) fn current_user_sid_string() -> Result<String, String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `OpenProcessToken`
    // writes a real handle to `token` on success.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened == 0 || token.is_null() {
        let err = std::io::Error::last_os_error();
        return Err(format!("cannot open process token for pipe ACL: {err}"));
    }
    let _token_guard = OwnedHandle(token);

    let mut needed: u32 = 0;
    // SAFETY: probing required buffer size with null buffer is documented.
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("cannot size TokenUser buffer for pipe ACL: {err}"));
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buf = vec![0u64; words];
    let buf_bytes = (words * std::mem::size_of::<u64>()) as u32;
    // SAFETY: `buf` is 8-byte aligned and at least `needed` bytes long.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            buf_bytes,
            &mut needed,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("cannot read TokenUser for pipe ACL: {err}"));
    }
    // SAFETY: `GetTokenInformation(TokenUser)` populated a `TOKEN_USER` struct
    // at the start of `buf`, whose `User.Sid` points inside `buf`.
    let user_sid = unsafe { (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    if user_sid.is_null() {
        return Err("TokenUser returned a null SID".into());
    }

    let mut wide_ptr: *mut u16 = ptr::null_mut();
    // SAFETY: `user_sid` is valid for the lifetime of `buf`; `wide_ptr` is
    // allocated by Win32 and freed via `LocalFree` in `_mem`.
    let converted = unsafe { ConvertSidToStringSidW(user_sid, &mut wide_ptr) };
    if converted == 0 || wide_ptr.is_null() {
        let err = std::io::Error::last_os_error();
        return Err(format!("cannot format user SID for pipe ACL: {err}"));
    }
    let _mem = LocalMem(wide_ptr.cast());

    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
    while unsafe { *wide_ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `wide_ptr` is valid for `len` u16 elements.
    let slice = unsafe { std::slice::from_raw_parts(wide_ptr, len) };
    String::from_utf16(slice).map_err(|_| "user SID string is not valid UTF-16".into())
}

struct OwnedPipeHandle {
    handle: HANDLE,
    server: bool,
}

// SAFETY: Win32 pipe handles are process-global kernel handles safe to transfer
// and share across threads.
unsafe impl Send for OwnedPipeHandle {}
unsafe impl Sync for OwnedPipeHandle {}

impl Drop for OwnedPipeHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: `self.handle` is an owned, valid Win32 named pipe handle.
            unsafe {
                if self.server {
                    let _ = FlushFileBuffers(self.handle);
                    let _ = DisconnectNamedPipe(self.handle);
                }
                CloseHandle(self.handle);
            }
        }
    }
}

/// Cross-thread-clonable synchronous Windows Named Pipe stream with
/// `PeekNamedPipe`-backed read deadlines and hang-up detection.
pub(super) struct PipeStream {
    handle: Arc<OwnedPipeHandle>,
    read_timeout_ms: Arc<AtomicU64>,
    write_timeout_ms: Arc<AtomicU64>,
}

pub(super) type TransportStream = PipeStream;

impl PipeStream {
    fn new(handle: HANDLE, server: bool) -> Self {
        Self {
            handle: Arc::new(OwnedPipeHandle { handle, server }),
            read_timeout_ms: Arc::new(AtomicU64::new(0)),
            write_timeout_ms: Arc::new(AtomicU64::new(0)),
        }
    }
}

fn duration_to_atomic_ms(dur: Option<Duration>) -> u64 {
    match dur {
        None => 0,
        Some(d) => u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1),
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let timeout_ms = self.read_timeout_ms.load(Ordering::Acquire);
        if timeout_ms > 0 {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let mut sleep_ms = 1u64;
            loop {
                let mut avail: u32 = 0;
                // SAFETY: `self.handle.handle` is a valid pipe handle.
                let ok = unsafe {
                    PeekNamedPipe(
                        self.handle.handle,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                        &mut avail,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    // SAFETY: reading thread-local Win32 error code.
                    let err = unsafe { GetLastError() };
                    if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                        return Ok(0);
                    }
                    return Err(std::io::Error::from_raw_os_error(err as i32));
                }
                if avail > 0 {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "named pipe read timed out",
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(sleep_ms)));
                sleep_ms = (sleep_ms * 2).min(5);
            }
        }

        let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut read: u32 = 0;
        // SAFETY: `self.handle.handle` is valid and `buf` has length `>= to_read`.
        let ok = unsafe {
            ReadFile(
                self.handle.handle,
                buf.as_mut_ptr(),
                to_read,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            // SAFETY: reading thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                return Ok(0);
            }
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }
        Ok(read as usize)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut written: u32 = 0;
        // SAFETY: `self.handle.handle` is valid and `buf` has length `>= to_write`.
        let ok = unsafe {
            WriteFile(
                self.handle.handle,
                buf.as_ptr(),
                to_write,
                &mut written,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // SAFETY: `self.handle.handle` is a valid pipe handle.
        let ok = unsafe { FlushFileBuffers(self.handle.handle) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

impl PlatformStream for PipeStream {
    fn try_clone_stream(&self) -> std::io::Result<Self> {
        Ok(Self {
            handle: Arc::clone(&self.handle),
            read_timeout_ms: Arc::clone(&self.read_timeout_ms),
            write_timeout_ms: Arc::clone(&self.write_timeout_ms),
        })
    }

    fn set_read_timeout_stream(&self, dur: Option<Duration>) -> std::io::Result<()> {
        self.read_timeout_ms
            .store(duration_to_atomic_ms(dur), Ordering::Release);
        Ok(())
    }

    fn set_write_timeout_stream(&self, dur: Option<Duration>) -> std::io::Result<()> {
        self.write_timeout_ms
            .store(duration_to_atomic_ms(dur), Ordering::Release);
        Ok(())
    }

    fn peer_hung_up_silently(&self) -> bool {
        let mut avail: u32 = 0;
        // SAFETY: `self.handle.handle` is a valid pipe handle.
        let ok = unsafe {
            PeekNamedPipe(
                self.handle.handle,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut avail,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            // SAFETY: reading thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            return err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED;
        }
        false
    }

    fn setup_server(&mut self, _own_uid: u32) -> Result<(), Ended> {
        // Same-user isolation and remote-client rejection are enforced by the
        // Windows kernel via the pipe's explicit user-SID-only DACL and
        // `PIPE_REJECT_REMOTE_CLIENTS` before `ConnectNamedPipe` completes.
        self.set_read_timeout_stream(Some(HANDLER_TIMEOUT))
            .and_then(|()| self.set_write_timeout_stream(Some(HANDLER_TIMEOUT)))
            .map_err(|error| Ended::before_first_frame(self, format!("pipe setup: {error}")))
    }
}

pub(super) struct PrimaryTransport {
    pipe_name_wide: Vec<u16>,
    shared: Arc<Shared>,
}

impl PrimaryTransport {
    pub(super) fn shutdown(&self) {
        // Wake the blocked `ConnectNamedPipe` in `accept_loop` by opening and
        // immediately closing a dummy local client handle. Because `closing` is
        // already `true`, `accept_loop` will discard this connection and exit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.shared.accept_exited.load(Ordering::Acquire) && Instant::now() < deadline {
            // SAFETY: `pipe_name_wide` is NUL-terminated UTF-16.
            let handle = unsafe {
                CreateFileW(
                    self.pipe_name_wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // SAFETY: `handle` is a valid handle just returned by `CreateFileW`.
                unsafe {
                    CloseHandle(handle);
                }
                break;
            }
            // SAFETY: reading thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND {
                break;
            }
            if err == ERROR_PIPE_BUSY {
                // SAFETY: `pipe_name_wide` is NUL-terminated UTF-16.
                unsafe {
                    WaitNamedPipeW(self.pipe_name_wide.as_ptr(), 50);
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
pub(super) fn socket_fits(paths: &Paths) -> bool {
    paths.socket.as_os_str().len() <= MAX_PIPE_NAME_CHARS
}

pub(super) fn write_says_peer_left(reason: &str) -> bool {
    let code = reason
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once("(os error "))
        .and_then(|(_, number)| number.parse::<u32>().ok());
    matches!(
        code,
        Some(x) if x == ERROR_BROKEN_PIPE || x == ERROR_NO_DATA || x == ERROR_PIPE_NOT_CONNECTED
    )
}

fn create_pipe_instance(
    name_wide: &[u16],
    sd: &UserOnlySecurityDescriptor,
    first_instance: bool,
) -> Result<HANDLE, std::io::Error> {
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let sa = sd.security_attributes();
    // SAFETY: `name_wide` is NUL-terminated UTF-16; `sa` points to a valid
    // `SECURITY_DESCRIPTOR` alive for the duration of this call.
    let handle = unsafe {
        CreateNamedPipeW(
            name_wide.as_ptr(),
            open_mode,
            PIPE_MODE,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            &sa,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(handle)
}

fn connect_pipe_within(pipe_name: &str, hello: Duration) -> Result<Secondary, Reach> {
    let name_wide = to_wide_nul(pipe_name);
    let deadline = Instant::now() + hello;
    let handle = loop {
        // SAFETY: `name_wide` is NUL-terminated UTF-16.
        // `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` prevents the server
        // from impersonating the client's security context.
        let handle = unsafe {
            CreateFileW(
                name_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            break handle;
        }
        // SAFETY: reading thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND {
            return Err(Reach::Unreachable("named pipe not found".into()));
        }
        if err == ERROR_PIPE_BUSY {
            let now = Instant::now();
            if now >= deadline {
                return Err(Reach::Unreachable("named pipe busy until deadline".into()));
            }
            let wait_ms = u32::try_from(deadline.saturating_duration_since(now).as_millis())
                .unwrap_or(100)
                .clamp(1, 100);
            // SAFETY: `name_wide` is NUL-terminated UTF-16.
            unsafe {
                WaitNamedPipeW(name_wide.as_ptr(), wait_ms);
            }
            continue;
        }
        return Err(Reach::Unreachable(format!(
            "connect: {}",
            std::io::Error::from_raw_os_error(err as i32)
        )));
    };

    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(50));
    Secondary::from_stream(PipeStream::new(handle, false), remaining)
}

pub(super) fn reach_owner(dir: &Path, hello: Duration) -> Option<Secondary> {
    let canonical = dir.canonicalize().ok()?;
    let pipe_name = pipe_name_for_dir(&canonical);
    connect_pipe_within(&pipe_name, hello).ok()
}

pub(super) fn claim(dir: &Path, deadline: Duration) -> Claim {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Claim::Unavailable(format!("cannot create {}: {error}", dir.display()));
    }
    let dir = match dir.canonicalize() {
        Ok(dir) => dir,
        Err(error) => {
            return Claim::Unavailable(format!("cannot resolve {}: {error}", dir.display()))
        }
    };
    let paths = Paths::in_dir(&dir);
    let pipe_name = pipe_name_for_dir(&dir);
    let pipe_name_wide = to_wide_nul(&pipe_name);

    // Fail closed: never create a pipe if the explicit current-user-SID-only
    // security descriptor cannot be constructed.
    let sd = match UserOnlySecurityDescriptor::current_user() {
        Ok(sd) => Arc::new(sd),
        Err(error) => return Claim::Unavailable(error),
    };

    let started = Instant::now();
    loop {
        match create_pipe_instance(&pipe_name_wide, &sd, true) {
            Ok(first_handle) => {
                // Best-effort PID record for diagnostics/Blocked reporting.
                if let Ok(mut file) = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&paths.lock)
                {
                    let _ = write!(file, "{}", std::process::id()).and_then(|()| file.flush());
                }
                let shared = Arc::new(Shared::new(0));
                let accept_shared = Arc::clone(&shared);
                let accept_name = pipe_name_wide.clone();
                let accept_sd = Arc::clone(&sd);
                let first = OwnedHandle(first_handle);
                let spawn_res = crate::supervisor::spawn_once(
                    "instance-mailbox",
                    "single-instance mailbox",
                    move || {
                        let raw = first.0;
                        std::mem::forget(first);
                        accept_loop(raw, accept_name, accept_sd, accept_shared);
                    },
                );
                let mailbox_error = spawn_res
                    .err()
                    .map(|error| format!("cannot start the mailbox: {error}"));
                let transport = PrimaryTransport {
                    pipe_name_wide,
                    shared: Arc::clone(&shared),
                };
                return Claim::Primary(Primary::new(shared, mailbox_error, transport));
            }
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                // `FILE_FLAG_FIRST_PIPE_INSTANCE` returns `ERROR_ACCESS_DENIED`
                // when another process already owns the pipe name.
                match connect_pipe_within(&pipe_name, HELLO_TIMEOUT) {
                    Ok(secondary) => return Claim::Secondary(secondary),
                    Err(Reach::Incompatible { pid, reason }) => {
                        return Claim::Blocked {
                            pid: Some(pid),
                            reason,
                        }
                    }
                    Err(Reach::Unreachable(reason)) => {
                        if started.elapsed() >= deadline {
                            return Claim::Blocked {
                                pid: read_pid(&paths.lock),
                                reason,
                            };
                        }
                    }
                }
            }
            Err(error) => {
                return Claim::Unavailable(format!("cannot create named pipe {pipe_name}: {error}"))
            }
        }
        std::thread::sleep(RETRY);
    }
}

fn accept_loop(
    first_handle: HANDLE,
    name_wide: Vec<u16>,
    sd: Arc<UserOnlySecurityDescriptor>,
    shared: Arc<Shared>,
) {
    let pool = HandlerPool::new(shared.clone());
    let _exited = std::mem::DropGuard::new((shared.clone(), pool.clone()), |(shared, pool)| {
        pool.close();
        shared.accept_exited.store(true, Ordering::Release);
    });

    let mut current: Option<HANDLE> = Some(first_handle);
    while !shared.closing.load(Ordering::Acquire) {
        let handle = match current.take() {
            Some(h) => h,
            None => match create_pipe_instance(&name_wide, &sd, false) {
                Ok(h) => h,
                Err(error) => {
                    log::warn!(target: "desktop", "instance mailbox pipe create failed: {error}");
                    std::thread::sleep(RETRY);
                    continue;
                }
            },
        };

        // SAFETY: `handle` is an owned, valid server-side named pipe handle.
        let connected = unsafe { ConnectNamedPipe(handle, ptr::null_mut()) };
        shared.accept_wakes.fetch_add(1, Ordering::Relaxed);
        let ok = if connected != 0 {
            true
        } else {
            // SAFETY: reading thread-local Win32 error code.
            unsafe { GetLastError() == ERROR_PIPE_CONNECTED }
        };

        if !ok {
            let error = std::io::Error::last_os_error();
            // SAFETY: closing failed pipe instance handle.
            unsafe {
                CloseHandle(handle);
            }
            if shared.closing.load(Ordering::Acquire) {
                break;
            }
            log::warn!(target: "desktop", "instance mailbox accept failed: {error}");
            std::thread::sleep(RETRY);
            continue;
        }

        if shared.closing.load(Ordering::Acquire) {
            // SAFETY: disconnecting and closing dummy shutdown wakeup connection.
            unsafe {
                DisconnectNamedPipe(handle);
                CloseHandle(handle);
            }
            break;
        }

        // Pre-create the next listening pipe instance before dispatching this
        // connection so concurrent clients never hit `ERROR_FILE_NOT_FOUND`.
        if let Ok(next) = create_pipe_instance(&name_wide, &sd, false) {
            current = Some(next);
        }

        if shared.active.fetch_add(1, Ordering::AcqRel) >= HandlerPool::MAX_WORKERS {
            shared.active.fetch_sub(1, Ordering::AcqRel);
            // SAFETY: closing excess connection when handler pool is saturated.
            unsafe {
                DisconnectNamedPipe(handle);
                CloseHandle(handle);
            }
            continue;
        }

        let stream = PipeStream::new(handle, true);
        let slot = HandlerSlot(shared.clone());
        let submitted = pool.submit(Box::new(move || super::handle(stream, &slot.0)));
        if let Err(error) = submitted {
            log::warn!(target: "desktop", "instance mailbox could not answer a launch: {error}");
        }
    }

    if let Some(leftover) = current {
        // SAFETY: closing unused pre-created pipe instance on shutdown.
        unsafe {
            CloseHandle(leftover);
        }
    }
}
