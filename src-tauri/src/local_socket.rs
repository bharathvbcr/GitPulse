//! The local IPC endpoints GitPulse listens on, and the one way to bind them.
//!
//! Two endpoints live in the profile directory: the agent hook bridge
//! (`alerts::bridge`) and the single-instance mailbox (`desktop::instance`),
//! plus the persistent terminal host (`terminal::host`). All accept work from
//! any process that can reach them, so all share the same defences here:
//!
//! On Unix (domain sockets):
//! * the path must fit `sun_path`, and saying so beats a bare `ENAMETOOLONG`;
//! * the directory is `0700`, and refused if any component is a symlink;
//! * a stale socket from a killed process is replaced, but a regular file
//!   someone else put at the path is never deleted;
//! * the socket is `0600` inside that `0700` directory, without touching umask;
//! * a peer's uid is read on every connection (`getpeereid` / `SO_PEERCRED`),
//!   and a platform that cannot report it is not bound at all.
//!
//! On Windows (Named Pipes):
//! * each endpoint maps deterministically to `\\.\pipe\waylode-<sha256-hex>`;
//! * the pipe is created with `PIPE_REJECT_REMOTE_CLIENTS` and an explicit
//!   current-user-only DACL (`D:(A;;GA;;;<own-sid>)`);
//! * every accepted connection is verified via `GetNamedPipeClientProcessId`
//!   and token user SID comparison before a single byte is read, and every
//!   client verifies `GetNamedPipeServerProcessId` before trusting the server.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// What a listener/wake wait found ready.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Ready {
    /// The listener has a connection to accept.
    pub listener: bool,
    /// The wake handle was signalled: someone asked the waiter to look again.
    pub woken: bool,
}

/// Pure SID equality guard for Windows Named Pipe peer verification.
/// Fail-closed: `None` or an empty own SID is always refused.
pub fn peer_sid_allowed(peer_sid: Option<&[u8]>, own_sid: &[u8]) -> bool {
    !own_sid.is_empty() && peer_sid == Some(own_sid)
}

/// Deterministic Windows Named Pipe name for a profile-relative endpoint path.
/// Always fits well inside Windows' 256-character pipe name limit.
pub fn pipe_name_for_path(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-{hex}")
}

/// Whether `path` can be bound as a local IPC endpoint on this platform.
pub fn ipc_path_fits(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.as_os_str().len() <= max_path_bytes()
    }
    #[cfg(windows)]
    {
        let _ = path;
        true
    }
}

/// Creates `dir` (and what is missing above it) and makes it private to this
/// user, refusing it if any component is a symlink.
pub fn private_dir(dir: &Path) -> Result<(), String> {
    for ancestor in dir.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            crate::storage::hygiene::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::storage::hygiene::tree::no_symlinks(dir)?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    Ok(())
}

// ===========================================================================
// Unix domain socket implementation
// ===========================================================================

/// The longest socket path this platform can bind.
///
/// `sun_path` is a fixed array — 104 bytes on macOS, 108 on Linux — and
/// `bind` reports a path one byte too long as `ENAMETOOLONG`, which reads as a
/// filesystem problem rather than as "your home directory's name is long".
#[cfg(unix)]
pub fn max_path_bytes() -> usize {
    // SAFETY: reading the length of a field of a zeroed `sockaddr_un` is a
    // compile-time constant expressed through the libc type; nothing is
    // dereferenced.
    let probe = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    probe.sun_path.len().saturating_sub(1)
}

/// Whether [`peer_uid`] can answer on this platform at all.
#[cfg(unix)]
pub fn peer_identity_is_checkable() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))
}

/// Binds a private, non-blocking listener at `path`. `what` names the
/// endpoint in errors ("notification socket").
#[cfg(unix)]
pub fn bind_private(path: &Path, what: &str) -> Result<UnixListener, String> {
    if !peer_identity_is_checkable() {
        return Err(format!(
            "This platform cannot report a socket peer's user, so the {what} stays closed."
        ));
    }
    let limit = max_path_bytes();
    if path.as_os_str().len() > limit {
        return Err(format!(
            "The {what} path is {} bytes and this system allows {limit}: {}",
            path.as_os_str().len(),
            path.display()
        ));
    }
    let dir = path
        .parent()
        .ok_or_else(|| format!("The {what} path has no directory: {}", path.display()))?;
    private_dir(dir)?;

    // A stale socket from a killed process would make `bind` fail with
    // EADDRINUSE forever. Remove only a socket, never a regular file someone
    // else put at this path.
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "{} exists and is not a socket; the {what} stays closed.",
                    path.display()
                ));
            }
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }

    // The directory above is `0700` before the socket exists, so no other
    // user can reach the socket in the instant before it is made `0600`.
    let listener = crate::procguard::with_inheritance_lock(|| UnixListener::bind(path))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(listener)
}

