//! Cross-platform IPC transport for `waylode-ptyd`.
//!
//! On Unix, the host listens on a private `0600` Unix domain socket inside a
//! `0700` directory and verifies every peer's UID before accepting it.
//! On Windows, the host listens on an overlapped Named Pipe (`\\.\pipe\...`)
//! protected by a security descriptor whose DACL grants access only to the
//! current user's SID and rejects remote clients (`PIPE_REJECT_REMOTE_CLIENTS`),
//! paired with a private marker file in the host directory so protocol
//! discovery works identically across platforms.

use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// What [`HostListener::wait_or_woken`] found ready.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WaitReady {
    /// The listener has a connection ready to accept.
    pub listener: bool,
    /// The wake handle was signalled.
    pub woken: bool,
}

/// Outcome of [`HostListener::accept_verified`].
pub enum AcceptResult<S> {
    /// A verified same-user connection was accepted.
    Accepted(S),
    /// A connection from another user was refused and closed.
    RefusedPeer,
    /// No connection was immediately available.
    WouldBlock,
}

/// Cross-platform full-duplex IPC stream between the app and `waylode-ptyd`.
pub trait HostStream: Read + Write + Send + 'static {
    /// Clones the underlying OS handle/descriptor so reader, writer, and
    /// shutdown control can operate concurrently without blocking each other.
    fn try_clone_stream(&self) -> io::Result<Self>
    where
        Self: Sized;

    /// Shuts down both directions, waking any blocked reader or writer.
    fn shutdown_both(&self) -> io::Result<()>;

    /// Sets the per-read timeout (`None` disables the timeout).
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;

    /// Sets the per-write timeout (`None` disables the timeout).
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;

    /// Configures a freshly accepted server-side stream (blocking mode, write
    /// deadline, and socket buffer tuning where supported).
    fn prepare_for_server(&self, write_deadline: Duration) -> io::Result<()>;

    /// Non-blocking check for whether the peer has closed without unread data.
    fn peer_hung_up_silently(&self) -> bool;
}

/// Cross-platform IPC listener for `waylode-ptyd`.
pub trait HostListener: Send + 'static {
    type Stream: HostStream;

    /// Waits until a connection is ready, `wake` is notified, or `timeout`
    /// elapses (`None` waits indefinitely).
    fn wait_or_woken(&self, wake: &HostWake, timeout: Option<Duration>) -> WaitReady;

    /// Accepts one connection and verifies peer identity before returning it.
    fn accept_verified(&self) -> io::Result<AcceptResult<Self::Stream>>;

    /// Accepts the next verified connection, blocking until one arrives.
    fn accept_blocking(&self) -> io::Result<Self::Stream> {
        let wake = HostWake::new().map_err(io::Error::other)?;
        loop {
            if self.wait_or_woken(&wake, None).listener {
                if let AcceptResult::Accepted(stream) = self.accept_verified()? {
                    return Ok(stream);
                }
            }
        }
    }

    /// Waits up to `timeout` for a verified connection.
    fn accept_timeout(&self, timeout: Duration) -> io::Result<Option<Self::Stream>> {
        let wake = HostWake::new().map_err(io::Error::other)?;
        if self.wait_or_woken(&wake, Some(timeout)).listener {
            if let AcceptResult::Accepted(stream) = self.accept_verified()? {
                return Ok(Some(stream));
            }
        }
        Ok(None)
    }
}

/// Cross-platform IPC transport factory.
pub trait HostTransport {
    type Stream: HostStream;
    type Listener: HostListener<Stream = Self::Stream>;

    /// Binds a private listener for `path`. `what` describes the endpoint in
    /// error messages.
    fn bind(path: &Path, what: &str) -> Result<Self::Listener, String>;

    /// Connects to an existing host endpoint for `path`.
    fn connect(path: &Path) -> io::Result<Self::Stream>;

    /// Connects to an existing host endpoint for `path`, bounding any internal
    /// wait to `deadline`.
    fn connect_until(path: &Path, deadline: Instant) -> io::Result<Self::Stream> {
        let _ = deadline;
        Self::connect(path)
    }

    /// Removes any on-disk endpoint artifact when the host exits.
    fn cleanup(path: &Path);

    /// Returns whether an endpoint artifact exists on disk.
    fn endpoint_exists(path: &Path) -> bool;

    /// Creates a connected in-memory/local stream pair for unit tests.
    #[cfg(test)]
    fn pair() -> io::Result<(Self::Stream, Self::Stream)>;
}

/// Creates `dir` and restricts it to the current user, refusing symlinks.
pub fn private_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        crate::local_socket::private_dir(dir)
    }
    #[cfg(windows)]
    {
        for ancestor in dir.ancestors() {
            if ancestor.try_exists().map_err(|e| e.to_string())? {
                crate::storage::hygiene::tree::no_symlinks(ancestor)?;
                break;
            }
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::storage::hygiene::tree::no_symlinks(dir)?;
        crate::win_private::sys::make_private(dir).map_err(|e| format!("{}: {e}", dir.display()))
    }
}

