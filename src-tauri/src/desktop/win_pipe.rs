//! User-ACL Windows Named Pipe transport for [`super::instance`].
//!
//! Every pipe instance is created with:
//! - `PIPE_REJECT_REMOTE_CLIENTS` (strictly local, never reachable over SMB);
//! - a protected `SECURITY_DESCRIPTOR` DACL built via [`crate::win_private::private_acl`]
//!   granting access only to this process's user SIDs and `SYSTEM`;
//! - `FILE_FLAG_FIRST_PIPE_INSTANCE` on the initial bind so two owners cannot
//!   share the same pipe name.
//!
//! Clients verify the opened pipe handle's security descriptor via
//! [`crate::win_private::sys::of_handle`] before reading a greeting or sending
//! any request.

use sha2::{Digest, Sha256};
use std::path::Path;

/// Deterministic local Windows named-pipe path for a canonical profile directory.
pub(crate) fn pipe_name_for_dir(dir: &Path) -> String {
    let normalized = dir.to_string_lossy().to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-ipc-{hex}")
}

#[cfg(windows)]
pub(crate) mod sys {
    use std::ffi::c_void;
    use std::io::{Error, ErrorKind, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;

    const ERROR_IO_PENDING: u32 = 997;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_NO_DATA: u32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: u32 = 233;

    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    const INFINITE: u32 = 0xFFFF_FFFF;

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const PIPE_BUF_SIZE: u32 = 64 * 1024;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(sd: *mut c_void, revision: u32) -> i32;
        fn SetSecurityDescriptorDacl(
            sd: *mut c_void,
            dacl_present: i32,
            dacl: *mut c_void,
            dacl_defaulted: i32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buf_size: u32,
            in_buf_size: u32,
            default_timeout: u32,
            security_attributes: *const SecurityAttributes,
        ) -> Handle;
        fn ConnectNamedPipe(pipe: Handle, overlapped: *mut Overlapped) -> i32;
        fn CreateFileW(
            name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *const SecurityAttributes,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: Handle,
        ) -> Handle;
        fn WaitNamedPipeW(name: *const u16, timeout_ms: u32) -> i32;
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
        fn FlushFileBuffers(file: Handle) -> i32;
        fn PeekNamedPipe(
            pipe: Handle,
            buffer: *mut u8,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_avail: *mut u32,
            bytes_left_this_message: *mut u32,
        ) -> i32;
        fn GetOverlappedResult(
            file: Handle,
            overlapped: *mut Overlapped,
            transferred: *mut u32,
            wait: i32,
        ) -> i32;
        fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> i32;
        fn CreateEventW(
            security_attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, timeout_ms: u32) -> u32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const Handle,
            wait_all: i32,
            timeout_ms: u32,
        ) -> u32;
        fn DuplicateHandle(
            source_process: Handle,
            source_handle: Handle,
            target_process: Handle,
            target_handle: *mut Handle,
            desired_access: u32,
            inherit_handle: i32,
            options: u32,
        ) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    struct OwnedHandle(Handle);

