//! Cross-platform stream and wakeup abstraction for `waylode-ptyd`.
//!
//! On Unix this wraps `UnixStream` and `local_socket::Wake` with zero semantic
//! change. On Windows it wraps an overlapped Win32 Named Pipe (`CreateNamedPipeW`
//! / `CreateFileW` with `FILE_FLAG_OVERLAPPED`) and a Win32 Event handle so
//! `server.rs` and `client.rs` share identical framing, single-controller
//! handshakes, read/write deadlines, and idle-exit wakeups across OSes.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

/// Socket / pipe send buffer size requested on the server side.
#[cfg(unix)]
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;
#[cfg(windows)]
const PIPE_BUFFER_BYTES: u32 = 1024 * 1024;

/// A bidirectional byte stream between `waylode-ptyd` and a client.
pub struct HostStream {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    inner: windows_impl::WindowsPipeStream,
}

impl HostStream {
    #[cfg(unix)]
    pub(crate) fn from_unix(stream: std::os::unix::net::UnixStream) -> Self {
        Self { inner: stream }
    }

    #[cfg(windows)]
    pub(crate) fn from_windows(stream: windows_impl::WindowsPipeStream) -> Self {
        Self { inner: stream }
    }

    /// Connects to the `waylode-ptyd` endpoint for `dir` and `protocol`.
    pub fn connect_for_dir(dir: &Path, protocol: u32) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let socket = dir.join(super::socket_name(protocol));
            std::os::unix::net::UnixStream::connect(&socket).map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            windows_impl::connect_for_dir(dir, protocol).map(Self::from_windows)
        }
    }

    /// Connects directly to a Unix socket path (used for legacy/other-protocol probes on Unix).
    #[cfg(unix)]
    pub(crate) fn connect_unix_path(path: &Path) -> io::Result<Self> {
        std::os::unix::net::UnixStream::connect(path).map(Self::from_unix)
    }

    /// Returns whether an endpoint appears to exist for `dir` and `protocol`.
    pub fn endpoint_exists_for_dir(dir: &Path, protocol: u32) -> bool {
        #[cfg(unix)]
        {
            dir.join(super::socket_name(protocol)).exists()
        }
        #[cfg(windows)]
        {
            windows_impl::endpoint_exists_for_dir(dir, protocol)
        }
    }

    /// Returns a human-readable endpoint address for logs and diagnostics.
    pub fn endpoint_display(dir: &Path, protocol: u32) -> String {
        #[cfg(unix)]
        {
            dir.join(super::socket_name(protocol)).display().to_string()
        }
        #[cfg(windows)]
        {
            super::windows_pipe::native::endpoint_for_dir(protocol, dir)
                .map(|ep| ep.address_display())
                .unwrap_or_else(|_| format!("{}(protocol {protocol})", dir.display()))
        }
    }

    /// Clones the underlying stream handle for independent reading, writing, and shutdown.
    pub fn try_clone(&self) -> io::Result<Self> {
        #[cfg(unix)]
        {
            self.inner.try_clone().map(Self::from_unix)
        }
        #[cfg(windows)]
        {
            Ok(Self::from_windows(self.inner.try_clone()))
        }
    }

    /// Sets the blocking read timeout (used for `HELLO_DEADLINE` and probes).
    pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(dur)
    }

    /// Sets the blocking write timeout (used for `WRITE_DEADLINE` and probes).
    pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(dur)
    }

    /// Configures a newly accepted server-side stream with blocking I/O,
    /// `write_deadline`, and send buffer sizing.
    pub fn prepare_server(&self, write_deadline: Duration) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            self.inner.set_nonblocking(false)?;
            self.inner.set_write_timeout(Some(write_deadline))?;
            // SAFETY: a valid descriptor, a correctly sized int option.
            let rc = unsafe {
                libc::setsockopt(
                    self.inner.as_raw_fd(),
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
        #[cfg(windows)]
        {
            self.inner.set_write_timeout(Some(write_deadline))
        }
    }

    /// Shuts down both directions of the stream, unblocking any concurrent reader or writer.
    pub fn shutdown(&self) {
        #[cfg(unix)]
        {
            let _ = self.inner.shutdown(std::net::Shutdown::Both);
        }
        #[cfg(windows)]
        {
            self.inner.shutdown();
        }
    }

    /// Non-blocking check for whether the peer has already closed its end.
    pub fn peer_hung_up_silently(&self) -> bool {
        #[cfg(unix)]
        {
            crate::local_socket::peer_hung_up_silently(&self.inner)
        }
        #[cfg(windows)]
        {
            self.inner.peer_hung_up_silently()
        }
    }

    /// Returns whether a connection error indicates no daemon is listening yet.
    pub fn is_not_listening_error(error: &io::Error) -> bool {
        #[cfg(unix)]
        {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            )
        }
        #[cfg(windows)]
        {
            // ERROR_FILE_NOT_FOUND (2) = pipe does not exist;
            // ERROR_PIPE_BUSY (231) = server has not created the next instance yet.
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) || matches!(error.raw_os_error(), Some(2 | 231))
        }
    }
}

