//! Cross-platform local IPC transport shared by `wayloded`, `waylode`,
//! `waylode-mcp`, and `waylode-hook`.
//!
//! - **Unix (macOS & Linux)**: private `0600` Unix domain socket inside a
//!   `0700` symlink-checked directory (`crate::local_socket::bind_private`),
//!   verifying `peer_uid == getuid()` on every accepted connection.
//! - **Windows**: Named Pipe (`\\.\pipe\waylode-<hash>-<name>`) created with
//!   `PIPE_REJECT_REMOTE_CLIENTS` and a protected DACL restricting access to
//!   the current user's token SIDs, Administrators, and SYSTEM (built via
//!   `crate::win_private::private_acl`).

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Derives a deterministic, per-profile Windows Named Pipe path from a
/// filesystem endpoint path (e.g. `<config_dir>/control-plane.sock` ->
/// `\\.\pipe\waylode-<16-hex>-control-plane`).
///
/// Pure function so it is tested on every platform, not only Windows.
pub fn pipe_name_for_path(path: &Path) -> String {
    let mut hasher = Sha256::new();
    let canonical_or_raw = std::fs::canonicalize(path.parent().unwrap_or(path))
        .unwrap_or_else(|_| path.parent().unwrap_or(path).to_path_buf());
    hasher.update(canonical_or_raw.to_string_lossy().as_bytes());
    hasher.update(b"|");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ipc")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect::<String>();
    hasher.update(stem.as_bytes());
    let digest = hasher.finalize();
    let hex_prefix: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\waylode-{hex_prefix}-{stem}")
}

/// Reads a single newline-terminated JSON frame up to `max_bytes`.
pub fn read_json_line(
    stream: &mut LocalStream,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let _ = stream.set_read_timeout(Some(timeout));
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if byte[0] == b'\r' {
                    continue;
                }
                buf.push(byte[0]);
                if buf.len() > max_bytes {
                    return Err("oversized".into());
                }
            }
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    Ok(buf)
}

/// Writes a single newline-terminated JSON value and flushes.
pub fn write_json_line(stream: &mut LocalStream, value: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| format!("encode failed: {e}"))?;
    line.push('\n');
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write failed: {e}"))
}