    // SAFETY: Windows kernel handles (named pipes and events) are thread-safe
    // OS objects and may be sent or shared across threads.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> Handle {
            self.0
        }

        fn try_duplicate(&self) -> std::io::Result<Self> {
            let mut dup: Handle = std::ptr::null_mut();
            let proc = unsafe { GetCurrentProcess() };
            let ok = unsafe {
                DuplicateHandle(proc, self.0, proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
            };
            if ok == 0 || dup.is_null() || dup == INVALID_HANDLE_VALUE {
                Err(Error::last_os_error())
            } else {
                Ok(Self(dup))
            }
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    fn create_event(manual_reset: bool) -> std::io::Result<OwnedHandle> {
        let h = unsafe {
            CreateEventW(
                std::ptr::null(),
                i32::from(manual_reset),
                0,
                std::ptr::null(),
            )
        };
        if h.is_null() {
            Err(Error::last_os_error())
        } else {
            Ok(OwnedHandle(h))
        }
    }

    fn create_private_pipe_instance(name_wide: &[u16], first: bool) -> Result<OwnedHandle, String> {
        let mine = crate::sysload::winproc::sys::own_token_sids();
        if mine.is_empty() {
            return Err("this process's own user SID could not be read".into());
        }
        let mut sids: Vec<&[u8]> = mine.iter().map(Vec::as_slice).collect();
        sids.push(&crate::win_private::SYSTEM_SID);
        let mut acl = crate::win_private::private_acl(&sids);

        // `SECURITY_DESCRIPTOR_MIN_LENGTH` is 40 bytes on 64-bit Windows; 64 bytes
        // of u64-aligned storage comfortably holds it on every Windows target.
        let mut sd = [0u64; 8];
        if unsafe {
            InitializeSecurityDescriptor(sd.as_mut_ptr().cast(), SECURITY_DESCRIPTOR_REVISION)
        } == 0
        {
            return Err(format!(
                "InitializeSecurityDescriptor failed: {}",
                Error::last_os_error()
            ));
        }
        if unsafe {
            SetSecurityDescriptorDacl(sd.as_mut_ptr().cast(), 1, acl.as_mut_ptr().cast(), 0)
        } == 0
        {
            return Err(format!(
                "SetSecurityDescriptorDacl failed: {}",
                Error::last_os_error()
            ));
        }

        let sa = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: sd.as_mut_ptr().cast(),
            inherit_handle: 0,
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let handle = unsafe {
            CreateNamedPipeW(
                name_wide.as_ptr(),
                open_mode,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUF_SIZE,
                PIPE_BUF_SIZE,
                0,
                &sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(format!(
                "CreateNamedPipeW failed: {}",
                Error::last_os_error()
            ));
        }
        Ok(OwnedHandle(handle))
    }

    pub(crate) struct WinWake {
        event: Arc<OwnedHandle>,
    }

    impl WinWake {
        pub(crate) fn notify(&self) {
            unsafe {
                SetEvent(self.event.raw());
            }
        }
    }

    pub(crate) struct WinPipeListener {
        name_wide: Vec<u16>,
        stop_event: Arc<OwnedHandle>,
        pending: Option<OwnedHandle>,
    }

    impl WinPipeListener {
        pub(crate) fn bind_private(pipe_name: &str) -> Result<(Self, Arc<WinWake>), String> {
            let name_wide = wide(pipe_name);
            let stop_event =
                Arc::new(create_event(true).map_err(|e| format!("cannot create stop event: {e}"))?);
            let first = create_private_pipe_instance(&name_wide, true)?;
            let wake = Arc::new(WinWake {
                event: Arc::clone(&stop_event),
            });
            Ok((
                Self {
                    name_wide,
                    stop_event,
                    pending: Some(first),
                },
                wake,
            ))
        }

        /// Waits for the next client connection or returns `None` once woken for shutdown.
        pub(crate) fn accept_or_stop(
            &mut self,
            closing: &AtomicBool,
        ) -> Option<std::io::Result<WinPipeStream>> {
            if closing.load(Ordering::Acquire) {
                return None;
            }
            let pipe = match self.pending.take() {
                Some(h) => h,
                None => match create_private_pipe_instance(&self.name_wide, false) {
                    Ok(h) => h,
                    Err(msg) => return Some(Err(Error::other(msg))),
                },
            };
            let connect_event = match create_event(true) {
                Ok(ev) => ev,
                Err(e) => return Some(Err(e)),
            };
            let mut ov = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                event: connect_event.raw(),
            };
            let rc = unsafe { ConnectNamedPipe(pipe.raw(), &mut ov) };
            let connected = if rc != 0 {
                true
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    true
                } else if err == ERROR_IO_PENDING {
                    let handles = [connect_event.raw(), self.stop_event.raw()];
                    let waited =
                        unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if waited == WAIT_OBJECT_0 {
                        let mut dummy = 0u32;
                        unsafe { GetOverlappedResult(pipe.raw(), &mut ov, &mut dummy, 0) != 0 }
                    } else {
                        unsafe {
                            CancelIoEx(pipe.raw(), &mut ov);
                        }
                        let mut dummy = 0u32;
                        let _ = unsafe { GetOverlappedResult(pipe.raw(), &mut ov, &mut dummy, 1) };
                        return None;
                    }
                } else {
                    return Some(Err(Error::from_raw_os_error(err as i32)));
                }
            };
            if !connected || closing.load(Ordering::Acquire) {
                return None;
            }
            // Prepare the next listening instance immediately so concurrent clients
            // do not see ERROR_FILE_NOT_FOUND between accepts.
            if let Ok(next) = create_private_pipe_instance(&self.name_wide, false) {
                self.pending = Some(next);
            }
            Some(Ok(WinPipeStream {
                handle: pipe,
                read_timeout: None,
                write_timeout: None,
            }))
        }
    }

    pub(crate) struct WinPipeStream {
        handle: OwnedHandle,
        read_timeout: Option<Duration>,
        write_timeout: Option<Duration>,
    }

    impl WinPipeStream {
        pub(crate) fn connect(pipe_name: &str, timeout: Duration) -> std::io::Result<Self> {
            let name_wide = wide(pipe_name);
            let started = Instant::now();
            loop {
                let handle = unsafe {
                    CreateFileW(
                        name_wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED,
                        std::ptr::null_mut(),
                    )
                };
                if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                    let owned = OwnedHandle(handle);
                    // Verify the pipe server belongs to this user before exchanging any data.
                    let private = crate::win_private::sys::of_handle(owned.raw())
                        .is_some_and(|sec| sec.private_to_me());
                    if !private {
                        return Err(Error::new(
                            ErrorKind::PermissionDenied,
                            "the IPC pipe is not private to this user",
                        ));
                    }
                    return Ok(Self {
                        handle: owned,
                        read_timeout: None,
                        write_timeout: None,
                    });
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_BUSY {
                    let remaining = timeout.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        return Err(Error::new(ErrorKind::TimedOut, "named pipe busy"));
                    }
                    let ms = u32::try_from(remaining.as_millis().max(1)).unwrap_or(u32::MAX - 1);
                    let _ = unsafe { WaitNamedPipeW(name_wide.as_ptr(), ms) };
                    continue;
                }
                return Err(Error::from_raw_os_error(err as i32));
            }
        }

        pub(crate) fn try_clone(&self) -> std::io::Result<Self> {
            Ok(Self {
                handle: self.handle.try_duplicate()?,
                read_timeout: self.read_timeout,
                write_timeout: self.write_timeout,
            })
        }

        pub(crate) fn set_read_timeout(
            &mut self,
            timeout: Option<Duration>,
        ) -> std::io::Result<()> {
            self.read_timeout = timeout;
            Ok(())
        }

        pub(crate) fn set_write_timeout(
            &mut self,
            timeout: Option<Duration>,
        ) -> std::io::Result<()> {
            self.write_timeout = timeout;
            Ok(())
        }

        pub(crate) fn peer_hung_up_silently(&self) -> bool {
            let mut avail = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    self.handle.raw(),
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
                unsafe { GetLastError() },
                ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
            )
        }

        fn wait_overlapped(
            &self,
            ov: &mut Overlapped,
            event: &OwnedHandle,
            timeout: Option<Duration>,
        ) -> std::io::Result<usize> {
            let ms = timeout
                .map(|d| u32::try_from(d.as_millis().max(1)).unwrap_or(u32::MAX - 1))
                .unwrap_or(INFINITE);
            let waited = unsafe { WaitForSingleObject(event.raw(), ms) };
            if waited == WAIT_OBJECT_0 {
                let mut transferred = 0u32;
                if unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut transferred, 0) } != 0 {
                    Ok(transferred as usize)
                } else {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_BROKEN_PIPE {
                        Ok(0)
                    } else {
                        Err(Error::from_raw_os_error(err as i32))
                    }
                }
            } else if waited == WAIT_TIMEOUT {
                unsafe {
                    CancelIoEx(self.handle.raw(), ov);
                }
                let mut dummy = 0u32;
                let _ = unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut dummy, 1) };
                Err(Error::new(ErrorKind::TimedOut, "named pipe I/O timed out"))
            } else {
                Err(Error::last_os_error())
            }
        }
    }

    impl Read for WinPipeStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let event = create_event(true)?;
            let mut ov = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                event: event.raw(),
            };
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            let rc =
                unsafe { ReadFile(self.handle.raw(), buf.as_mut_ptr(), len, &mut read, &mut ov) };
            if rc != 0 {
                return Ok(read as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_BROKEN_PIPE {
                return Ok(0);
            }
            if err == ERROR_IO_PENDING {
                return self.wait_overlapped(&mut ov, &event, self.read_timeout);
            }
            Err(Error::from_raw_os_error(err as i32))
        }
    }

    impl Write for WinPipeStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let event = create_event(true)?;
            let mut ov = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                event: event.raw(),
            };
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written = 0u32;
            let rc =
                unsafe { WriteFile(self.handle.raw(), buf.as_ptr(), len, &mut written, &mut ov) };
            if rc != 0 {
                return Ok(written as usize);
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                return self.wait_overlapped(&mut ov, &event, self.write_timeout);
            }
            Err(Error::from_raw_os_error(err as i32))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            let ok = unsafe { FlushFileBuffers(self.handle.raw()) };
            if ok != 0 {
                Ok(())
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED {
                    Ok(())
                } else {
                    Err(Error::from_raw_os_error(err as i32))
                }
            }
        }
    }

    pub(crate) fn write_says_peer_left(reason: &str) -> bool {
        let code = reason
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once("(os error "))
            .and_then(|(_, number)| number.parse::<u32>().ok());
        matches!(
            code,
            Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_is_deterministic_and_local_named_pipe_prefixed() {
        let a = pipe_name_for_dir(Path::new(r"C:\Users\Alice\AppData\Roaming\Waylode"));
        let b = pipe_name_for_dir(Path::new(r"c:\users\alice\appdata\roaming\waylode"));
        assert_eq!(a, b, "Windows paths are case-insensitive");
        assert!(a.starts_with(r"\\.\pipe\waylode-ipc-"), "{a}");
        assert_eq!(a.len(), r"\\.\pipe\waylode-ipc-".len() + 32);
    }
}