/// The uid on the other end of a connected socket, or `None` when it cannot be
/// established. `None` is always a refusal.
#[cfg(unix)]
pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: `fd` is a live connected socket owned by `stream`, and both
        // out-pointers address initialised locals for the call's duration.
        let ok = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0;
        return ok.then_some(uid);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `fd` is a live connected socket; the buffer and its length
        // describe one `ucred` and are valid for the call.
        let ok = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast(),
                &mut len,
            )
        } == 0;
        return (ok && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid);
    }
    #[allow(unreachable_code)]
    {
        let _ = fd;
        None
    }
}

/// Whether the other end has closed without ever sending a byte.
#[cfg(unix)]
pub fn peer_hung_up_silently(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: `fd` is a live socket owned by `stream`, and the buffer is one
    // initialised byte that outlives the call. `MSG_PEEK` leaves the queue as
    // it was; `MSG_DONTWAIT` makes this call non-blocking on its own.
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            std::ptr::addr_of_mut!(byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    match read {
        0 => true,
        n if n > 0 => false,
        _ => matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECONNRESET | libc::ECONNABORTED | libc::EPIPE | libc::ENOTCONN)
        ),
    }
}

/// Waits for a listener to have a connection ready, or for the timeout.
#[cfg(unix)]
pub fn wait_readable(fd: RawFd, timeout: Duration) -> bool {
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one initialised `pollfd` describing a descriptor this thread
    // owns for the duration of the call.
    unsafe { libc::poll(&mut descriptor, 1, millis) > 0 }
}

/// Blocks, with no timeout, until `fd` is readable or `wake` is.
#[cfg(unix)]
pub fn wait_readable_or_woken(fd: RawFd, wake: RawFd) -> Ready {
    wait_readable_or_woken_within(fd, wake, None)
}

/// [`wait_readable_or_woken`] that also returns, with nothing ready, once
/// `timeout` has passed. `None` waits indefinitely.
#[cfg(unix)]
pub fn wait_readable_or_woken_within(fd: RawFd, wake: RawFd, timeout: Option<Duration>) -> Ready {
    let millis = timeout.map_or(-1, |t| {
        // Rounded up, so the wait never ends before the time asked for.
        i32::try_from(t.as_millis() + u128::from(t.subsec_nanos() % 1_000_000 != 0))
            .unwrap_or(i32::MAX)
    });
    let mut descriptors = [
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: two initialised `pollfd`s describing descriptors this thread
    // holds open for the duration of the call; -1 waits indefinitely.
    let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), 2, millis) };
    if ready <= 0 {
        return Ready::default();
    }
    let any = libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
    Ready {
        listener: descriptors[0].revents & any != 0,
        woken: descriptors[1].revents & any != 0,
    }
}

/// The two ends of a wake pipe (Unix) or manual-reset Event (Windows).
#[cfg(unix)]
pub(crate) struct Wake {
    reader: OwnedFd,
    writer: OwnedFd,
}

#[cfg(unix)]
impl Wake {
    /// Fails if the pipe cannot be made.
    pub(crate) fn new() -> std::io::Result<Self> {
        let (reader, writer) = crate::procguard::wake_pipe()?;
        Ok(Self { reader, writer })
    }

    /// The descriptor to hand to [`wait_readable_or_woken`].
    pub(crate) fn reader_fd(&self) -> RawFd {
        self.reader.as_raw_fd()
    }

    /// Makes the reader readable. Never blocks.
    pub(crate) fn notify(&self) {
        let byte = 1u8;
        // SAFETY: one byte from a live local to a descriptor `self` keeps open.
        unsafe { libc::write(self.writer.as_raw_fd(), std::ptr::addr_of!(byte).cast(), 1) };
    }

    /// Empties the pipe so the next wait blocks again.
    pub(crate) fn drain(&self) {
        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: reads into a live local buffer from a non-blocking descriptor.
            let read = unsafe {
                libc::read(
                    self.reader.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if read < buffer.len() as isize {
                return;
            }
        }
    }
}

/// Cross-platform private local IPC listener (Unix socket on Unix, Named Pipe on Windows).
#[cfg(unix)]
pub struct LocalListener(UnixListener);

#[cfg(unix)]
impl LocalListener {
    pub fn accept(&self) -> std::io::Result<LocalStream> {
        let (stream, _) = crate::procguard::with_inheritance_lock(|| self.0.accept())?;
        Ok(LocalStream(stream))
    }

    pub(crate) fn wait_or_wake(&self, wake: &Wake, timeout: Option<Duration>) -> Ready {
        wait_readable_or_woken_within(self.0.as_raw_fd(), wake.reader_fd(), timeout)
    }

