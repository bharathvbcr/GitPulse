// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Windows named-pipe transport for [`super`] (`desktop::instance`).
//!
//! The Unix transport accepts a peer only when it runs as this user. A pipe
//! name is one namespace for the whole machine, so both ends check that here:
//!
//! - **The client checks the server before it reads or sends anything.** The
//!   pipe object's owner is this account, and the process that created the
//!   instance (`GetNamedPipeServerProcessId`) runs as this account at this
//!   integrity level. A pipe another account, or a lower-integrity process,
//!   created under our name is refused.
//! - **The server checks the client** (`GetNamedPipeClientProcessId`) the same
//!   way before it greets it.
//! - **The descriptor** names this account as owner, grants it alone
//!   (`D:P(A;;GA;;;sid)`; the default would let Everyone read) and labels the
//!   pipe with this process's integrity level, so a lower one can neither
//!   write to it nor add an instance.
//! - `PIPE_REJECT_REMOTE_CLIENTS`: no connection from another machine.
//! - `FILE_FLAG_FIRST_PIPE_INSTANCE` claims the name. The accept loop holds an
//!   instance for as long as it runs, so the name is never free to be taken
//!   while the app answers. A claim that fails is reported, never worked round.
//! - No handle is inheritable.
//! - Every read and write is overlapped with a deadline, so a peer that stops
//!   reading or writing cannot hold a handler. `FlushFileBuffers`, which waits
//!   for the peer with no limit, is never called.
//!
//! What this does not stop: a process of this account at this integrity level,
//! which may do as this user does (as on Unix); and another account creating
//! the name first, which keeps the mailbox from starting (and is reported).

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE,
    ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, FALSE, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsValidSecurityDescriptor, TokenUser,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PeekNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::sysload::winproc::sys::{principal_of, Principal};

use super::{
    pipe_name_for_dir, read_pid, Claim, Ended, HandlerPool, HandlerSlot, Paths, PlatformStream,
    Primary, Reach, Secondary, Shared, HANDLER_TIMEOUT, HELLO_TIMEOUT, MAX_FRAME, RETRY,
};

/// Pipe mode applied to every server pipe instance. `PIPE_REJECT_REMOTE_CLIENTS`
/// makes Windows refuse any connection that comes over the network.
pub(super) const PIPE_MODE: u32 =
    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;

/// Pipe buffer size large enough to hold a full [`MAX_FRAME`] JSON-line frame.
const PIPE_BUFFER_BYTES: u32 = (MAX_FRAME + 4096) as u32;

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// RAII wrapper around a Win32 `HANDLE` that closes it on drop.
pub(super) struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel handles are process-global and safe to use from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; the handle value itself is never changed after creation.
unsafe impl Sync for OwnedHandle {}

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

/// This process as the other end of a pipe must be: fails closed when its own
/// token cannot be read.
pub(super) fn own_principal() -> Result<Principal, String> {
    principal_of(std::process::id())
        .ok_or_else(|| "cannot read this process's account and integrity level".to_string())
}