/* ── Unix implementation (macOS & Linux) ─────────────────────────────────── */

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;

    pub struct WakeHandle {
        inner: Arc<crate::local_socket::Wake>,
    }

    impl WakeHandle {
        pub fn notify(&self) {
            self.inner.notify();
        }
    }

    impl Clone for WakeHandle {
        fn clone(&self) -> Self {
            Self {
                inner: self.inner.clone(),
            }
        }
    }

    pub struct LocalListener {
        path: PathBuf,
        listener: UnixListener,
        wake: Arc<crate::local_socket::Wake>,
        own_uid: u32,
    }

    impl LocalListener {
        pub fn bind(path: &Path, what: &str) -> Result<Self, String> {
            let listener = crate::local_socket::bind_private(path, what)?;
            let wake = Arc::new(
                crate::local_socket::Wake::new()
                    .map_err(|e| format!("could not create {what} wake pipe: {e}"))?,
            );
            // SAFETY: `getuid` has no preconditions and cannot fail.
            let own_uid = unsafe { libc::getuid() };
            Ok(Self {
                path: path.to_path_buf(),
                listener,
                wake,
                own_uid,
            })
        }

        pub fn wake_handle(&self) -> WakeHandle {
            WakeHandle {
                inner: self.wake.clone(),
            }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        /// Waits up to `timeout` (or indefinitely when `None`) for a same-UID
        /// peer connection or a wake notification.
        ///
        /// Returns:
        /// - `Ok(Some(stream))` when a verified same-UID peer connected.
        /// - `Ok(None)` when woken, timed out, or a non-matching peer was rejected.
        pub fn accept_within(&self, timeout: Option<Duration>) -> io::Result<Option<LocalStream>> {
            let ready = crate::local_socket::wait_readable_or_woken_within(
                self.listener.as_raw_fd(),
                self.wake.reader_fd(),
                timeout,
            );
            if ready.woken {
                self.wake.drain();
            }
            if !ready.listener {
                return Ok(None);
            }
            match crate::procguard::with_inheritance_lock(|| self.listener.accept()) {
                Ok((stream, _)) => {
                    if crate::local_socket::peer_uid(&stream) != Some(self.own_uid) {
                        return Ok(None);
                    }
                    let _ = stream.set_nonblocking(false);
                    Ok(Some(LocalStream { inner: stream }))
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e),
            }
        }

        pub fn cleanup(&self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    impl Drop for LocalListener {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    pub struct LocalStream {
        inner: UnixStream,
    }

    impl LocalStream {
        pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            self.inner.set_read_timeout(dur)
        }

        pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            self.inner.set_write_timeout(dur)
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(Self {
                inner: self.inner.try_clone()?,
            })
        }

        pub fn peer_hung_up_silently(&self) -> bool {
            crate::local_socket::peer_hung_up_silently(&self.inner)
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.inner.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    pub fn connect(path: &Path, timeout: Duration) -> io::Result<LocalStream> {
        let stream = crate::procguard::with_inheritance_lock(|| UnixStream::connect(path))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        Ok(LocalStream { inner: stream })
    }
}

/* ── Windows implementation (Named Pipes with current-user DACL) ─────────── */

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const INVALID_HANDLE_VALUE: isize = -1;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_BROKEN_PIPE: i32 = 109;
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer_size: u32,
            in_buffer_size: u32,
            default_time_out: u32,
            security_attributes: *const SecurityAttributes,
        ) -> RawHandle;
        fn ConnectNamedPipe(named_pipe: RawHandle, overlapped: *mut c_void) -> i32;
        fn WaitNamedPipeW(named_pipe_name: *const u16, timeout: u32) -> i32;
        fn PeekNamedPipe(
            named_pipe: RawHandle,
            buffer: *mut c_void,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_avail: *mut u32,
            bytes_left_this_message: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: RawHandle) -> i32;
        fn DuplicateHandle(
            source_process: RawHandle,
            source_handle: RawHandle,
            target_process: RawHandle,
            target_handle: *mut RawHandle,
            desired_access: u32,
            inherit_handle: i32,
            options: u32,
        ) -> i32;
        fn GetCurrentProcess() -> RawHandle;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(sd: *mut c_void, revision: u32) -> i32;
        fn SetSecurityDescriptorDacl(
            sd: *mut c_void,
            dacl_present: i32,
            dacl: *const c_void,
            dacl_defaulted: i32,
        ) -> i32;
    }

    fn wide_str(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    fn create_private_pipe_instance(pipe_name: &str) -> io::Result<File> {
        let mut sids_owned = crate::sysload::winproc::sys::own_token_sids();
        if sids_owned.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "could not resolve current user SIDs for private Named Pipe DACL",
            ));
        }
        let mut sid_slices: Vec<&[u8]> = sids_owned.iter().map(Vec::as_slice).collect();
        sid_slices.push(&crate::win_private::SYSTEM_SID);
        sid_slices.push(&crate::win_private::ADMINISTRATORS_SID);
        let dacl = crate::win_private::private_acl(&sid_slices);
        let _ = &mut sids_owned;

        // SECURITY_DESCRIPTOR is at most 40 bytes on 64-bit Windows; 64 bytes is ample.
        let mut sd = [0u64; 8];
        let sd_ptr = sd.as_mut_ptr().cast::<c_void>();
        // SAFETY: `sd` is an 8-byte-aligned 64-byte buffer valid for the calls below.
        if unsafe { InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dacl` is a valid DWORD-aligned ACL built by `win_private::private_acl`.
        if unsafe { SetSecurityDescriptorDacl(sd_ptr, 1, dacl.as_ptr().cast(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let sa = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: sd_ptr,
            inherit_handle: 0,
        };
        let wide = wide_str(pipe_name);
        // SAFETY: `wide` is NUL-terminated UTF-16 and `sa` points to live `sd` + `dacl`.
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                5_000,
                &sa,
            )
        };
        if handle as isize == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `handle` is a newly created valid Windows kernel handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub struct WakeHandle {
        pipe_name: String,
        woken: Arc<AtomicBool>,
    }

    impl WakeHandle {
        pub fn notify(&self) {
            self.woken.store(true, Ordering::SeqCst);
            // Connect briefly to unblock any pending `ConnectNamedPipe`.
            let _ = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.pipe_name);
        }
    }

    impl Clone for WakeHandle {
        fn clone(&self) -> Self {
            Self {
                pipe_name: self.pipe_name.clone(),
                woken: self.woken.clone(),
            }
        }
    }

    pub struct LocalListener {
        path: PathBuf,
        pipe_name: String,
        woken: Arc<AtomicBool>,
    }

    impl LocalListener {
        pub fn bind(path: &Path, what: &str) -> Result<Self, String> {
            let pipe_name = pipe_name_for_path(path);
            // Verify we can construct a private pipe instance right now.
            let probe = create_private_pipe_instance(&pipe_name)
                .map_err(|e| format!("could not bind {what} ({pipe_name}): {e}"))?;
            drop(probe);
            Ok(Self {
                path: path.to_path_buf(),
                pipe_name,
                woken: Arc::new(AtomicBool::new(false)),
            })
        }

        pub fn wake_handle(&self) -> WakeHandle {
            WakeHandle {
                pipe_name: self.pipe_name.clone(),
                woken: self.woken.clone(),
            }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn accept_within(&self, _timeout: Option<Duration>) -> io::Result<Option<LocalStream>> {
            if self.woken.swap(false, Ordering::SeqCst) {
                return Ok(None);
            }
            let file = create_private_pipe_instance(&self.pipe_name)?;
            // SAFETY: `file` owns a live named pipe server handle.
            let ok = unsafe { ConnectNamedPipe(file.as_raw_handle(), std::ptr::null_mut()) };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
                    return Err(err);
                }
            }
            if self.woken.swap(false, Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(Some(LocalStream { file }))
        }

        pub fn cleanup(&self) {}
    }

    pub struct LocalStream {
        file: File,
    }

    impl LocalStream {
        pub fn set_read_timeout(&self, _dur: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        pub fn set_write_timeout(&self, _dur: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            let mut dup: RawHandle = std::ptr::null_mut();
            // SAFETY: duplicates our live handle within the current process.
            let proc = unsafe { GetCurrentProcess() };
            let ok = unsafe {
                DuplicateHandle(
                    proc,
                    self.file.as_raw_handle(),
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
            // SAFETY: `dup` is a freshly duplicated owned kernel handle.
            Ok(Self {
                file: unsafe { File::from_raw_handle(dup) },
            })
        }

        pub fn peer_hung_up_silently(&self) -> bool {
            let mut avail = 0u32;
            // SAFETY: `self.file` is a valid pipe handle; null output pointers are permitted.
            let ok = unsafe {
                PeekNamedPipe(
                    self.file.as_raw_handle(),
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
            io::Error::last_os_error().raw_os_error() == Some(ERROR_BROKEN_PIPE)
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.file.read(buf)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.file.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    pub fn connect(path: &Path, timeout: Duration) -> io::Result<LocalStream> {
        let pipe_name = pipe_name_for_path(path);
        let wide = wide_str(&pipe_name);
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                Ok(file) => return Ok(LocalStream { file }),
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(err);
                    }
                    let wait_ms = u32::try_from(remaining.as_millis())
                        .unwrap_or(1_000)
                        .min(250);
                    // SAFETY: `wide` is NUL-terminated UTF-16.
                    let _ = unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms) };
                }
                Err(err) => return Err(err),
            }
        }
    }
}

pub use imp::{connect, LocalListener, LocalStream, WakeHandle};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pipe_name_is_deterministic_and_scoped_by_directory() {
        let p1 = Path::new("/tmp/profile-a/control-plane.sock");
        let p2 = Path::new("/tmp/profile-a/control-plane.sock");
        let p3 = Path::new("/tmp/profile-b/control-plane.sock");
        let p4 = Path::new("/tmp/profile-a/approval-broker.sock");

        let n1 = pipe_name_for_path(p1);
        let n2 = pipe_name_for_path(p2);
        let n3 = pipe_name_for_path(p3);
        let n4 = pipe_name_for_path(p4);

        assert!(n1.starts_with(r"\\.\pipe\waylode-"), "{n1}");
        assert!(n1.ends_with("-control-plane"), "{n1}");
        assert_eq!(n1, n2);
        assert_ne!(n1, n3);
        assert_ne!(n1, n4);
    }

    #[test]
    fn local_ipc_roundtrips_json_lines_and_wakes_cleanly() {
        let dir = tempfile::Builder::new()
            .prefix("gp-ipc-")
            .tempdir()
            .unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let sock = base.join("test-cp.sock");

        let listener = LocalListener::bind(&sock, "test control plane").unwrap();
        let wake = listener.wake_handle();
        let server = std::thread::spawn(move || {
            let mut stream = listener
                .accept_within(Some(Duration::from_secs(2)))
                .unwrap()
                .expect("client connection");
            let raw = read_json_line(&mut stream, 4096, Duration::from_secs(2)).unwrap();
            let req: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(req["ping"], json!("hello"));
            write_json_line(&mut stream, &json!({"ok": true, "pong": "world"})).unwrap();
            // Second accept returns None when woken.
            let second = listener
                .accept_within(Some(Duration::from_secs(2)))
                .unwrap();
            assert!(second.is_none());
        });

        let mut client = connect(&sock, Duration::from_secs(2)).unwrap();
        write_json_line(&mut client, &json!({"ping": "hello"})).unwrap();
        let raw = read_json_line(&mut client, 4096, Duration::from_secs(2)).unwrap();
        let resp: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(resp["pong"], json!("world"));
        drop(client);

        wake.notify();
        server.join().unwrap();
    }
}