    pub fn as_unix(&self) -> &UnixListener {
        &self.0
    }
}

/// Cross-platform private local IPC stream.
#[cfg(unix)]
pub struct LocalStream(UnixStream);

#[cfg(unix)]
impl LocalStream {
    pub fn from_unix(stream: UnixStream) -> Self {
        Self(stream)
    }

    pub fn as_unix(&self) -> &UnixStream {
        &self.0
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.0.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.0.set_write_timeout(timeout)
    }

    pub fn try_clone(&self) -> std::io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        self.0.shutdown(how)
    }

    pub fn peer_hung_up_silently(&self) -> bool {
        peer_hung_up_silently(&self.0)
    }

    /// Verifies that the peer on the other end of this stream belongs to this user.
    pub fn verify_same_user(&self) -> Result<(), String> {
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        let own_uid = unsafe { libc::getuid() };
        self.verify_uid(own_uid)
    }

    /// Verifies that the peer on the other end of this stream belongs to `expected_uid`.
    pub fn verify_uid(&self, expected_uid: u32) -> Result<(), String> {
        let peer = peer_uid(&self.0);
        if peer == Some(expected_uid) {
            Ok(())
        } else {
            Err(format!("connection from uid {peer:?}, not this user"))
        }
    }

    #[cfg(test)]
    pub fn connect(path: impl AsRef<Path>) -> std::io::Result<Self> {
        UnixStream::connect(path).map(Self)
    }

    #[cfg(test)]
    pub fn pair() -> std::io::Result<(Self, Self)> {
        let (a, b) = UnixStream::pair()?;
        Ok((Self(a), Self(b)))
    }
}

#[cfg(unix)]
impl std::os::fd::AsRawFd for LocalStream {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0.as_raw_fd()
    }
}

#[cfg(unix)]
impl Read for LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(unix)]
impl Read for &LocalStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&self.0).read(buf)
    }
}

#[cfg(unix)]
impl Write for LocalStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[cfg(unix)]
impl Write for &LocalStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&self.0).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&self.0).flush()
    }
}

#[cfg(unix)]
pub fn bind_private_ipc(path: &Path, what: &str) -> Result<LocalListener, String> {
    bind_private(path, what).map(LocalListener)
}

#[cfg(unix)]
pub fn connect_private_ipc(path: &Path) -> std::io::Result<LocalStream> {
    let stream = LocalStream(UnixStream::connect(path)?);
    if let Err(why) = stream.verify_same_user() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            why,
        ));
    }
    Ok(stream)
}

// ===========================================================================
// Windows Named Pipe implementation (DACL + GetNamedPipeClientProcessId SID)
// ===========================================================================

#[cfg(windows)]
mod win_ipc {
    use super::{peer_sid_allowed, pipe_name_for_path, private_dir, Ready};
    use std::ffi::OsStr;
    use std::io::{self, ErrorKind, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, DuplicateHandle, GetLastError, LocalFree, DUPLICATE_SAME_ACCESS,
        ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetLengthSid, GetTokenInformation, IsValidSid, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId, PeekNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, ResetEvent, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn token_user_sid(token: HANDLE) -> Option<Vec<u8>> {
        let mut needed: u32 = 0;
        // SAFETY: probing required buffer size for `TokenUser`.
        unsafe {
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: `buf` is at least `needed` bytes and valid for write.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: `TokenUser` fills `TOKEN_USER` at the start of `buf`.
        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        let sid = user.User.Sid;
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return None;
        }
        let len = unsafe { GetLengthSid(sid) } as usize;
        if len == 0 {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) };
        Some(slice.to_vec())
    }