/// The last sub-authority of an integrity SID (`S-1-16-<rid>`): 4096 low,
/// 8192 medium, 12288 high.
fn integrity_rid(integrity: &[u8]) -> Option<u32> {
    let bytes = integrity.get(integrity.len().checked_sub(4)?..)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Explicit self-relative `SECURITY_DESCRIPTOR`: owner and sole grantee this
/// account, labelled with this integrity level.
pub(super) struct UserOnlySecurityDescriptor {
    sd: PSECURITY_DESCRIPTOR,
}

// SAFETY: The self-relative `SECURITY_DESCRIPTOR` is immutable after
// construction and is only freed once in `Drop`.
unsafe impl Send for UserOnlySecurityDescriptor {}
// SAFETY: as above.
unsafe impl Sync for UserOnlySecurityDescriptor {}

impl Drop for UserOnlySecurityDescriptor {
    fn drop(&mut self) {
        drop(LocalMem(self.sd));
    }
}

impl UserOnlySecurityDescriptor {
    /// Fails closed if the token, the account or the descriptor cannot be read
    /// or built.
    pub(super) fn current_user() -> Result<Self, String> {
        let sid = current_user_sid_string()?;
        let rid = integrity_rid(&own_principal()?.integrity)
            .ok_or_else(|| "cannot read this process's integrity level".to_string())?;
        Self::from_sddl(&build_user_only_sddl(&sid, rid)?)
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
        let built = Self { sd };
        // SAFETY: `sd` was just returned non-null.
        if unsafe { IsValidSecurityDescriptor(built.sd) } == 0 {
            return Err("named pipe security descriptor failed validation".into());
        }
        Ok(built)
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

/// Validates `sid` and builds the pipe's SDDL: that account owns it and is
/// alone granted `GENERIC_ALL`, and nothing below integrity `rid` may read or
/// write it.
pub(super) fn build_user_only_sddl(sid: &str, rid: u32) -> Result<String, String> {
    if !sid.starts_with("S-1-")
        || sid.len() < 6
        || !sid
            .bytes()
            .all(|b| b == b'S' || b.is_ascii_digit() || b == b'-')
        || sid.matches('S').count() != 1
    {
        return Err(format!("invalid Windows user SID '{sid}'"));
    }
    Ok(format!(
        "O:{sid}D:P(A;;GA;;;{sid})S:(ML;;NWNR;;;S-1-16-{rid})"
    ))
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

/// Why `theirs` may not be the other end of this user's mailbox.
pub(super) fn check_principal(
    theirs: Option<Principal>,
    expected: &Principal,
) -> Result<(), String> {
    match theirs {
        None => Err("its account and integrity level cannot be read".into()),
        Some(theirs) if theirs.user != expected.user => Err("it runs as another account".into()),
        Some(theirs) if theirs.integrity != expected.integrity => Err(format!(
            "it runs at integrity level {:?}, this process at {:?} (is one of them run as administrator?)",
            integrity_rid(&theirs.integrity),
            integrity_rid(&expected.integrity)
        )),
        Some(_) => Ok(()),
    }
}

/// The client's check of a pipe it has opened, before anything is read from or
/// written to it: the pipe object belongs to this account, and so does the
/// process serving this instance, at this integrity level.
fn verify_server(pipe: HANDLE, expected: &Principal) -> Result<(), String> {
    let mut owner: PSID = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `pipe` is open with `GENERIC_READ` (so `READ_CONTROL`); `owner`
    // points into `sd`, which `LocalMem` frees.
    let status = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut sd,
        )
    };
    let _sd = LocalMem(sd);
    if status != 0 || owner.is_null() {
        return Err(format!(
            "the pipe's owner cannot be read: {}",
            std::io::Error::from_raw_os_error(status as i32)
        ));
    }
    // SAFETY: `owner` is a valid SID inside `sd`, `GetLengthSid` bytes long.
    let owner =
        unsafe { std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize) };
    if owner != expected.user.as_slice() {
        return Err("the pipe belongs to another account".into());
    }
    let mut pid = 0u32;
    // SAFETY: `pipe` is a live pipe handle and `pid` a writable u32.
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) } == 0 {
        return Err(format!(
            "the pipe's server cannot be named: {}",
            std::io::Error::last_os_error()
        ));
    }
    check_principal(principal_of(pid), expected)
        .map_err(|why| format!("the process serving the pipe is refused: {why}"))
}

fn new_event() -> std::io::Result<OwnedHandle> {
    // SAFETY: a manual-reset, unnamed, non-inheritable event.
    let event = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
    if event.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OwnedHandle(event))
}

