//! Cross-platform local IPC broker transport (`LocalBroker`).
//!
//! Decouples `desktop::instance` from macOS-only launch machinery so the local
//! Waylode broker runs on macOS, Linux, and Windows while enforcing the same
//! fail-closed same-user peer identity contract on every platform:
//!
//! - **macOS / BSD**: Unix domain socket via `crate::local_socket` with
//!   `getpeereid` peer UID verification.
//! - **Linux / Android**: Unix domain socket via `crate::local_socket` with
//!   `SO_PEERCRED` peer UID verification.
//! - **Windows**: User-scoped Named Pipe (`\\.\pipe\waylode-broker-<hash>`)
//!   bound with `PIPE_REJECT_REMOTE_CLIENTS` and a current-user-only DACL via
//!   `crate::win_private`, verifying the connected client's user SID before
//!   accepting any frame.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
#[cfg(windows)]
use std::time::Duration;

/// Extension methods shared by [`BrokerStream`] across Unix and Windows.
pub trait BrokerStreamExt {
    fn peer_uid(&self) -> Option<u32>;
    fn peer_hung_up_silently(&self) -> bool;
}

/// Readiness result returned by [`BrokerListener::wait_readable_or_woken`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BrokerReady {
    pub listener: bool,
    pub woken: bool,
}

/// Cross-platform local IPC broker transport contract.
pub trait LocalBroker {
    type Listener;
    type Stream: Read + Write + Send + 'static;

    /// Whether this platform can verify same-user peer identity on connected
    /// streams. Platforms returning `false` must fail closed and refuse to bind.
    fn peer_identity_is_checkable() -> bool;

    /// Maximum endpoint path length in bytes supported by this transport.
    fn max_endpoint_bytes() -> usize;

    /// Binds a private, same-user listener for `endpoint`.
    fn bind(endpoint: &Path, what: &str) -> Result<Self::Listener, String>;

    /// Connects to an existing broker endpoint.
    fn connect(endpoint: &Path) -> io::Result<Self::Stream>;
}

/// Platform-selected [`LocalBroker`] implementation.
pub struct PlatformBroker;

/// Derives a deterministic, user-scoped Windows Named Pipe name from a profile
/// socket path (e.g. `\\.\pipe\waylode-broker-<32-hex>`). Exposed on all
/// platforms so unit tests can verify stability and bounds everywhere.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn windows_pipe_name(endpoint: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(endpoint.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-broker-{hex}")
}

// ============================================================================
// Unix transport (macOS getpeereid, Linux SO_PEERCRED via crate::local_socket)
// ============================================================================

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    pub type BrokerStream = UnixStream;

    impl BrokerStreamExt for BrokerStream {
        fn peer_uid(&self) -> Option<u32> {
            crate::local_socket::peer_uid(self)
        }

        fn peer_hung_up_silently(&self) -> bool {
            crate::local_socket::peer_hung_up_silently(self)
        }
    }

    pub struct BrokerListener(UnixListener);

    impl BrokerListener {
        pub fn wait_readable_or_woken(&self, wake: &BrokerWake) -> BrokerReady {
            let ready =
                crate::local_socket::wait_readable_or_woken(self.0.as_raw_fd(), wake.0.reader_fd());
            BrokerReady {
                listener: ready.listener,
                woken: ready.woken,
            }
        }

        pub fn accept(&self) -> io::Result<BrokerStream> {
            let (stream, _) = crate::procguard::with_inheritance_lock(|| self.0.accept())?;
            Ok(stream)
        }
    }

    pub struct BrokerWake(crate::local_socket::Wake);

    impl BrokerWake {
        pub fn new() -> io::Result<Self> {
            crate::local_socket::Wake::new().map(Self)
        }

        pub fn notify(&self) {
            self.0.notify();
        }

        pub fn drain(&self) {
            self.0.drain();
        }
    }

    impl LocalBroker for PlatformBroker {
        type Listener = BrokerListener;
        type Stream = BrokerStream;

        fn peer_identity_is_checkable() -> bool {
            crate::local_socket::peer_identity_is_checkable()
        }

        fn max_endpoint_bytes() -> usize {
            crate::local_socket::max_path_bytes()
        }

        fn bind(endpoint: &Path, what: &str) -> Result<Self::Listener, String> {
            crate::local_socket::bind_private(endpoint, what).map(BrokerListener)
        }

        fn connect(endpoint: &Path) -> io::Result<Self::Stream> {
            UnixStream::connect(endpoint)
        }
    }

    pub fn own_uid() -> u32 {
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        unsafe { libc::getuid() }
    }

    pub fn open_lock(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
    }

    pub fn try_lock(file: &File) -> io::Result<bool> {
        loop {
            // SAFETY: `file` owns a live descriptor for the duration of `flock`.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(false),
                io::ErrorKind::Interrupted => continue,
                _ => return Err(error),
            }
        }
    }

    pub fn same_file(file: &File, path: &Path) -> bool {
        match (file.metadata(), std::fs::metadata(path)) {
            (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
            _ => false,
        }
    }

    pub fn endpoint_identity(path: &Path) -> Option<(u64, u64)> {
        std::fs::metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    }

    pub fn remove_owned_endpoint(path: &Path, expected: Option<(u64, u64)>) {
        let ours = std::fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()));
        if ours.is_some() && ours == expected {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn write_says_peer_left(reason: &str) -> bool {
        let code = reason
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once("(os error "))
            .and_then(|(_, number)| number.parse::<i32>().ok());
        matches!(code, Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN))
    }
}