    fn current_user_sid() -> Result<Vec<u8>, String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that needs no close.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 {
            return Err(format!(
                "OpenProcessToken(current) failed: {}",
                io::Error::last_os_error()
            ));
        }
        let _guard = unsafe { OwnedHandle::from_raw_handle(token as RawHandle) };
        token_user_sid(token).ok_or_else(|| "cannot read current process user SID".into())
    }

    fn process_user_sid(pid: u32) -> Option<Vec<u8>> {
        // SAFETY: opening target process for limited query only.
        let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if proc.is_null() {
            return None;
        }
        let _proc_guard = unsafe { OwnedHandle::from_raw_handle(proc as RawHandle) };
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(proc, TOKEN_QUERY, &mut token) };
        if ok == 0 {
            return None;
        }
        let _tok_guard = unsafe { OwnedHandle::from_raw_handle(token as RawHandle) };
        token_user_sid(token)
    }

    fn current_user_dacl_sddl(own_sid: &[u8]) -> Result<Vec<u16>, String> {
        let mut sid_str_ptr: *mut u16 = null_mut();
        // SAFETY: `own_sid` is a valid binary SID returned by `GetTokenInformation`.
        let ok =
            unsafe { ConvertSidToStringSidW(own_sid.as_ptr().cast_mut().cast(), &mut sid_str_ptr) };
        if ok == 0 || sid_str_ptr.is_null() {
            return Err(format!(
                "ConvertSidToStringSidW failed: {}",
                io::Error::last_os_error()
            ));
        }
        let sid_string = unsafe {
            let mut len = 0usize;
            while *sid_str_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_str_ptr, len);
            let s = String::from_utf16_lossy(slice);
            LocalFree(sid_str_ptr.cast());
            s
        };
        // Explicit DACL granting Generic All ONLY to the current user's SID.
        Ok(to_wide(&format!("D:(A;;GA;;;{sid_string})")))
    }

    fn create_manual_event() -> io::Result<OwnedHandle> {
        // SAFETY: creates an unnamed manual-reset unsignalled event.
        let h = unsafe { CreateEventW(null(), 1, 0, null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) })
    }

    fn create_pipe_instance(
        pipe_name: &[u16],
        sddl: &[u16],
        first: bool,
    ) -> Result<OwnedHandle, String> {
        let mut sd = null_mut();
        // SAFETY: `sddl` is NUL-terminated UTF-16; `sd` is freed via `LocalFree` below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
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
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let open_mode = PIPE_ACCESS_DUPLEX
            | FILE_FLAG_OVERLAPPED
            | if first {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: `pipe_name` is NUL-terminated UTF-16; `sa` is valid for the call.
        let handle = unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                open_mode,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                &sa,
            )
        };
        let err = io::Error::last_os_error();
        unsafe {
            LocalFree(sd);
        }
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(format!("CreateNamedPipeW failed: {err}"));
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }

    fn arm_connect(pipe: HANDLE, event: HANDLE) -> io::Result<(Box<OVERLAPPED>, bool)> {
        unsafe {
            ResetEvent(event);
        }
        let mut ov = Box::new(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        ov.hEvent = event;
        // SAFETY: `ov` is heap-allocated and stays pinned until `GetOverlappedResult` or `CancelIoEx`.
        let rc = unsafe { ConnectNamedPipe(pipe, ov.as_mut()) };
        if rc != 0 {
            unsafe {
                SetEvent(event);
            }
            return Ok((ov, true));
        }
        let err = unsafe { GetLastError() };
        match err {
            ERROR_IO_PENDING => Ok((ov, false)),
            ERROR_PIPE_CONNECTED => {
                unsafe {
                    SetEvent(event);
                }
                Ok((ov, true))
            }
            _ => Err(io::Error::from_raw_os_error(err as i32)),
        }
    }

    pub(crate) struct Wake {
        event: OwnedHandle,
    }

    impl Wake {
        pub(crate) fn new() -> io::Result<Self> {
            Ok(Self {
                event: create_manual_event()?,
            })
        }

        pub(crate) fn notify(&self) {
            unsafe {
                SetEvent(self.event.as_raw_handle() as HANDLE);
            }
        }

        pub(crate) fn drain(&self) {
            unsafe {
                ResetEvent(self.event.as_raw_handle() as HANDLE);
            }
        }

        fn raw_handle(&self) -> HANDLE {
            self.event.as_raw_handle() as HANDLE
        }
    }

    struct PendingConnect {
        pipe: Option<OwnedHandle>,
        event: OwnedHandle,
        ov: Box<OVERLAPPED>,
        connected: bool,
    }

    // SAFETY: Windows `HANDLE`s and kernel `OVERLAPPED` buffers are safe to send across threads
    // when synchronized by `Mutex`.
    unsafe impl Send for PendingConnect {}

    impl Drop for PendingConnect {
        fn drop(&mut self) {
            if !self.connected {
                if let Some(ref pipe) = self.pipe {
                    unsafe {
                        CancelIoEx(pipe.as_raw_handle() as HANDLE, self.ov.as_mut());
                        let mut transferred = 0u32;
                        GetOverlappedResult(
                            pipe.as_raw_handle() as HANDLE,
                            self.ov.as_ref(),
                            &mut transferred,
                            1,
                        );
                    }
                }
            }
        }
    }

    pub struct LocalListener {
        pipe_name: Vec<u16>,
        sddl: Vec<u16>,
        own_sid: Vec<u8>,
        pending: Mutex<PendingConnect>,
    }

    impl LocalListener {
        pub fn bind(path: &Path, what: &str) -> Result<Self, String> {
            if let Some(dir) = path.parent() {
                private_dir(dir)?;
            }
            let own_sid = current_user_sid()?;
            let sddl = current_user_dacl_sddl(&own_sid)?;
            let pipe_name = to_wide(&pipe_name_for_path(path));
            let pipe = create_pipe_instance(&pipe_name, &sddl, true)
                .map_err(|e| format!("cannot bind {what}: {e}"))?;
            let event = create_manual_event()
                .map_err(|e| format!("cannot create event for {what}: {e}"))?;
            let (ov, connected) = arm_connect(
                pipe.as_raw_handle() as HANDLE,
                event.as_raw_handle() as HANDLE,
            )
            .map_err(|e| format!("cannot listen on {what}: {e}"))?;
            Ok(Self {
                pipe_name,
                sddl,
                own_sid,
                pending: Mutex::new(PendingConnect {
                    pipe: Some(pipe),
                    event,
                    ov,
                    connected,
                }),
            })
        }

        pub(crate) fn wait_or_wake(&self, wake: &Wake, timeout: Option<Duration>) -> Ready {
            let (connect_event, already) = {
                let guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                (guard.event.as_raw_handle() as HANDLE, guard.connected)
            };
            if already {
                return Ready {
                    listener: true,
                    woken: false,
                };
            }
            let handles = [connect_event, wake.raw_handle()];
            let ms = timeout.map_or(INFINITE, |t| {
                u32::try_from(t.as_millis()).unwrap_or(u32::MAX - 1)
            });
            // SAFETY: both handles remain live while `self` and `wake` are borrowed.
            let rc = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
            if rc == WAIT_OBJECT_0 {
                Ready {
                    listener: true,
                    woken: false,
                }
            } else if rc == WAIT_OBJECT_0 + 1 {
                Ready {
                    listener: false,
                    woken: true,
                }
            } else {
                Ready::default()
            }
        }

        pub fn accept(&self) -> io::Result<LocalStream> {
            let connected_pipe = {
                let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.connected {
                    let pipe_raw = guard
                        .pipe
                        .as_ref()
                        .ok_or_else(|| io::Error::other("pending pipe missing"))?
                        .as_raw_handle() as HANDLE;
                    let mut transferred = 0u32;
                    let ok = unsafe {
                        GetOverlappedResult(pipe_raw, guard.ov.as_ref(), &mut transferred, 0)
                    };
                    if ok == 0 {
                        let err = unsafe { GetLastError() };
                        if err == ERROR_IO_INCOMPLETE || err == ERROR_IO_PENDING {
                            return Err(io::Error::from(ErrorKind::WouldBlock));
                        }
                        return Err(io::Error::from_raw_os_error(err as i32));
                    }
                    guard.connected = true;
                }
                let next_pipe = create_pipe_instance(&self.pipe_name, &self.sddl, false)
                    .map_err(io::Error::other)?;
                let next_event = create_manual_event()?;
                let (next_ov, next_connected) = arm_connect(
                    next_pipe.as_raw_handle() as HANDLE,
                    next_event.as_raw_handle() as HANDLE,
                )?;
                let mut old = std::mem::replace(
                    &mut *guard,
                    PendingConnect {
                        pipe: Some(next_pipe),
                        event: next_event,
                        ov: next_ov,
                        connected: next_connected,
                    },
                );
                // `old.connected` is true, so `PendingConnect::drop` will not cancel I/O.
                old.pipe
                    .take()
                    .ok_or_else(|| io::Error::other("connected pipe missing"))?
            };

            // Verify client identity BEFORE reading a single byte.
            let mut client_pid: u32 = 0;
            let got_pid = unsafe {
                GetNamedPipeClientProcessId(
                    connected_pipe.as_raw_handle() as HANDLE,
                    &mut client_pid,
                )
            };
            let client_sid = (got_pid != 0)
                .then(|| process_user_sid(client_pid))
                .flatten();
            if !peer_sid_allowed(client_sid.as_deref(), &self.own_sid) {
                unsafe {
                    DisconnectNamedPipe(connected_pipe.as_raw_handle() as HANDLE);
                }
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!("refused named pipe client pid {client_pid}: token SID mismatch"),
                ));
            }
            Ok(LocalStream::new(connected_pipe, self.own_sid.clone()))
        }
    }

    pub struct LocalStream {
        handle: OwnedHandle,
        own_sid: Vec<u8>,
        read_timeout: Mutex<Option<Duration>>,
        write_timeout: Mutex<Option<Duration>>,
    }

    impl LocalStream {
        fn new(handle: OwnedHandle, own_sid: Vec<u8>) -> Self {
            Self {
                handle,
                own_sid,
                read_timeout: Mutex::new(None),
                write_timeout: Mutex::new(None),
            }
        }

        pub fn connect(path: &Path) -> io::Result<Self> {
            let own_sid = current_user_sid().map_err(io::Error::other)?;
            let pipe_name = to_wide(&pipe_name_for_path(path));
            // SAFETY: `pipe_name` is NUL-terminated UTF-16; `SECURITY_IDENTIFICATION` prevents
            // the server from impersonating the client beyond identification.
            let handle = unsafe {
                CreateFileW(
                    pipe_name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let owned = unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) };
            let mut server_pid: u32 = 0;
            let got_pid = unsafe {
                GetNamedPipeServerProcessId(owned.as_raw_handle() as HANDLE, &mut server_pid)
            };
            let server_sid = (got_pid != 0)
                .then(|| process_user_sid(server_pid))
                .flatten();
            if !peer_sid_allowed(server_sid.as_deref(), &own_sid) {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!("refused named pipe server pid {server_pid}: token SID mismatch"),
                ));
            }
            Ok(Self::new(owned, own_sid))
        }

        pub fn set_nonblocking(&self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            *self.read_timeout.lock().unwrap_or_else(|e| e.into_inner()) = timeout;
            Ok(())
        }

        pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            *self.write_timeout.lock().unwrap_or_else(|e| e.into_inner()) = timeout;
            Ok(())
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            let mut dup: HANDLE = null_mut();
            let proc = unsafe { GetCurrentProcess() };
            let ok = unsafe {
                DuplicateHandle(
                    proc,
                    self.handle.as_raw_handle() as HANDLE,
                    proc,
                    &mut dup,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let cloned = Self::new(
                unsafe { OwnedHandle::from_raw_handle(dup as RawHandle) },
                self.own_sid.clone(),
            );
            *cloned
                .read_timeout
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                *self.read_timeout.lock().unwrap_or_else(|e| e.into_inner());
            *cloned
                .write_timeout
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                *self.write_timeout.lock().unwrap_or_else(|e| e.into_inner());
            Ok(cloned)
        }

        pub fn shutdown(&self, _how: std::net::Shutdown) -> io::Result<()> {
            // Cancel any pending overlapped reads/writes on this pipe handle so
            // blocked reader/writer threads wake immediately.
            unsafe {
                CancelIoEx(self.handle.as_raw_handle() as HANDLE, null_mut());
            }
            Ok(())
        }

        pub fn peer_hung_up_silently(&self) -> bool {
            let mut avail: u32 = 0;
            let ok = unsafe {
                PeekNamedPipe(
                    self.handle.as_raw_handle() as HANDLE,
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
                unsafe { GetLastError() },
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
            )
        }

        pub fn verify_same_user(&self) -> Result<(), String> {
            let mut pid: u32 = 0;
            let handle = self.handle.as_raw_handle() as HANDLE;
            let ok = unsafe { GetNamedPipeClientProcessId(handle, &mut pid) };
            let sid = (ok != 0).then(|| process_user_sid(pid)).flatten();
            if peer_sid_allowed(sid.as_deref(), &self.own_sid) {
                Ok(())
            } else {
                Err(format!("named pipe peer pid {pid} SID mismatch"))
            }
        }

        fn wait_overlapped(
            &self,
            ov: &mut OVERLAPPED,
            event: HANDLE,
            timeout: Option<Duration>,
        ) -> io::Result<usize> {
            let ms = timeout.map_or(INFINITE, |t| {
                u32::try_from(t.as_millis()).unwrap_or(u32::MAX - 1)
            });
            let wait = unsafe { WaitForSingleObject(event, ms) };
            if wait == WAIT_TIMEOUT {
                unsafe {
                    CancelIoEx(self.handle.as_raw_handle() as HANDLE, ov);
                    let mut transferred = 0u32;
                    GetOverlappedResult(
                        self.handle.as_raw_handle() as HANDLE,
                        ov,
                        &mut transferred,
                        1,
                    );
                }
                return Err(io::Error::from(ErrorKind::TimedOut));
            }
            if wait != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            let mut transferred = 0u32;
            let ok = unsafe {
                GetOverlappedResult(
                    self.handle.as_raw_handle() as HANDLE,
                    ov,
                    &mut transferred,
                    0,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(transferred as usize)
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let event = create_manual_event()?;
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = event.as_raw_handle() as HANDLE;
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw_handle() as HANDLE,
                    buf.as_mut_ptr(),
                    to_read,
                    &mut read,
                    &mut ov,
                )
            };
            if ok != 0 {
                return Ok(read as usize);
            }
            let err = unsafe { GetLastError() };
            match err {
                ERROR_IO_PENDING => {
                    let timeout = *self.read_timeout.lock().unwrap_or_else(|e| e.into_inner());
                    match self.wait_overlapped(&mut ov, event.as_raw_handle() as HANDLE, timeout) {
                        Ok(n) => Ok(n),
                        Err(e)
                            if matches!(
                                e.raw_os_error().map(|c| c as u32),
                                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                            ) =>
                        {
                            Ok(0)
                        }
                        Err(e) => Err(e),
                    }
                }
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED => Ok(0),
                _ => Err(io::Error::from_raw_os_error(err as i32)),
            }
        }
    }

    impl Read for &LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let event = create_manual_event()?;
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = event.as_raw_handle() as HANDLE;
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw_handle() as HANDLE,
                    buf.as_mut_ptr(),
                    to_read,
                    &mut read,
                    &mut ov,
                )
            };
            if ok != 0 {
                return Ok(read as usize);
            }
            let err = unsafe { GetLastError() };
            match err {
                ERROR_IO_PENDING => {
                    let timeout = *self.read_timeout.lock().unwrap_or_else(|e| e.into_inner());
                    match self.wait_overlapped(&mut ov, event.as_raw_handle() as HANDLE, timeout) {
                        Ok(n) => Ok(n),
                        Err(e)
                            if matches!(
                                e.raw_os_error().map(|c| c as u32),
                                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                            ) =>
                        {
                            Ok(0)
                        }
                        Err(e) => Err(e),
                    }
                }
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED => Ok(0),
                _ => Err(io::Error::from_raw_os_error(err as i32)),
            }
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&*self).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            (&*self).flush()
        }
    }

    impl Write for &LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let event = create_manual_event()?;
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = event.as_raw_handle() as HANDLE;
            let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.handle.as_raw_handle() as HANDLE,
                    buf.as_ptr(),
                    to_write,
                    &mut written,
                    &mut ov,
                )
            };
            if ok != 0 {
                return Ok(written as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                let timeout = *self.write_timeout.lock().unwrap_or_else(|e| e.into_inner());
                return self.wait_overlapped(&mut ov, event.as_raw_handle() as HANDLE, timeout);
            }
            Err(io::Error::from_raw_os_error(err as i32))
        }

        fn flush(&mut self) -> io::Result<()> {
            let ok = unsafe { FlushFileBuffers(self.handle.as_raw_handle() as HANDLE) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if !matches!(err, ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
            }
            Ok(())
        }
    }

    pub fn bind_private_ipc(path: &Path, what: &str) -> Result<LocalListener, String> {
        LocalListener::bind(path, what)
    }

    pub fn connect_private_ipc(path: &Path) -> io::Result<LocalStream> {
        LocalStream::connect(path)
    }
}