/// Runs one overlapped operation on `handle`: `start` begins it, and it is
/// waited for no longer than `within` (`None`: no limit), or until `stop` is
/// signalled. A wait that ends first cancels the operation, then waits for the
/// system to finish with the buffers before returning.
fn overlapped(
    handle: HANDLE,
    within: Option<Duration>,
    stop: Option<HANDLE>,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> std::io::Result<u32> {
    let done = new_event()?;
    let mut operation = OVERLAPPED {
        hEvent: done.0,
        ..OVERLAPPED::default()
    };
    if start(&mut operation) == 0 {
        // SAFETY: reading this thread's last error.
        let code = unsafe { GetLastError() };
        if code != ERROR_IO_PENDING {
            return Err(std::io::Error::from_raw_os_error(code as i32));
        }
    }
    let handles = [done.0, stop.unwrap_or(ptr::null_mut())];
    let count = if stop.is_some() { 2 } else { 1 };
    let millis = within.map_or(INFINITE, |d| {
        u32::try_from(d.as_millis())
            .unwrap_or(INFINITE - 1)
            .clamp(1, INFINITE - 1)
    });
    // SAFETY: the first `count` entries of `handles` are live events.
    let waited = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), FALSE, millis) };
    if waited != WAIT_OBJECT_0 {
        // SAFETY: `operation` is the one pending on `handle`.
        unsafe {
            CancelIoEx(handle, &operation);
        }
    }
    let mut moved = 0u32;
    // SAFETY: waits until the operation has ended, so neither `operation` nor
    // the caller's buffer is used by the system after this function returns.
    if unsafe { GetOverlappedResult(handle, &operation, &mut moved, TRUE) } != 0 {
        return Ok(moved);
    }
    let error = std::io::Error::last_os_error();
    if waited != WAIT_OBJECT_0 {
        return Err(std::io::Error::new(
            ErrorKind::TimedOut,
            "named pipe operation timed out",
        ));
    }
    Err(error)
}

fn peer_is_gone(error: &std::io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        let code = code as u32;
        code == ERROR_BROKEN_PIPE || code == ERROR_PIPE_NOT_CONNECTED
    })
}

struct OwnedPipeHandle {
    handle: OwnedHandle,
    /// On the server's end, who the client must be.
    client_must_be: Option<Arc<Principal>>,
}

impl OwnedPipeHandle {
    fn read_within(&self, buf: &mut [u8], within: Option<Duration>) -> std::io::Result<usize> {
        let pipe = self.handle.0;
        let length = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let into = buf.as_mut_ptr();
        // SAFETY: `into` is writable for `length` bytes until `overlapped` returns.
        let read = overlapped(pipe, within, None, |operation| unsafe {
            ReadFile(pipe, into, length, ptr::null_mut(), operation)
        });
        match read {
            Ok(read) => Ok(read as usize),
            Err(error) if peer_is_gone(&error) => Ok(0),
            Err(error) => Err(error),
        }
    }
}

impl Drop for OwnedPipeHandle {
    fn drop(&mut self) {
        if self.client_must_be.is_none() {
            return;
        }
        // `DisconnectNamedPipe` discards what the client has not read yet, so
        // wait, bounded, for the client to close its end first.
        let deadline = Instant::now() + HANDLER_TIMEOUT;
        let mut spare = [0u8; 512];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !matches!(self.read_within(&mut spare, Some(left)), Ok(1..)) {
                break;
            }
        }
        // SAFETY: a live server-side pipe handle.
        unsafe {
            DisconnectNamedPipe(self.handle.0);
        }
    }
}

/// Cloneable named-pipe stream with read and write deadlines.
pub(super) struct PipeStream {
    pipe: Arc<OwnedPipeHandle>,
    read_timeout_ms: Arc<AtomicU64>,
    write_timeout_ms: Arc<AtomicU64>,
}

pub(super) type TransportStream = PipeStream;