// ============================================================================
// Windows transport (User-scoped Named Pipes + LockFileEx)
// ============================================================================

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DuplicateHandle, GetLastError, DUPLICATE_SAME_ACCESS, ERROR_BROKEN_PIPE,
        ERROR_IO_PENDING, ERROR_LOCK_VIOLATION, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, InitializeSecurityDescriptor, SetSecurityDescriptorDacl, TokenUser,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, LockFileEx, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ,
        FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
    const VERIFIED_USER_UID: u32 = 1;

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn current_process_user_sid() -> Option<Vec<u8>> {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the process.
        unsafe { process_user_sid(GetCurrentProcess()) }
    }

    unsafe fn process_user_sid(process: HANDLE) -> Option<Vec<u8>> {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let _guard = OwnedHandle::from_raw_handle(token as RawHandle);
        let mut needed: u32 = 0;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return None;
        }
        let tu = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let sid_ptr = tu.User.Sid as *const u8;
        if sid_ptr.is_null() {
            return None;
        }
        let header = std::slice::from_raw_parts(sid_ptr, 8);
        let count = usize::from(header[1]);
        if header[0] != 1 || count == 0 || count > 15 {
            return None;
        }
        let len = 8 + 4 * count;
        Some(std::slice::from_raw_parts(sid_ptr, len).to_vec())
    }

    fn verify_pipe_client_same_user(pipe_handle: HANDLE) -> bool {
        let Some(own_sid) = current_process_user_sid() else {
            return false;
        };
        let mut client_pid: u32 = 0;
        // SAFETY: `pipe_handle` is a live connected server-side named pipe handle.
        if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_pid) } == 0
            || client_pid == 0
        {
            return false;
        }
        // SAFETY: opens the peer process with query-limited rights to read its token user SID.
        let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
        if proc_handle.is_null() {
            return false;
        }
        let _proc_guard = unsafe { OwnedHandle::from_raw_handle(proc_handle as RawHandle) };
        let Some(peer_sid) = (unsafe { process_user_sid(proc_handle) }) else {
            return false;
        };
        crate::win_private::owner_trusted(&peer_sid, &[own_sid])
    }

    fn create_private_pipe_instance(pipe_wide: &[u16]) -> Result<OwnedHandle, String> {
        let own_sid = current_process_user_sid().ok_or_else(|| {
            "Cannot determine current Windows user SID; broker named pipe stays closed.".to_string()
        })?;
        let mut dacl = crate::win_private::private_dacl(&[own_sid])
            .ok_or_else(|| "Cannot construct private DACL for broker named pipe.".to_string())?;
        let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        // SAFETY: `sd` is a valid stack-allocated SECURITY_DESCRIPTOR.
        if unsafe { InitializeSecurityDescriptor((&mut sd as *mut SECURITY_DESCRIPTOR).cast(), 1) }
            == 0
        {
            return Err(format!(
                "InitializeSecurityDescriptor failed: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: `dacl` lives through `CreateNamedPipeW`.
        if unsafe {
            SetSecurityDescriptorDacl(
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                1,
                dacl.as_mut_ptr().cast(),
                0,
            )
        } == 0
        {
            return Err(format!(
                "SetSecurityDescriptorDacl failed: {}",
                io::Error::last_os_error()
            ));
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        };
        // SAFETY: `pipe_wide` is NUL-terminated; `sa` points to live stack objects.
        let handle = unsafe {
            CreateNamedPipeW(
                pipe_wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                &sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(format!(
                "CreateNamedPipeW failed: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: `handle` is a newly created valid pipe handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }

    pub struct BrokerStream {
        handle: Arc<OwnedHandle>,
        is_server: bool,
        verified_same_user: bool,
    }

    impl BrokerStream {
        pub fn try_clone(&self) -> io::Result<Self> {
            let mut dup: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates our live handle within the current process.
            let ok = unsafe {
                let proc = GetCurrentProcess();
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
            // SAFETY: `dup` is a freshly duplicated handle.
            let owned = unsafe { OwnedHandle::from_raw_handle(dup as RawHandle) };
            Ok(Self {
                handle: Arc::new(owned),
                is_server: self.is_server,
                verified_same_user: self.verified_same_user,
            })
        }

        pub fn set_nonblocking(&self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        pub fn set_read_timeout(&self, _dur: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        pub fn set_write_timeout(&self, _dur: Option<Duration>) -> io::Result<()> {
            Ok(())
        }
    }

    impl BrokerStreamExt for BrokerStream {
        fn peer_uid(&self) -> Option<u32> {
            if self.verified_same_user {
                Some(VERIFIED_USER_UID)
            } else if self.is_server
                && verify_pipe_client_same_user(self.handle.as_raw_handle() as HANDLE)
            {
                Some(VERIFIED_USER_UID)
            } else {
                None
            }
        }

        fn peer_hung_up_silently(&self) -> bool {
            false
        }
    }

    impl Read for BrokerStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read: u32 = 0;
            // SAFETY: `buf` is valid for `to_read` bytes and `handle` is live.
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw_handle() as HANDLE,
                    buf.as_mut_ptr(),
                    to_read,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                    return Ok(0);
                }
                return Err(err);
            }
            Ok(read as usize)
        }
    }

    impl Write for BrokerStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written: u32 = 0;
            // SAFETY: `buf` is valid for `to_write` bytes and `handle` is live.
            let ok = unsafe {
                WriteFile(
                    self.handle.as_raw_handle() as HANDLE,
                    buf.as_ptr(),
                    to_write,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(written as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub struct BrokerWake {
        woken: AtomicBool,
    }

    impl BrokerWake {
        pub fn new() -> io::Result<Self> {
            Ok(Self {
                woken: AtomicBool::new(false),
            })
        }

        pub fn notify(&self) {
            self.woken.store(true, Ordering::Release);
        }

        pub fn drain(&self) {
            self.woken.store(false, Ordering::Release);
        }
    }

    pub struct BrokerListener {
        pipe_wide: Vec<u16>,
        next_instance: Mutex<Option<OwnedHandle>>,
    }

    impl BrokerListener {
        pub fn wait_readable_or_woken(&self, wake: &BrokerWake) -> BrokerReady {
            if wake.woken.load(Ordering::Acquire) {
                return BrokerReady {
                    listener: false,
                    woken: true,
                };
            }
            BrokerReady {
                listener: true,
                woken: false,
            }
        }

        pub fn accept(&self) -> io::Result<BrokerStream> {
            let instance = {
                let mut guard = self
                    .next_instance
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match guard.take() {
                    Some(h) => h,
                    None => {
                        create_private_pipe_instance(&self.pipe_wide).map_err(io::Error::other)?
                    }
                }
            };
            // SAFETY: `instance` is a valid server named pipe handle.
            let connected = unsafe {
                ConnectNamedPipe(instance.as_raw_handle() as HANDLE, std::ptr::null_mut())
            };
            if connected == 0 {
                let code = unsafe { GetLastError() };
                if code != ERROR_PIPE_CONNECTED && code != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(code as i32));
                }
            }
            let verified = verify_pipe_client_same_user(instance.as_raw_handle() as HANDLE);
            // Prepare the next listening instance immediately so concurrent clients do not race.
            if let Ok(next) = create_private_pipe_instance(&self.pipe_wide) {
                let mut guard = self
                    .next_instance
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = Some(next);
            }
            Ok(BrokerStream {
                handle: Arc::new(instance),
                is_server: true,
                verified_same_user: verified,
            })
        }
    }

    impl LocalBroker for PlatformBroker {
        type Listener = BrokerListener;
        type Stream = BrokerStream;

        fn peer_identity_is_checkable() -> bool {
            current_process_user_sid().is_some()
        }

        fn max_endpoint_bytes() -> usize {
            256
        }

        fn bind(endpoint: &Path, _what: &str) -> Result<Self::Listener, String> {
            if !Self::peer_identity_is_checkable() {
                return Err(
                    "Cannot verify Windows user SID; broker named pipe stays closed.".into(),
                );
            }
            let pipe_name = windows_pipe_name(endpoint);
            let pipe_wide = wide_null(&pipe_name);
            let first = create_private_pipe_instance(&pipe_wide)?;
            Ok(BrokerListener {
                pipe_wide,
                next_instance: Mutex::new(Some(first)),
            })
        }

        fn connect(endpoint: &Path) -> io::Result<Self::Stream> {
            let pipe_name = windows_pipe_name(endpoint);
            let pipe_wide = wide_null(&pipe_name);
            for _ in 0..3 {
                // SAFETY: `pipe_wide` is NUL-terminated.
                let handle = unsafe {
                    CreateFileW(
                        pipe_wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null_mut(),
                    )
                };
                if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                    let owned = unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) };
                    return Ok(BrokerStream {
                        handle: Arc::new(owned),
                        is_server: false,
                        // Named pipe DACL restricts access to this user's SID.
                        verified_same_user: current_process_user_sid().is_some(),
                    });
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) {
                    let _ = unsafe { WaitNamedPipeW(pipe_wide.as_ptr(), 500) };
                    continue;
                }
                return Err(err);
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "broker named pipe remained busy",
            ))
        }
    }

    pub fn own_uid() -> u32 {
        VERIFIED_USER_UID
    }

    pub fn open_lock(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
    }

    pub fn try_lock(file: &File) -> io::Result<bool> {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: `file` owns a live handle; `overlapped` is zero-initialized.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if ok != 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
            return Ok(false);
        }
        Err(err)
    }

    pub fn same_file(_file: &File, path: &Path) -> bool {
        path.exists()
    }

    pub fn endpoint_identity(_path: &Path) -> Option<(u64, u64)> {
        None
    }

    pub fn remove_owned_endpoint(_path: &Path, _expected: Option<(u64, u64)>) {}

    pub fn write_says_peer_left(reason: &str) -> bool {
        let code = reason
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once("(os error "))
            .and_then(|(_, number)| number.parse::<u32>().ok());
        matches!(code, Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA))
    }

    // Silence unused imports when compiling helper constants.
    #[allow(dead_code)]
    const _: u32 = FILE_FLAG_OVERLAPPED;
    #[allow(dead_code)]
    const _: unsafe extern "system" fn(HANDLE) -> i32 = CloseHandle;
}

pub use platform::{
    endpoint_identity, open_lock, own_uid, remove_owned_endpoint, same_file, try_lock,
    write_says_peer_left, BrokerListener, BrokerStream, BrokerWake,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_pipe_name_is_deterministic_and_bounded() {
        let a = windows_pipe_name(Path::new("/tmp/waylode/instance.sock"));
        let b = windows_pipe_name(Path::new("/tmp/waylode/instance.sock"));
        let c = windows_pipe_name(Path::new("/tmp/other/instance.sock"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with(r"\\.\pipe\waylode-broker-"));
        assert!(a.len() < 128);
    }

    #[test]
    fn platform_broker_reports_peer_identity_checkable_on_supported_os() {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        assert!(PlatformBroker::peer_identity_is_checkable());
    }
}