#[cfg(windows)]
pub(crate) use win_ipc::Wake;
#[cfg(windows)]
pub use win_ipc::{bind_private_ipc, connect_private_ipc, LocalListener, LocalStream};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_sid_allowed_fails_closed_on_missing_empty_or_mismatched_sid() {
        let own = [1u8, 2, 3, 4];
        assert!(peer_sid_allowed(Some(&own), &own));
        assert!(!peer_sid_allowed(None, &own));
        assert!(!peer_sid_allowed(Some(&[1u8, 2, 3, 5]), &own));
        assert!(!peer_sid_allowed(Some(&[]), &[]));
    }

    #[test]
    fn pipe_name_for_path_is_deterministic_and_within_windows_limit() {
        let a = pipe_name_for_path(Path::new(
            r"C:\Users\Alice\AppData\Roaming\Waylode\instance.sock",
        ));
        let b = pipe_name_for_path(Path::new(
            "c:/users/alice/appdata/roaming/waylode/instance.sock",
        ));
        assert_eq!(a, b);
        assert!(a.starts_with(r"\\.\pipe\waylode-"));
        assert!(a.len() < 64);
    }

    #[cfg(unix)]
    #[test]
    fn a_wait_ends_when_either_descriptor_is_readable_and_says_which() {
        use std::io::Write;
        let (wake_reader, mut wake_writer) = UnixStream::pair().unwrap();
        let (listener_side, mut peer) = UnixStream::pair().unwrap();
        let fds = (listener_side.as_raw_fd(), wake_reader.as_raw_fd());
        wake_writer.write_all(b"w").unwrap();
        assert_eq!(
            wait_readable_or_woken(fds.0, fds.1),
            Ready {
                listener: false,
                woken: true
            }
        );
        peer.write_all(b"x").unwrap();
        assert_eq!(
            wait_readable_or_woken(fds.0, fds.1),
            Ready {
                listener: true,
                woken: true
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_wait_with_nothing_ready_blocks_until_it_is_woken() {
        use std::io::Write;
        let (wake_reader, mut wake_writer) = UnixStream::pair().unwrap();
        let (listener_side, _peer) = UnixStream::pair().unwrap();
        let fds = (listener_side.as_raw_fd(), wake_reader.as_raw_fd());
        let waiter = std::thread::spawn(move || {
            let _keep = (&listener_side, &wake_reader);
            let started = std::time::Instant::now();
            (wait_readable_or_woken(fds.0, fds.1), started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(300));
        wake_writer.write_all(b"w").unwrap();
        let (ready, waited) = waiter.join().unwrap();
        assert!(ready.woken && !ready.listener, "{ready:?}");
        assert!(
            waited >= Duration::from_millis(250),
            "returned after {waited:?} with nothing ready"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_peer_is_hung_up_silently_only_when_it_left_without_sending() {
        use std::io::{Read, Write};
        let (server, mut client) = UnixStream::pair().unwrap();
        assert!(!peer_hung_up_silently(&server), "a live, silent peer");
        client.write_all(b"x").unwrap();
        drop(client);
        assert!(!peer_hung_up_silently(&server), "a peer that sent a byte");
        let mut server = server;
        let mut byte = [0u8; 1];
        server.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x", "the peek consumed the byte");
        assert!(peer_hung_up_silently(&server), "a peer that left");
        let (server, client) = UnixStream::pair().unwrap();
        drop(client);
        assert!(peer_hung_up_silently(&server), "a peer that never wrote");
        let (server, _client) = UnixStream::pair().unwrap();
        server.set_nonblocking(false).unwrap();
        assert!(!peer_hung_up_silently(&server));
    }

    #[cfg(unix)]
    #[test]
    fn binding_leaves_other_threads_file_modes_alone() {
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        let made = root.join("made");
        std::fs::create_dir(&made).unwrap();
        let expected = std::fs::metadata(&made).unwrap().permissions().mode() & 0o777;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let maker = {
            let (stop, made) = (stop.clone(), made.clone());
            std::thread::spawn(move || {
                let mut wrong = Vec::new();
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let dir = made.join(n.to_string());
                    std::fs::create_dir(&dir).unwrap();
                    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
                    if mode != expected {
                        wrong.push(mode);
                    }
                    n += 1;
                }
                (n, wrong)
            })
        };
        let sockets = root.join("s");
        for n in 0..300 {
            let path = sockets.join(format!("{n}.sock"));
            drop(bind_private(&path, "test socket").unwrap());
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "socket {n} is not private");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (made_count, wrong) = maker.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            made_count > 0,
            "fixture: no directories were made alongside the binds"
        );
        assert!(
            wrong.is_empty(),
            "{} of {made_count} directories got another mode: {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(5)]
        );
        assert_eq!(
            std::fs::metadata(&sockets)
                .map(|m| m.permissions().mode() & 0o777)
                .ok(),
            None,
            "fixture cleaned up"
        );
    }

    #[cfg(unix)]
    #[test]
    fn notifying_a_full_pipe_never_blocks_and_one_drain_leaves_it_quiet() {
        let wake = Wake::new().unwrap();
        let started = std::time::Instant::now();
        for _ in 0..100_000 {
            wake.notify();
        }
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(5)),
            "100k notifies took {:?}",
            started.elapsed()
        );
        let (listener_side, _peer) = UnixStream::pair().unwrap();
        let ready = wait_readable_or_woken(listener_side.as_raw_fd(), wake.reader_fd());
        assert!(ready.woken && !ready.listener, "{ready:?}");
        wake.drain();
        let reader = wake.reader_fd();
        let fd = listener_side.as_raw_fd();
        let waiter = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            (wait_readable_or_woken(fd, reader), started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(200));
        wake.notify();
        let (ready, waited) = waiter.join().unwrap();
        assert!(ready.woken, "{ready:?}");
        assert!(
            waited >= Duration::from_millis(150),
            "a drained pipe still read as readable ({waited:?})"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_writer_dropped_under_a_poller_reads_as_woken_forever() {
        let Wake { reader, writer } = Wake::new().unwrap();
        drop(writer);
        let (listener_side, _peer) = UnixStream::pair().unwrap();
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let ready = wait_readable_or_woken(listener_side.as_raw_fd(), reader.as_raw_fd());
            assert!(ready.woken, "{ready:?}");
            assert!(
                started.elapsed()
                    < crate::test_support::coverage_relaxed(Duration::from_millis(100))
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_listener_descriptor_is_reported_not_swallowed() {
        let wake = Wake::new().unwrap();
        let fd: RawFd = 900_000;
        let ready = wait_readable_or_woken(fd, wake.reader_fd());
        assert!(
            ready.listener,
            "POLLNVAL on the listener was swallowed: {ready:?}"
        );
    }
}