/// Derives a deterministic, bounded Windows Named Pipe name from `path`.
///
/// The canonicalized parent directory and file name are hashed with SHA-256 so
/// deeply nested paths never exceed Windows' 256-character pipe name limit and
/// independent test directories never collide.
pub fn pipe_name_for_path(path: &Path) -> String {
    let mut hasher = Sha256::new();
    let canonical = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .map(|parent| match path.file_name() {
            Some(name) => parent.join(name),
            None => parent,
        })
        .unwrap_or_else(|| path.to_path_buf());
    let text = canonical.to_string_lossy();
    // Windows paths are case-insensitive; normalize to lowercase ASCII so two
    // differently cased spellings of the same directory hit the same pipe.
    hasher.update(text.to_ascii_lowercase().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-ptyd-{hex}")
}

/// Builds a DWORD-aligned Windows DACL granting `FILE_ALL_ACCESS` solely to
/// `user_sid` (no inheritance flags, no other SIDs).
#[cfg(any(windows, test))]
pub(crate) fn user_only_pipe_acl(user_sid: &[u8]) -> Vec<u32> {
    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
    let ace_size = 8 + user_sid.len();
    let mut bytes = Vec::with_capacity(8 + ace_size);
    // ACL_REVISION = 2, Sbz1 = 0, AclSize (filled below), AceCount = 1, Sbz2 = 0.
    bytes.extend_from_slice(&[2u8, 0, 0, 0, 1, 0, 0, 0]);
    // ACCESS_ALLOWED_ACE_TYPE = 0, AceFlags = 0, AceSize, AccessMask, Sid.
    bytes.extend_from_slice(&[0u8, 0]);
    bytes.extend_from_slice(&u16::try_from(ace_size).unwrap_or(u16::MAX).to_le_bytes());
    bytes.extend_from_slice(&FILE_ALL_ACCESS.to_le_bytes());
    bytes.extend_from_slice(user_sid);
    let total_size = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    bytes[2..4].copy_from_slice(&total_size.to_le_bytes());
    bytes
        .chunks(4)
        .map(|word| {
            let mut padded = [0u8; 4];
            padded[..word.len()].copy_from_slice(word);
            u32::from_le_bytes(padded)
        })
        .collect()
}

// ============================================================================
// Unix implementation (Unix domain sockets)
// ============================================================================

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    /// Socket send buffer asked for: a few output messages, so a burst does not
    /// make the reader wait on the app's read loop for each one.
    const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;

    pub struct HostWake {
        inner: crate::local_socket::Wake,
    }

    impl HostWake {
        pub fn new() -> Result<Self, String> {
            Ok(Self {
                inner: crate::local_socket::Wake::new().map_err(|e| e.to_string())?,
            })
        }

        pub fn notify(&self) {
            self.inner.notify();
        }

        pub fn drain(&self) {
            self.inner.drain();
        }
    }

    pub struct UnixIpcStream(UnixStream);

    impl UnixIpcStream {
        pub fn into_inner(self) -> UnixStream {
            self.0
        }
    }

    impl From<UnixStream> for UnixIpcStream {
        fn from(stream: UnixStream) -> Self {
            Self(stream)
        }
    }

    impl Read for UnixIpcStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Read for &UnixIpcStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&self.0).read(buf)
        }
    }

    impl Write for UnixIpcStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl HostStream for UnixIpcStream {
        fn try_clone_stream(&self) -> io::Result<Self> {
            self.0.try_clone().map(Self)
        }

        fn shutdown_both(&self) -> io::Result<()> {
            self.0.shutdown(std::net::Shutdown::Both)
        }

        fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_read_timeout(timeout)
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_write_timeout(timeout)
        }

        fn prepare_for_server(&self, write_deadline: Duration) -> io::Result<()> {
            self.0.set_nonblocking(false)?;
            self.0.set_write_timeout(Some(write_deadline))?;
            // SAFETY: a valid descriptor, a correctly sized int option.
            let rc = unsafe {
                libc::setsockopt(
                    self.0.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&SEND_BUFFER_BYTES as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc != 0 {
                log::debug!(
                    target: "terminal_host",
                    "the send buffer was left at its default: {}",
                    io::Error::last_os_error()
                );
            }
            Ok(())
        }

        fn peer_hung_up_silently(&self) -> bool {
            crate::local_socket::peer_hung_up_silently(&self.0)
        }
    }

    pub struct UnixIpcListener {
        listener: UnixListener,
        own_uid: u32,
    }

    impl HostListener for UnixIpcListener {
        type Stream = UnixIpcStream;

        fn wait_or_woken(&self, wake: &HostWake, timeout: Option<Duration>) -> WaitReady {
            let ready = crate::local_socket::wait_readable_or_woken_within(
                self.listener.as_raw_fd(),
                wake.inner.reader_fd(),
                timeout,
            );
            WaitReady {
                listener: ready.listener,
                woken: ready.woken,
            }
        }

        fn accept_verified(&self) -> io::Result<AcceptResult<Self::Stream>> {
            match crate::procguard::with_inheritance_lock(|| self.listener.accept()) {
                Ok((stream, _)) => {
                    if crate::local_socket::peer_uid(&stream) != Some(self.own_uid) {
                        return Ok(AcceptResult::RefusedPeer);
                    }
                    // macOS inherits nonblocking state from the listening socket;
                    // normalize accepted streams to blocking so callers and test
                    // fixtures never receive spurious `WouldBlock` on first read.
                    stream.set_nonblocking(false)?;
                    Ok(AcceptResult::Accepted(UnixIpcStream(stream)))
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    Ok(AcceptResult::WouldBlock)
                }
                Err(error) => Err(error),
            }
        }
    }

    pub struct UnixTransport;

    impl HostTransport for UnixTransport {
        type Stream = UnixIpcStream;
        type Listener = UnixIpcListener;

        fn bind(path: &Path, what: &str) -> Result<Self::Listener, String> {
            let listener = crate::local_socket::bind_private(path, what)?;
            // SAFETY: `getuid` reads this process's real user id and cannot fail.
            let own_uid = unsafe { libc::getuid() };
            Ok(UnixIpcListener { listener, own_uid })
        }

        fn connect(path: &Path) -> io::Result<Self::Stream> {
            UnixStream::connect(path).map(UnixIpcStream)
        }

        fn cleanup(path: &Path) {
            let _ = std::fs::remove_file(path);
        }

        fn endpoint_exists(path: &Path) -> bool {
            path.exists()
        }

        #[cfg(test)]
        fn pair() -> io::Result<(Self::Stream, Self::Stream)> {
            let (a, b) = UnixStream::pair()?;
            Ok((UnixIpcStream(a), UnixIpcStream(b)))
        }
    }
}