impl PipeStream {
    fn new(handle: OwnedHandle, client_must_be: Option<Arc<Principal>>) -> Self {
        Self {
            pipe: Arc::new(OwnedPipeHandle {
                handle,
                client_must_be,
            }),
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

fn atomic_ms_to_duration(ms: &AtomicU64) -> Option<Duration> {
    Some(ms.load(Ordering::Acquire))
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.pipe
            .read_within(buf, atomic_ms_to_duration(&self.read_timeout_ms))
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let pipe = self.pipe.handle.0;
        let length = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let from = buf.as_ptr();
        // SAFETY: `from` is readable for `length` bytes until `overlapped` returns.
        overlapped(
            pipe,
            atomic_ms_to_duration(&self.write_timeout_ms),
            None,
            |operation| unsafe { WriteFile(pipe, from, length, ptr::null_mut(), operation) },
        )
        .map(|written| written as usize)
    }

    /// Nothing is buffered in this process, and `FlushFileBuffers` would wait
    /// for the peer to read with no time limit.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PlatformStream for PipeStream {
    fn try_clone_stream(&self) -> std::io::Result<Self> {
        Ok(Self {
            pipe: Arc::clone(&self.pipe),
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
        // SAFETY: a live pipe handle; only the count is asked for.
        let ok = unsafe {
            PeekNamedPipe(
                self.pipe.handle.0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut avail,
                ptr::null_mut(),
            )
        };
        ok == 0 && peer_is_gone(&std::io::Error::last_os_error())
    }

    fn setup_server(&mut self, _own_uid: u32) -> Result<(), Ended> {
        if let Err(error) = self
            .set_read_timeout_stream(Some(HANDLER_TIMEOUT))
            .and_then(|()| self.set_write_timeout_stream(Some(HANDLER_TIMEOUT)))
        {
            return Err(Ended::before_first_frame(
                self,
                format!("pipe setup: {error}"),
            ));
        }
        let Some(expected) = self.pipe.client_must_be.as_deref() else {
            return Err(Ended::Refused("not a server's pipe".into()));
        };
        let mut pid = 0u32;
        // SAFETY: a connected server-side pipe handle and a writable u32.
        let named = unsafe { GetNamedPipeClientProcessId(self.pipe.handle.0, &mut pid) } != 0;
        check_principal(named.then(|| principal_of(pid)).flatten(), expected)
            .map_err(|why| Ended::Refused(format!("connection from process {pid}: {why}")))
    }
}

pub(super) struct PrimaryTransport {
    /// Signalled to end the accept loop.
    stop: Arc<OwnedHandle>,
    shared: Arc<Shared>,
}

impl PrimaryTransport {
    /// Ends the accept loop and waits for it, so the name is free on return.
    pub(super) fn shutdown(&self) {
        // SAFETY: a live event owned by `stop`.
        unsafe {
            SetEvent(self.stop.0);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.shared.accept_exited.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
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

pub(super) fn create_pipe_instance(
    name_wide: &[u16],
    sd: &UserOnlySecurityDescriptor,
    first_instance: bool,
) -> Result<OwnedHandle, std::io::Error> {
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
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
    Ok(OwnedHandle(handle))
}

/// Opens the pipe and returns it only once [`verify_server`] has accepted the
/// other end. `SECURITY_IDENTIFICATION` keeps any server from acting as us.
pub(super) fn connect_expecting(
    pipe_name: &str,
    hello: Duration,
    expected: &Principal,
) -> Result<Secondary, Reach> {
    let name_wide = to_wide_nul(pipe_name);
    let deadline = Instant::now() + hello;
    let handle = loop {
        // SAFETY: `name_wide` is NUL-terminated UTF-16.
        let handle = unsafe {
            CreateFileW(
                name_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            break OwnedHandle(handle);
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

    if let Err(why) = verify_server(handle.0, expected) {
        log::warn!(target: "desktop", "the pipe {pipe_name} is not used: {why}");
        return Err(Reach::Unreachable(why));
    }
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(50));
    Secondary::from_stream(PipeStream::new(handle, None), remaining)
}

pub(super) fn reach_owner(dir: &Path, hello: Duration) -> Option<Secondary> {
    let canonical = dir.canonicalize().ok()?;
    let own = own_principal().ok()?;
    connect_expecting(&pipe_name_for_dir(&canonical), hello, &own).ok()
}

pub(super) fn claim(dir: &Path, deadline: Duration) -> Claim {
    match own_principal() {
        Ok(own) => claim_expecting(dir, deadline, own),
        Err(error) => Claim::Unavailable(error),
    }
}

/// [`claim`], with who a client must be: always this process's own account and
/// integrity level, except in the test that shows another is refused.
pub(super) fn claim_expecting(dir: &Path, deadline: Duration, client: Principal) -> Claim {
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

    // Fail closed: never create a pipe with the default descriptor.
    let (sd, own) = match (UserOnlySecurityDescriptor::current_user(), own_principal()) {
        (Ok(sd), Ok(own)) => (sd, own),
        (Err(error), _) | (_, Err(error)) => return Claim::Unavailable(error),
    };

    let started = Instant::now();
    loop {
        match create_pipe_instance(&pipe_name_wide, &sd, true) {
            Ok(first) => {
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
                let stop = match new_event() {
                    Ok(stop) => Arc::new(stop),
                    Err(error) => {
                        return Claim::Unavailable(format!("cannot create the stop event: {error}"))
                    }
                };
                let accept_shared = Arc::clone(&shared);
                let accept_stop = Arc::clone(&stop);
                let client = Arc::new(client);
                let spawned = crate::supervisor::spawn_once(
                    "instance-mailbox",
                    "single-instance mailbox",
                    move || {
                        accept_loop(
                            first,
                            pipe_name_wide,
                            sd,
                            client,
                            accept_stop,
                            accept_shared,
                        );
                    },
                );
                let mailbox_error = spawned
                    .err()
                    .map(|error| format!("cannot start the mailbox: {error}"));
                if mailbox_error.is_some() {
                    shared.accept_exited.store(true, Ordering::Release);
                }
                let transport = PrimaryTransport {
                    stop,
                    shared: Arc::clone(&shared),
                };
                return Claim::Primary(Primary::new(shared, mailbox_error, transport));
            }
            // The name is taken: `ERROR_ACCESS_DENIED` from the first-instance
            // flag (or a descriptor that shuts us out), or `ERROR_PIPE_BUSY`.
            Err(error)
                if error.raw_os_error().is_some_and(|code| {
                    code as u32 == ERROR_ACCESS_DENIED || code as u32 == ERROR_PIPE_BUSY
                }) =>
            {
                match connect_expecting(&pipe_name, HELLO_TIMEOUT, &own) {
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

/// Holds `listening`, an instance of the pipe, from start to stop: it is handed
/// to a handler only after its successor exists, so the name is never free.
fn accept_loop(
    mut listening: OwnedHandle,
    name_wide: Vec<u16>,
    sd: UserOnlySecurityDescriptor,
    client: Arc<Principal>,
    stop: Arc<OwnedHandle>,
    shared: Arc<Shared>,
) {
    let pool = HandlerPool::new(shared.clone());
    let _exited = std::mem::DropGuard::new((shared.clone(), pool.clone()), |(shared, pool)| {
        pool.close();
        shared.accept_exited.store(true, Ordering::Release);
    });

    while !shared.closing.load(Ordering::Acquire) {
        let pipe = listening.0;
        // SAFETY: `pipe` is a server instance opened for overlapped use.
        let connected = overlapped(pipe, None, Some(stop.0), |operation| unsafe {
            ConnectNamedPipe(pipe, operation)
        });
        if shared.closing.load(Ordering::Acquire) {
            break;
        }
        shared.accept_wakes.fetch_add(1, Ordering::Relaxed);
        let connected = match connected {
            Ok(_) => true,
            // The client connected before the call.
            Err(error) => error
                .raw_os_error()
                .is_some_and(|code| code as u32 == ERROR_PIPE_CONNECTED),
        };
        let next = connected
            .then(|| create_pipe_instance(&name_wide, &sd, false))
            .transpose();
        let next = match next {
            Ok(Some(next)) => next,
            failed => {
                if let Err(error) = failed {
                    log::warn!(target: "desktop", "instance mailbox pipe create failed: {error}");
                }
                // Keep this instance, and with it the name.
                // SAFETY: a live server instance.
                unsafe {
                    DisconnectNamedPipe(pipe);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        let accepted = std::mem::replace(&mut listening, next);

        if shared.active.fetch_add(1, Ordering::AcqRel) >= HandlerPool::MAX_WORKERS {
            shared.active.fetch_sub(1, Ordering::AcqRel);
            // SAFETY: turning away a connection past the handler limit.
            unsafe {
                DisconnectNamedPipe(accepted.0);
            }
            continue;
        }

        let stream = PipeStream::new(accepted, Some(Arc::clone(&client)));
        let slot = HandlerSlot(shared.clone());
        let submitted = pool.submit(Box::new(move || super::handle(stream, &slot.0)));
        if let Err(error) = submitted {
            log::warn!(target: "desktop", "instance mailbox could not answer a launch: {error}");
        }
    }
}