impl Read for HostStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for HostStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Cross-platform accept-loop wakeup primitive.
pub(crate) struct Wake {
    #[cfg(unix)]
    inner: crate::local_socket::Wake,
    #[cfg(windows)]
    inner: windows_impl::WinWake,
}

impl Wake {
    pub(crate) fn new() -> Result<Self, String> {
        #[cfg(unix)]
        {
            crate::local_socket::Wake::new()
                .map(|inner| Self { inner })
                .map_err(|e| format!("failed to create accept wake pipe: {e}"))
        }
        #[cfg(windows)]
        {
            windows_impl::WinWake::new().map(|inner| Self { inner })
        }
    }

    pub(crate) fn notify(&self) {
        self.inner.notify();
    }

    #[cfg(unix)]
    pub(crate) fn reader_fd(&self) -> std::os::unix::io::RawFd {
        self.inner.reader_fd()
    }

    #[cfg(unix)]
    pub(crate) fn drain(&self) {
        self.inner.drain();
    }

    #[cfg(windows)]
    pub(crate) fn raw_handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.inner.raw_handle()
    }
}

#[cfg(windows)]
pub(crate) use windows_impl::{AcceptOutcome, WindowsPipeListener};

#[cfg(windows)]
mod windows_impl {
    use super::super::windows_pipe::native::{
        endpoint_for_dir, to_wide_null, SecurityDescriptorGuard,
    };
    use super::super::windows_pipe::TransportEndpoint;
    use super::{HostStream, Wake, PIPE_BUFFER_BYTES};
    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
        GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// Owned Win32 Event handle wrapper (`CreateEventW` / `CloseHandle`).
    struct EventHandle(HANDLE);

    // SAFETY: Win32 Event handles are kernel objects safe to signal/wait across threads.
    unsafe impl Send for EventHandle {}
    unsafe impl Sync for EventHandle {}