#[cfg(unix)]
pub use unix_impl::{HostWake, UnixIpcListener, UnixIpcStream, UnixTransport};

#[cfg(unix)]
pub type PlatformTransport = UnixTransport;

// ============================================================================
// Windows implementation (User-ACL Overlapped Named Pipes)
// ============================================================================

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    const ERROR_BROKEN_PIPE: i32 = 109;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_NO_DATA: i32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_OPERATION_ABORTED: i32 = 995;
    const ERROR_IO_PENDING: i32 = 997;

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: Handle,
    }

    impl Overlapped {
        fn with_event(event: Handle) -> Self {
            Self {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: event,
            }
        }
    }

    #[allow(clashing_extern_declarations)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer_size: u32,
            in_buffer_size: u32,
            default_timeout: u32,
            security_attributes: *mut SecurityAttributes,
        ) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, overlapped: *mut Overlapped) -> i32;
        fn GetNamedPipeServerProcessId(pipe: Handle, server_process_id: *mut u32) -> i32;
        fn PeekNamedPipe(
            pipe: Handle,
            buffer: *mut u8,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_avail: *mut u32,
            bytes_left_this_message: *mut u32,
        ) -> i32;
        fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
        fn CreateFileW(
            name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut SecurityAttributes,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: Handle,
        ) -> Handle;
        fn ReadFile(
            file: Handle,
            buffer: *mut u8,
            bytes_to_read: u32,
            bytes_read: *mut u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn WriteFile(
            file: Handle,
            buffer: *const u8,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn GetOverlappedResult(
            file: Handle,
            overlapped: *mut Overlapped,
            bytes_transferred: *mut u32,
            wait: i32,
        ) -> i32;
        fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> i32;
        fn CreateEventW(
            security_attributes: *mut SecurityAttributes,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn ResetEvent(event: Handle) -> i32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const Handle,
            wait_all: i32,
            milliseconds: u32,
        ) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(descriptor: *mut c_void, revision: u32) -> i32;
        fn SetSecurityDescriptorDacl(
            descriptor: *mut c_void,
            dacl_present: i32,
            dacl: *mut c_void,
            dacl_defaulted: i32,
        ) -> i32;
    }

    fn wide_str(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// RAII wrapper for a Win32 pipe handle so setup errors never leak OS handles.
    struct OwnedHandle(Handle);

    // SAFETY: Win32 kernel handles can be sent and shared across threads when
    // synchronized by `RwLock` / overlapped I/O.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> Handle {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
                // SAFETY: `self.0` is exclusively owned by this wrapper and
                // closed once. Closing a server pipe handle without calling
                // `DisconnectNamedPipe` preserves unread buffered bytes (such
                // as a final `RETIRING` or `Retired` reply) for the client to
                // drain before seeing `ERROR_BROKEN_PIPE`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = INVALID_HANDLE_VALUE;
            }
        }
    }

    struct OwnedEvent(Handle);

    // SAFETY: Win32 Event handles are kernel objects safe to signal/wait across threads.
    unsafe impl Send for OwnedEvent {}
    unsafe impl Sync for OwnedEvent {}

    impl OwnedEvent {
        fn new_manual(initial_state: bool) -> io::Result<Self> {
            // SAFETY: null security attributes (non-inheritable default), unnamed event.
            let h = unsafe {
                CreateEventW(
                    std::ptr::null_mut(),
                    1,
                    i32::from(initial_state),
                    std::ptr::null(),
                )
            };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(h))
        }

        fn set(&self) {
            // SAFETY: `self.0` is a live Event handle owned by `self`.
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        fn reset(&self) {
            // SAFETY: `self.0` is a live Event handle owned by `self`.
            unsafe {
                let _ = ResetEvent(self.0);
            }
        }

        fn raw(&self) -> Handle {
            self.0
        }
    }

    impl Drop for OwnedEvent {
        fn drop(&mut self) {
            // SAFETY: `self.0` is owned exclusively by `self` and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Creates one overlapped server Named Pipe instance restricted to the
    /// current user's SID via an explicit `SECURITY_DESCRIPTOR` DACL.
    ///
    /// When `first_instance` is true, `FILE_FLAG_FIRST_PIPE_INSTANCE` ensures
    /// binding fails if another process or account already owns the pipe name.
    fn create_user_pipe_instance(
        pipe_name: &[u16],
        first_instance: bool,
    ) -> Result<OwnedHandle, String> {
        let mine = crate::sysload::winproc::sys::own_token_sids();
        let user_sid = mine
            .first()
            .ok_or_else(|| "could not read current user SID for Named Pipe ACL".to_string())?;
        let mut acl = user_only_pipe_acl(user_sid);
        // 64 bytes (8-byte aligned) exceeds SECURITY_DESCRIPTOR_MIN_LENGTH (40 on 64-bit).
        let mut sd = [0u64; 8];
        // SAFETY: `sd` is an aligned, initialized buffer for `InitializeSecurityDescriptor`.
        if unsafe {
            InitializeSecurityDescriptor(sd.as_mut_ptr().cast(), SECURITY_DESCRIPTOR_REVISION)
        } == 0
        {
            return Err(format!(
                "InitializeSecurityDescriptor failed: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: `sd` is initialized and `acl` is a valid DWORD-aligned ACL
        // that remains alive until after `CreateNamedPipeW` returns.
        if unsafe {
            SetSecurityDescriptorDacl(sd.as_mut_ptr().cast(), 1, acl.as_mut_ptr().cast(), 0)
        } == 0
        {
            return Err(format!(
                "SetSecurityDescriptorDacl failed: {}",
                io::Error::last_os_error()
            ));
        }
        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd.as_mut_ptr().cast(),
            b_inherit_handle: 0,
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first_instance {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: `pipe_name` is NUL-terminated and `sa` points to live `sd`/`acl`.
        let handle = unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                5000,
                &mut sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "CreateNamedPipeW failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(OwnedHandle(handle))
    }

    /// Authenticates the Named Pipe server before sending any protocol frame:
    /// verifies that both the pipe kernel object and the server process belong
    /// to the current user (preventing local-account pipe squatting, CWE-287).
    fn verify_pipe_server(handle: &OwnedHandle) -> io::Result<()> {
        let pipe_sec = crate::win_private::sys::of_handle(handle.raw().cast());
        if !pipe_sec.is_some_and(|sec| sec.owned_by_me()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused named pipe not owned by current user",
            ));
        }
        let mut server_pid: u32 = 0;
        // SAFETY: `handle` is a live connected client Named Pipe handle.
        if unsafe { GetNamedPipeServerProcessId(handle.raw(), &mut server_pid) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "could not verify named pipe server identity: {}",
                    io::Error::last_os_error()
                ),
            ));
        }
        let proc_handle =
            crate::sysload::winproc::sys::open(server_pid, PROCESS_QUERY_LIMITED_INFORMATION)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "could not open named pipe server process for identity verification",
                    )
                })?;
        if crate::sysload::winproc::sys::owner_of(&proc_handle)
            != crate::sysload::winproc::sys::Owner::Ours
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused named pipe server running under another user account",
            ));
        }
        Ok(())
    }

    pub struct HostWake {
        event: OwnedEvent,
    }

    impl HostWake {
        pub fn new() -> Result<Self, String> {
            Ok(Self {
                event: OwnedEvent::new_manual(false)
                    .map_err(|e| format!("could not create host wake event: {e}"))?,
            })
        }

        pub fn notify(&self) {
            self.event.set();
        }

        pub fn drain(&self) {
            self.event.reset();
        }
    }

    struct PipeHandle {
        /// Guarded by `RwLock`: concurrent reads/writes hold shared read guards,
        /// while `shutdown()` cancels in-flight I/O, waits for those guards to
        /// release, and drops `OwnedHandle` immediately so the peer observes
        /// EOF even before the last `Arc<PipeHandle>` clone drops.
        handle: RwLock<Option<OwnedHandle>>,
        closed: AtomicBool,
        cancel_event: OwnedEvent,
        /// Timeout in milliseconds (`u64::MAX` means no timeout).
        read_timeout_ms: AtomicU64,
        /// Timeout in milliseconds (`u64::MAX` means no timeout).
        write_timeout_ms: AtomicU64,
    }

    // SAFETY: Overlapped Win32 pipe handles support concurrent ReadFile and WriteFile
    // across threads; `handle`, `closed`, `cancel_event`, and timeouts are synchronized.
    unsafe impl Send for PipeHandle {}
    unsafe impl Sync for PipeHandle {}

    impl PipeHandle {
        fn new(handle: OwnedHandle) -> io::Result<Arc<Self>> {
            let cancel_event = OwnedEvent::new_manual(false)?;
            Ok(Arc::new(Self {
                handle: RwLock::new(Some(handle)),
                closed: AtomicBool::new(false),
                cancel_event,
                read_timeout_ms: AtomicU64::new(u64::MAX),
                write_timeout_ms: AtomicU64::new(u64::MAX),
            }))
        }

        fn shutdown(&self) {
            if !self.closed.swap(true, Ordering::AcqRel) {
                self.cancel_event.set();
                {
                    let guard = self
                        .handle
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(ref handle) = *guard {
                        // SAFETY: `handle` stays open while the read guard is held.
                        unsafe {
                            let _ = CancelIoEx(handle.raw(), std::ptr::null_mut());
                        }
                    }
                }
                // Wait for any in-flight overlapped I/O to reap and release its
                // read guard, then close the OS pipe handle immediately so the
                // peer sees `ERROR_BROKEN_PIPE` without waiting for `Drop`.
                let mut guard = self
                    .handle
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                drop(guard.take());
            }
        }

        fn timeout_ms(raw: u64) -> u32 {
            if raw == u64::MAX {
                INFINITE
            } else {
                u32::try_from(raw).unwrap_or(INFINITE - 1)
            }
        }

        fn read_bytes(&self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            let guard = self
                .handle
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(ref handle) = *guard else {
                return Ok(0);
            };
            let raw = handle.raw();
            let event = OwnedEvent::new_manual(false)?;
            let mut overlapped = Overlapped::with_event(event.raw());
            let mut transferred: u32 = 0;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `raw` stays open for the lifetime of `guard`; `buf` and
            // `overlapped` remain pinned on this stack frame until the overlapped
            // operation finishes or is cancelled and reaped.
            let ok = unsafe {
                ReadFile(
                    raw,
                    buf.as_mut_ptr(),
                    len,
                    &mut transferred,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => return Ok(0),
                Some(ERROR_IO_PENDING) => {}
                _ => return Err(err),
            }
            let handles = [event.raw(), self.cancel_event.raw()];
            let wait_ms = Self::timeout_ms(self.read_timeout_ms.load(Ordering::Acquire));
            // SAFETY: `handles` contains two live event handles.
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if wait == WAIT_OBJECT_0 {
                // SAFETY: operation completed; retrieve final byte count.
                let res = unsafe { GetOverlappedResult(raw, &mut overlapped, &mut transferred, 1) };
                if res != 0 {
                    return Ok(transferred as usize);
                }
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(
                        ERROR_BROKEN_PIPE
                            | ERROR_PIPE_NOT_CONNECTED
                            | ERROR_NO_DATA
                            | ERROR_OPERATION_ABORTED
                    )
                ) {
                    return Ok(0);
                }
                return Err(err);
            }
            // Cancelled or timed out: cancel the in-flight I/O and reap its
            // completion before returning. If the transfer actually completed
            // before cancellation took effect, return those bytes instead of
            // discarding them.
            let res = unsafe {
                let _ = CancelIoEx(raw, &mut overlapped);
                GetOverlappedResult(raw, &mut overlapped, &mut transferred, 1)
            };
            if res != 0 {
                return Ok(transferred as usize);
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERROR_OPERATION_ABORTED) => {
                    if wait == WAIT_TIMEOUT {
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "named pipe read timed out",
                        ))
                    } else {
                        Ok(0)
                    }
                }
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => Ok(0),
                _ => Err(err),
            }
        }

        fn write_bytes(&self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "named pipe is closed",
                ));
            }
            let guard = self
                .handle
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(ref handle) = *guard else {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "named pipe is closed",
                ));
            };
            let raw = handle.raw();
            let event = OwnedEvent::new_manual(false)?;
            let mut overlapped = Overlapped::with_event(event.raw());
            let mut transferred: u32 = 0;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `raw` stays open for the lifetime of `guard`; `buf` and
            // `overlapped` remain alive until completion/cancellation.
            let ok =
                unsafe { WriteFile(raw, buf.as_ptr(), len, &mut transferred, &mut overlapped) };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, err));
                }
                Some(ERROR_IO_PENDING) => {}
                _ => return Err(err),
            }
            let handles = [event.raw(), self.cancel_event.raw()];
            let wait_ms = Self::timeout_ms(self.write_timeout_ms.load(Ordering::Acquire));
            // SAFETY: `handles` contains two live event handles.
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if wait == WAIT_OBJECT_0 {
                // SAFETY: operation completed; retrieve final byte count.
                let res = unsafe { GetOverlappedResult(raw, &mut overlapped, &mut transferred, 1) };
                if res != 0 {
                    return Ok(transferred as usize);
                }
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(
                        ERROR_BROKEN_PIPE
                            | ERROR_PIPE_NOT_CONNECTED
                            | ERROR_NO_DATA
                            | ERROR_OPERATION_ABORTED
                    )
                ) {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, err));
                }
                return Err(err);
            }
            // Cancel and reap completion before returning. If the bytes were
            // already delivered before cancellation took effect, report them.
            let res = unsafe {
                let _ = CancelIoEx(raw, &mut overlapped);
                GetOverlappedResult(raw, &mut overlapped, &mut transferred, 1)
            };
            if res != 0 {
                return Ok(transferred as usize);
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(ERROR_OPERATION_ABORTED) => {
                    if wait == WAIT_TIMEOUT {
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "named pipe write timed out",
                        ))
                    } else {
                        Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "named pipe closed during write",
                        ))
                    }
                }
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => {
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, err))
                }
                _ => Err(err),
            }
        }
    }

    impl Drop for PipeHandle {
        fn drop(&mut self) {
            // `OwnedHandle::drop` closes the handle via `CloseHandle` without
            // `DisconnectNamedPipe`, preserving any unread buffered bytes for
            // graceful final-reply delivery.
            self.closed.store(true, Ordering::Release);
            self.cancel_event.set();
        }
    }

    #[derive(Clone)]
    pub struct NamedPipeStream {
        inner: Arc<PipeHandle>,
    }

    impl Read for NamedPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read_bytes(buf)
        }
    }

    impl Read for &NamedPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read_bytes(buf)
        }
    }

    impl Write for NamedPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.inner.write_bytes(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl HostStream for NamedPipeStream {
        fn try_clone_stream(&self) -> io::Result<Self> {
            Ok(Self {
                inner: self.inner.clone(),
            })
        }

        fn shutdown_both(&self) -> io::Result<()> {
            self.inner.shutdown();
            Ok(())
        }

        fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            let ms = timeout.map_or(u64::MAX, |d| {
                u64::try_from(d.as_millis()).unwrap_or(u64::MAX - 1)
            });
            self.inner.read_timeout_ms.store(ms, Ordering::Release);
            Ok(())
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            let ms = timeout.map_or(u64::MAX, |d| {
                u64::try_from(d.as_millis()).unwrap_or(u64::MAX - 1)
            });
            self.inner.write_timeout_ms.store(ms, Ordering::Release);
            Ok(())
        }

        fn prepare_for_server(&self, write_deadline: Duration) -> io::Result<()> {
            self.set_write_timeout(Some(write_deadline))
        }

        fn peer_hung_up_silently(&self) -> bool {
            if self.inner.closed.load(Ordering::Acquire) {
                return true;
            }
            let guard = self
                .inner
                .handle
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(ref handle) = *guard else {
                return true;
            };
            let mut avail: u32 = 0;
            // SAFETY: `handle` stays open while `guard` is held; peeking 0 bytes
            // never blocks and reports ERROR_BROKEN_PIPE when the peer has closed.
            let ok = unsafe {
                PeekNamedPipe(
                    handle.raw(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 {
                return false;
            }
            matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
            )
        }
    }

    struct PendingPipe {
        handle: Option<OwnedHandle>,
        event: OwnedEvent,
        /// Heap-allocated so its address never moves while `ConnectNamedPipe` is in flight.
        overlapped: Box<Overlapped>,
        connected_immediately: bool,
    }

    // SAFETY: `PendingPipe` is only accessed while holding the listener's Mutex.
    unsafe impl Send for PendingPipe {}

    impl PendingPipe {
        fn create(pipe_name: &[u16], first_instance: bool) -> Result<Self, String> {
            let mut is_first = first_instance;
            loop {
                let handle = create_user_pipe_instance(pipe_name, is_first)?;
                let event = OwnedEvent::new_manual(false)
                    .map_err(|e| format!("could not create pipe connect event: {e}"))?;
                let mut overlapped = Box::new(Overlapped::with_event(event.raw()));
                let mut connected_immediately = false;
                // SAFETY: `overlapped` is heap-allocated and remains pinned until cancelled/reaped.
                let ok = unsafe { ConnectNamedPipe(handle.raw(), &mut *overlapped) };
                if ok != 0 {
                    connected_immediately = true;
                    event.set();
                } else {
                    let err = io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(ERROR_IO_PENDING) => {}
                        Some(ERROR_PIPE_CONNECTED) => {
                            connected_immediately = true;
                            event.set();
                        }
                        Some(ERROR_NO_DATA) => {
                            // A same-user client or probe connected and closed
                            // before `ConnectNamedPipe` ran. Drop this dead
                            // instance and create a replacement listening pipe.
                            drop(handle);
                            is_first = false;
                            continue;
                        }
                        _ => {
                            return Err(format!("ConnectNamedPipe failed: {err}"));
                        }
                    }
                }
                return Ok(Self {
                    handle: Some(handle),
                    event,
                    overlapped,
                    connected_immediately,
                });
            }
        }

        fn event_raw(&self) -> Handle {
            self.event.raw()
        }

        fn take_connected(mut self) -> io::Result<NamedPipeStream> {
            let handle = self
                .handle
                .take()
                .ok_or_else(|| io::Error::other("pending pipe handle already taken"))?;
            if !self.connected_immediately {
                let mut transferred: u32 = 0;
                // SAFETY: event was signalled; verify overlapped completion.
                let res = unsafe {
                    GetOverlappedResult(handle.raw(), &mut *self.overlapped, &mut transferred, 0)
                };
                if res == 0 {
                    let err = io::Error::last_os_error();
                    return Err(err);
                }
            }
            let pipe = PipeHandle::new(handle)?;
            Ok(NamedPipeStream { inner: pipe })
        }
    }

    impl Drop for PendingPipe {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let mut transferred: u32 = 0;
                // SAFETY: cancel pending ConnectNamedPipe before freeing `self.overlapped`.
                unsafe {
                    let _ = CancelIoEx(handle.raw(), &mut *self.overlapped);
                    let _ = GetOverlappedResult(
                        handle.raw(),
                        &mut *self.overlapped,
                        &mut transferred,
                        1,
                    );
                }
                drop(handle);
            }
        }
    }

    pub struct NamedPipeListener {
        pipe_name_wide: Vec<u16>,
        pending: Mutex<Option<PendingPipe>>,
    }

    impl HostListener for NamedPipeListener {
        type Stream = NamedPipeStream;

        fn wait_or_woken(&self, wake: &HostWake, timeout: Option<Duration>) -> WaitReady {
            let connect_event = {
                let guard = self
                    .pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match guard.as_ref() {
                    Some(p) => p.event_raw(),
                    None => return WaitReady::default(),
                }
            };
            let handles = [connect_event, wake.event.raw()];
            let wait_ms = timeout.map_or(INFINITE, |d| {
                u32::try_from(d.as_millis()).unwrap_or(INFINITE - 1)
            });
            // SAFETY: both event handles stay valid for the duration of the wait.
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if wait == WAIT_OBJECT_0 {
                WaitReady {
                    listener: true,
                    woken: false,
                }
            } else if wait == WAIT_OBJECT_0 + 1 {
                WaitReady {
                    listener: false,
                    woken: true,
                }
            } else {
                WaitReady::default()
            }
        }

        fn accept_verified(&self) -> io::Result<AcceptResult<Self::Stream>> {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(pending) = guard.take() else {
                return Ok(AcceptResult::WouldBlock);
            };
            // Check whether the connect event is actually signalled.
            let handles = [pending.event_raw()];
            let ready = unsafe { WaitForMultipleObjects(1, handles.as_ptr(), 0, 0) };
            if ready != WAIT_OBJECT_0 {
                *guard = Some(pending);
                return Ok(AcceptResult::WouldBlock);
            }
            let accepted = pending.take_connected();
            // Always arm the next listening instance so concurrent clients
            // never see ERROR_FILE_NOT_FOUND even if the previous client
            // disconnected early.
            let next =
                PendingPipe::create(&self.pipe_name_wide, false).map_err(io::Error::other)?;
            *guard = Some(next);
            match accepted {
                Ok(stream) => {
                    // Peer identity is enforced by the kernel via the user-SID DACL
                    // and `PIPE_REJECT_REMOTE_CLIENTS` on every pipe instance.
                    Ok(AcceptResult::Accepted(stream))
                }
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                    ) =>
                {
                    Ok(AcceptResult::WouldBlock)
                }
                Err(err) => Err(err),
            }
        }
    }

    pub struct NamedPipeTransport;

    impl HostTransport for NamedPipeTransport {
        type Stream = NamedPipeStream;
        type Listener = NamedPipeListener;

        fn bind(path: &Path, what: &str) -> Result<Self::Listener, String> {
            let dir = path
                .parent()
                .ok_or_else(|| format!("The {what} path has no directory: {}", path.display()))?;
            private_dir(dir)?;
            let pipe_name = pipe_name_for_path(path);
            let pipe_name_wide = wide_str(&pipe_name);
            let pending = PendingPipe::create(&pipe_name_wide, true)?;
            // Write a private marker file at `path` so directory-based protocol
            // discovery (`discover_in`, `probe_other_protocols`) works on Windows.
            std::fs::write(path, format!("{pipe_name}\n"))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(NamedPipeListener {
                pipe_name_wide,
                pending: Mutex::new(Some(pending)),
            })
        }

        fn connect(path: &Path) -> io::Result<Self::Stream> {
            Self::connect_until(path, Instant::now() + Duration::from_secs(4))
        }

        fn connect_until(path: &Path, deadline: Instant) -> io::Result<Self::Stream> {
            let pipe_name = pipe_name_for_path(path);
            let pipe_name_wide = wide_str(&pipe_name);
            loop {
                // SAFETY: `pipe_name_wide` is NUL-terminated; `SECURITY_IDENTIFICATION`
                // prevents a server from impersonating this client's security context.
                let raw = unsafe {
                    CreateFileW(
                        pipe_name_wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null_mut(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                        std::ptr::null_mut(),
                    )
                };
                if raw != INVALID_HANDLE_VALUE {
                    let handle = OwnedHandle(raw);
                    verify_pipe_server(&handle)?;
                    let pipe = PipeHandle::new(handle)?;
                    return Ok(NamedPipeStream { inner: pipe });
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "named pipe remained busy",
                        ));
                    }
                    let wait_ms = u32::try_from(remaining.as_millis())
                        .unwrap_or(500)
                        .clamp(1, 500);
                    // SAFETY: `pipe_name_wide` is NUL-terminated.
                    unsafe {
                        let _ = WaitNamedPipeW(pipe_name_wide.as_ptr(), wait_ms);
                    }
                    continue;
                }
                return Err(err);
            }
        }

        fn cleanup(path: &Path) {
            let _ = std::fs::remove_file(path);
        }

        fn endpoint_exists(path: &Path) -> bool {
            path.exists()
        }

        #[cfg(test)]
        fn pair() -> io::Result<(Self::Stream, Self::Stream)> {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!(r"\\.\pipe\waylode-ptyd-test-{}-{id}", std::process::id());
            let wide = wide_str(&name);
            let pending = PendingPipe::create(&wide, true).map_err(io::Error::other)?;
            let raw_client = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            if raw_client == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let client_handle = OwnedHandle(raw_client);
            verify_pipe_server(&client_handle)?;
            let client = NamedPipeStream {
                inner: PipeHandle::new(client_handle)?,
            };
            let server = pending.take_connected()?;
            Ok((client, server))
        }
    }
}