    impl EventHandle {
        fn new(manual_reset: bool) -> io::Result<Self> {
            // SAFETY: null security attributes and unnamed event.
            let handle = unsafe {
                CreateEventW(
                    std::ptr::null(),
                    if manual_reset { 1 } else { 0 },
                    0,
                    std::ptr::null(),
                )
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for EventHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned event handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(crate) struct WinWake {
        event: EventHandle,
    }

    impl WinWake {
        pub(crate) fn new() -> Result<Self, String> {
            EventHandle::new(false)
                .map(|event| Self { event })
                .map_err(|e| format!("failed to create wakeup event: {e}"))
        }

        pub(crate) fn notify(&self) {
            // SAFETY: `self.event` is a live Win32 Event handle.
            unsafe {
                SetEvent(self.event.raw());
            }
        }

        pub(crate) fn raw_handle(&self) -> HANDLE {
            self.event.raw()
        }
    }

    struct PipeHandle {
        raw: HANDLE,
        server_side: bool,
        closed: AtomicBool,
    }

    // SAFETY: Overlapped Win32 pipe handles support concurrent ReadFile/WriteFile/CancelIoEx.
    unsafe impl Send for PipeHandle {}
    unsafe impl Sync for PipeHandle {}

    impl PipeHandle {
        fn new(raw: HANDLE, server_side: bool) -> Self {
            Self {
                raw,
                server_side,
                closed: AtomicBool::new(false),
            }
        }

        fn shutdown(&self) {
            if !self.closed.swap(true, Ordering::AcqRel) {
                // Cancel all pending overlapped I/O on this handle so blocked
                // reader/writer threads wake up immediately.
                // SAFETY: `self.raw` remains valid until `PipeHandle::drop`.
                unsafe {
                    CancelIoEx(self.raw, std::ptr::null());
                }
            }
        }
    }

    impl Drop for PipeHandle {
        fn drop(&mut self) {
            if self.server_side {
                // SAFETY: `self.raw` is a server-side named pipe handle.
                unsafe {
                    DisconnectNamedPipe(self.raw);
                }
            }
            // SAFETY: `self.raw` is an owned Win32 handle.
            unsafe {
                CloseHandle(self.raw);
            }
        }
    }

    /// Overlapped full-duplex Windows Named Pipe stream.
    pub(crate) struct WindowsPipeStream {
        handle: Arc<PipeHandle>,
        read_timeout_ms: Arc<AtomicU64>,
        write_timeout_ms: Arc<AtomicU64>,
    }

    const NO_TIMEOUT: u64 = u64::MAX;

    fn duration_to_atomic(dur: Option<Duration>) -> u64 {
        dur.map_or(NO_TIMEOUT, |d| {
            u64::try_from(d.as_millis()).unwrap_or(u64::MAX - 1)
        })
    }

    fn atomic_to_wait_ms(val: u64) -> u32 {
        if val == NO_TIMEOUT {
            INFINITE
        } else {
            u32::try_from(val).unwrap_or(u32::MAX - 1)
        }
    }

    impl WindowsPipeStream {
        fn new(raw: HANDLE, server_side: bool) -> Self {
            Self {
                handle: Arc::new(PipeHandle::new(raw, server_side)),
                read_timeout_ms: Arc::new(AtomicU64::new(NO_TIMEOUT)),
                write_timeout_ms: Arc::new(AtomicU64::new(NO_TIMEOUT)),
            }
        }

        pub(crate) fn try_clone(&self) -> Self {
            Self {
                handle: Arc::clone(&self.handle),
                read_timeout_ms: Arc::clone(&self.read_timeout_ms),
                write_timeout_ms: Arc::clone(&self.write_timeout_ms),
            }
        }

        pub(crate) fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            self.read_timeout_ms
                .store(duration_to_atomic(dur), Ordering::Release);
            Ok(())
        }

        pub(crate) fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            self.write_timeout_ms
                .store(duration_to_atomic(dur), Ordering::Release);
            Ok(())
        }

        pub(crate) fn shutdown(&self) {
            self.handle.shutdown();
        }

        pub(crate) fn peer_hung_up_silently(&self) -> bool {
            if self.handle.closed.load(Ordering::Acquire) {
                return true;
            }
            let mut avail = 0u32;
            // SAFETY: `self.handle.raw` is a valid pipe handle.
            let ok = unsafe {
                PeekNamedPipe(
                    self.handle.raw,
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
            let err = unsafe { GetLastError() };
            matches!(
                err,
                ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED
            )
        }

        fn wait_overlapped(
            &self,
            overlapped: &mut OVERLAPPED,
            event: &EventHandle,
            timeout_ms: u32,
        ) -> io::Result<u32> {
            // SAFETY: `event.raw()` is a live Win32 event handle.
            let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
            if wait == WAIT_TIMEOUT {
                // Cancel this specific overlapped request and wait for kernel completion
                // before `overlapped` leaves the stack frame.
                // SAFETY: `self.handle.raw` and `overlapped` are live.
                unsafe {
                    CancelIoEx(self.handle.raw, overlapped);
                }
                let mut transferred = 0u32;
                let ok = unsafe {
                    GetOverlappedResult(self.handle.raw, overlapped, &mut transferred, 1)
                };
                if ok != 0 {
                    return Ok(transferred);
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "named pipe I/O timed out",
                ));
            }
            if wait != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            let mut transferred = 0u32;
            // SAFETY: `self.handle.raw` and `overlapped` are live.
            let ok =
                unsafe { GetOverlappedResult(self.handle.raw, overlapped, &mut transferred, 1) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(transferred)
        }
    }

    impl Read for WindowsPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.handle.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            let event = EventHandle::new(true)?;
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.raw();
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read_now = 0u32;
            // SAFETY: `buf` and `overlapped` remain live until I/O completes or is cancelled.
            let ok = unsafe {
                ReadFile(
                    self.handle.raw,
                    buf.as_mut_ptr(),
                    to_read,
                    &mut read_now,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(read_now as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                return Ok(0);
            }
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            let timeout_ms = atomic_to_wait_ms(self.read_timeout_ms.load(Ordering::Acquire));
            match self.wait_overlapped(&mut overlapped, &event, timeout_ms) {
                Ok(n) => Ok(n as usize),
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|c| c as u32),
                        Some(
                            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_OPERATION_ABORTED
                        )
                    ) =>
                {
                    Ok(0)
                }
                Err(e) => Err(e),
            }
        }
    }

    impl Write for WindowsPipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.handle.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "named pipe is closed",
                ));
            }
            let event = EventHandle::new(true)?;
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.raw();
            let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written_now = 0u32;
            // SAFETY: `buf` and `overlapped` remain live until I/O completes or is cancelled.
            let ok = unsafe {
                WriteFile(
                    self.handle.raw,
                    buf.as_ptr(),
                    to_write,
                    &mut written_now,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(written_now as usize);
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            let timeout_ms = atomic_to_wait_ms(self.write_timeout_ms.load(Ordering::Acquire));
            let n = self.wait_overlapped(&mut overlapped, &event, timeout_ms)?;
            Ok(n as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub(crate) fn connect_for_dir(dir: &Path, protocol: u32) -> io::Result<WindowsPipeStream> {
        let endpoint = endpoint_for_dir(protocol, dir)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        endpoint
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let TransportEndpoint::WindowsNamedPipe { pipe_name, .. } = endpoint else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected WindowsNamedPipe endpoint",
            ));
        };
        let wide = to_wide_null(&pipe_name);
        // SAFETY: `wide` is null-terminated UTF-16; `FILE_FLAG_OVERLAPPED` enables full-duplex I/O.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(WindowsPipeStream::new(handle, false))
    }

    pub(crate) fn endpoint_exists_for_dir(dir: &Path, protocol: u32) -> bool {
        let Ok(endpoint) = endpoint_for_dir(protocol, dir) else {
            return false;
        };
        let TransportEndpoint::WindowsNamedPipe { pipe_name, .. } = endpoint else {
            return false;
        };
        let wide = to_wide_null(&pipe_name);
        // SAFETY: `wide` is null-terminated UTF-16. `nTimeOut = 1` ms returns immediately if absent.
        unsafe { WaitNamedPipeW(wide.as_ptr(), 1) != 0 }
    }

    pub(crate) enum AcceptOutcome {
        Connected(HostStream),
        Woken,
        TimedOut,
    }

    struct PendingAccept {
        handle: HANDLE,
        event: EventHandle,
        overlapped: Box<OVERLAPPED>,
        pending_io: bool,
    }

    impl PendingAccept {
        fn cancel_and_close(mut self) {
            if self.pending_io {
                // SAFETY: `self.handle` and boxed `self.overlapped` remain valid until `GetOverlappedResult`.
                unsafe {
                    CancelIoEx(self.handle, self.overlapped.as_mut());
                    let mut transferred = 0u32;
                    GetOverlappedResult(self.handle, self.overlapped.as_mut(), &mut transferred, 1);
                }
                self.pending_io = false;
            }
            // SAFETY: `self.handle` is owned by `PendingAccept`.
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
    }

    impl Drop for PendingAccept {
        fn drop(&mut self) {
            if self.handle != INVALID_HANDLE_VALUE {
                if self.pending_io {
                    unsafe {
                        CancelIoEx(self.handle, self.overlapped.as_mut());
                        let mut transferred = 0u32;
                        GetOverlappedResult(
                            self.handle,
                            self.overlapped.as_mut(),
                            &mut transferred,
                            1,
                        );
                    }
                    self.pending_io = false;
                }
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = INVALID_HANDLE_VALUE;
            }
        }
    }

    /// Hardened Windows Named Pipe listener with owner+SYSTEM SDDL + mandatory
    /// integrity label and overlapped accept loop supporting idle-exit wakeups.
    pub(crate) struct WindowsPipeListener {
        pipe_name_wide: Vec<u16>,
        pipe_name: String,
        sddl: String,
        pending: Option<PendingAccept>,
    }

    impl WindowsPipeListener {
        pub(crate) fn bind(endpoint: &TransportEndpoint) -> Result<Self, String> {
            endpoint.validate()?;
            let TransportEndpoint::WindowsNamedPipe {
                pipe_name, sddl, ..
            } = endpoint
            else {
                return Err("WindowsPipeListener requires a WindowsNamedPipe endpoint".into());
            };
            let mut listener = Self {
                pipe_name_wide: to_wide_null(pipe_name),
                pipe_name: pipe_name.clone(),
                sddl: sddl.clone(),
                pending: None,
            };
            // Create the initial pipe instance eagerly so bind failures (invalid
            // SDDL, access denied) surface before `serve_with` enters its loop.
            let initial = listener
                .create_instance()
                .map_err(|e| format!("failed to bind named pipe {}: {e}", listener.pipe_name))?;
            listener.pending = Some(initial);
            Ok(listener)
        }

        pub(crate) fn pipe_name(&self) -> &str {
            &self.pipe_name
        }

        fn create_instance(&self) -> io::Result<PendingAccept> {
            let sd = SecurityDescriptorGuard::from_validated_sddl(&self.sddl)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.as_ptr(),
                bInheritHandle: 0,
            };
            // SAFETY: `pipe_name_wide` is null-terminated UTF-16 and `sa` points to a
            // valid security descriptor for the duration of `CreateNamedPipeW`.
            let handle = crate::procguard::with_inheritance_lock(|| unsafe {
                CreateNamedPipeW(
                    self.pipe_name_wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_BYTES,
                    PIPE_BUFFER_BYTES,
                    0,
                    &sa,
                )
            });
            drop(sd);
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let event = EventHandle::new(true)?;
            let mut overlapped = Box::new(unsafe { std::mem::zeroed::<OVERLAPPED>() });
            overlapped.hEvent = event.raw();
            Ok(PendingAccept {
                handle,
                event,
                overlapped,
                pending_io: false,
            })
        }

        pub(crate) fn accept_or_woken(
            &mut self,
            wake: &Wake,
            timeout: Duration,
        ) -> io::Result<AcceptOutcome> {
            let mut pending = match self.pending.take() {
                Some(p) => p,
                None => self.create_instance()?,
            };
            if !pending.pending_io {
                // SAFETY: `pending.handle` and boxed `pending.overlapped` are valid.
                let ok = unsafe { ConnectNamedPipe(pending.handle, pending.overlapped.as_mut()) };
                if ok != 0 {
                    let handle = pending.handle;
                    pending.handle = INVALID_HANDLE_VALUE;
                    return Ok(AcceptOutcome::Connected(HostStream::from_windows(
                        WindowsPipeStream::new(handle, true),
                    )));
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    let handle = pending.handle;
                    pending.handle = INVALID_HANDLE_VALUE;
                    return Ok(AcceptOutcome::Connected(HostStream::from_windows(
                        WindowsPipeStream::new(handle, true),
                    )));
                }
                if err != ERROR_IO_PENDING {
                    pending.cancel_and_close();
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                pending.pending_io = true;
            }

            let handles = [pending.event.raw(), wake.raw_handle()];
            let wait_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: both event handles are live for the duration of the wait.
            let waited = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) };
            if waited == WAIT_OBJECT_0 {
                let mut transferred = 0u32;
                let ok = unsafe {
                    GetOverlappedResult(
                        pending.handle,
                        pending.overlapped.as_mut(),
                        &mut transferred,
                        1,
                    )
                };
                pending.pending_io = false;
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    pending.cancel_and_close();
                    return Err(err);
                }
                let handle = pending.handle;
                pending.handle = INVALID_HANDLE_VALUE;
                // Eagerly create the next listening pipe instance so concurrent
                // clients never observe ERROR_FILE_NOT_FOUND between accepts.
                if let Ok(next) = self.create_instance() {
                    self.pending = Some(next);
                }
                Ok(AcceptOutcome::Connected(HostStream::from_windows(
                    WindowsPipeStream::new(handle, true),
                )))
            } else if waited == WAIT_OBJECT_0 + 1 {
                self.pending = Some(pending);
                Ok(AcceptOutcome::Woken)
            } else if waited == WAIT_TIMEOUT {
                self.pending = Some(pending);
                Ok(AcceptOutcome::TimedOut)
            } else {
                let err = io::Error::last_os_error();
                pending.cancel_and_close();
                Err(err)
            }
        }
    }
}