#[cfg(windows)]
pub use windows_impl::{HostWake, NamedPipeListener, NamedPipeStream, NamedPipeTransport};

#[cfg(windows)]
pub type PlatformTransport = NamedPipeTransport;

/// Active platform's IPC stream type.
pub type IpcStream = <PlatformTransport as HostTransport>::Stream;
/// Active platform's IPC listener type.
pub type IpcListener = <PlatformTransport as HostTransport>::Listener;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_is_deterministic_bounded_and_case_insensitive() {
        let a = pipe_name_for_path(Path::new("/tmp/Waylode/pty-host/ptyd-v6.sock"));
        let b = pipe_name_for_path(Path::new("/tmp/waylode/pty-host/ptyd-v6.sock"));
        let c = pipe_name_for_path(Path::new("/tmp/waylode/pty-host/ptyd-v5.sock"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with(r"\\.\pipe\waylode-ptyd-"));
        assert!(
            a.len() < 64,
            "pipe name must stay well under 256 chars: {a}"
        );
    }

    #[test]
    fn user_only_pipe_acl_permits_only_the_given_user_sid() {
        // S-1-5-21-100-200-300-1001
        let user_sid: Vec<u8> = vec![
            1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 100, 0, 0, 0, 200, 0, 0, 0, 44, 1, 0, 0, 233, 3,
            0, 0,
        ];
        let other_sid: Vec<u8> = vec![
            1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 100, 0, 0, 0, 200, 0, 0, 0, 44, 1, 0, 0, 234, 3,
            0, 0,
        ];
        let acl_words = user_only_pipe_acl(&user_sid);
        let acl_bytes: Vec<u8> = acl_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert!(crate::win_private::acl_private(&acl_bytes, &[user_sid]));
        assert!(!crate::win_private::acl_private(&acl_bytes, &[other_sid]));
    }
}
