//! Cross-platform user-private local IPC transport for the checkpoint daemon.
//!
//! * **Unix (macOS, Linux):** Unix domain socket bound via
//!   [`crate::local_socket::bind_private`] (`0700` symlink-free directory,
//!   `0600` socket) with per-connection UID peer-credential verification
//!   (`getpeereid` on macOS/BSD, `SO_PEERCRED` on Linux) before reading a byte.
//! * **Windows:** User-private named pipe (`\\.\pipe\waylode-checkpointd-<hash>`)
//!   created with a protected DACL granting access only to this user's token
//!   SIDs and `SYSTEM` (built via [`crate::win_private::private_acl`]) and
//!   `PIPE_REJECT_REMOTE_CLIENTS`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::protocol::{MAX_FRAME, SOCKET_FILE};

/// Reads one bounded NDJSON line (up to `MAX_FRAME` bytes) from `reader`.
pub fn read_line_bounded(reader: &mut impl Read) -> Result<Option<String>, String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if buf.len() >= MAX_FRAME {
                    return Err("frame exceeds maximum size".into());
                }
                buf.push(byte[0]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("frame is not valid UTF-8: {e}"))
}

/// Writes one JSON frame terminated by `\n` and flushes.
pub fn write_frame(writer: &mut impl Write, value: &impl serde::Serialize) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| format!("encode failed: {e}"))?;
    if line.len() > MAX_FRAME {
        return Err("encoded frame exceeds maximum size".into());
    }
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|e| format!("write failed: {e}"))
}

/// Computes the deterministic Windows named-pipe path for `dir`.
///
/// Exposed on all platforms so its determinism and format are unit-tested
/// everywhere.
pub fn windows_pipe_name(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\waylode-checkpointd-{hex}")
}

/// Returns the Unix socket path inside `dir`.
pub fn unix_socket_path(dir: &Path) -> PathBuf {
    dir.join(SOCKET_FILE)
}

// ── Unix transport (macOS & Linux) ──────────────────────────────────────────

#[cfg(unix)]
pub mod platform {
    use super::*;
    use crate::local_socket::{self, Wake};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    use std::sync::atomic::{AtomicBool, Ordering};

    pub type Stream = UnixStream;

    pub struct Listener {
        inner: UnixListener,
        path: PathBuf,
        wake: Wake,
        expected_uid: u32,
        cleaned: AtomicBool,
    }

    pub enum AcceptResult {
        Connected(Stream),
        Woken,
        Timeout,
    }

    impl Listener {
        pub fn bind(dir: &Path) -> Result<Self, String> {
            let path = unix_socket_path(dir);
            let inner = local_socket::bind_private(&path, "checkpoint daemon socket")?;
            let wake = Wake::new().map_err(|e| format!("cannot create wake pipe: {e}"))?;
            // SAFETY: `geteuid` is always safe and takes no arguments.
            let expected_uid = unsafe { libc::geteuid() };
            Ok(Self {
                inner,
                path,
                wake,
                expected_uid,
                cleaned: AtomicBool::new(false),
            })
        }

        pub fn notify_wake(&self) {
            self.wake.notify();
        }

        /// Waits up to `timeout` for a same-UID connection or a wake signal.
        pub fn accept_within(&self, timeout: Duration) -> Result<AcceptResult, String> {
            let ready = local_socket::wait_readable_or_woken_within(
                self.inner.as_raw_fd(),
                self.wake.reader_fd(),
                Some(timeout),
            );
            if ready.woken {
                self.wake.drain();
                return Ok(AcceptResult::Woken);
            }
            if !ready.listener {
                return Ok(AcceptResult::Timeout);
            }
            match self.inner.accept() {
                Ok((stream, _addr)) => {
                    // Authenticate peer UID before reading a single byte.
                    match local_socket::peer_uid(&stream) {
                        Some(uid) if uid == self.expected_uid => {
                            let _ = stream.set_nonblocking(false);
                            Ok(AcceptResult::Connected(stream))
                        }
                        other => {
                            log::warn!(
                                target: "checkpoint_daemon",
                                "refused checkpoint connection from uid {other:?} (expected {})",
                                self.expected_uid
                            );
                            drop(stream);
                            Ok(AcceptResult::Timeout)
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(AcceptResult::Timeout),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(AcceptResult::Timeout),
                Err(e) => Err(format!("accept failed: {e}")),
            }
        }

        pub fn cleanup(&self) {
            if !self.cleaned.swap(true, Ordering::AcqRel) {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    pub fn set_stream_timeouts(stream: &Stream, timeout: Duration) -> Result<(), String> {
        let bounded = timeout.max(Duration::from_millis(1));
        stream
            .set_read_timeout(Some(bounded))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        stream
            .set_write_timeout(Some(bounded))
            .map_err(|e| format!("set_write_timeout: {e}"))?;
        Ok(())
    }

    pub fn connect(dir: &Path, timeout: Duration) -> Result<Stream, String> {
        let path = unix_socket_path(dir);
        let stream = UnixStream::connect(&path)
            .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
        set_stream_timeouts(&stream, timeout)?;
        Ok(stream)
    }
}

// ── Windows transport (user-SID DACL named pipes) ───────────────────────────

#[cfg(windows)]
pub mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    pub type Stream = File;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const INVALID_HANDLE_VALUE: isize = -1;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_PIPE_BUSY: i32 = 231;

    #[repr(C)]
    struct SecurityDescriptor {
        _opaque: [u8; 64],
    }

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(
            p_security_descriptor: *mut c_void,
            dw_revision: u32,
        ) -> i32;
        fn SetSecurityDescriptorDacl(
            p_security_descriptor: *mut c_void,
            b_dacl_present: i32,
            p_dacl: *mut c_void,
            b_dacl_defaulted: i32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut SecurityAttributes,
        ) -> isize;
        fn ConnectNamedPipe(h_named_pipe: isize, lp_overlapped: *mut c_void) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
    }

    fn wide_str(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    /// Creates one user-private named pipe instance whose DACL permits only
    /// this process's token SIDs and `SYSTEM`, rejecting remote clients.
    fn create_private_pipe(pipe_name: &str) -> Result<isize, String> {
        let mine = crate::sysload::winproc::sys::own_token_sids();
        if mine.is_empty() {
            return Err("cannot read current user token SID for private named pipe".into());
        }
        let mut sids: Vec<&[u8]> = mine.iter().map(Vec::as_slice).collect();
        sids.push(&crate::win_private::SYSTEM_SID);
        let mut acl = crate::win_private::private_acl(&sids);

        let mut sd = SecurityDescriptor { _opaque: [0u8; 64] };
        let sd_ptr = std::ptr::addr_of_mut!(sd).cast::<c_void>();
        // SAFETY: `sd` is 64 zeroed bytes (larger than `SECURITY_DESCRIPTOR` on
        // 64-bit Windows), and `acl` is DWORD-aligned and outlives `CreateNamedPipeW`.
        if unsafe { InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return Err(format!(
                "InitializeSecurityDescriptor failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if unsafe { SetSecurityDescriptorDacl(sd_ptr, 1, acl.as_mut_ptr().cast(), 0) } == 0 {
            return Err(format!(
                "SetSecurityDescriptorDacl failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd_ptr,
            b_inherit_handle: 0,
        };
        let wide = wide_str(pipe_name);
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                1000,
                &mut sa,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "CreateNamedPipeW({pipe_name}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(handle)
    }

    pub enum AcceptResult {
        Connected(Stream),
        Woken,
        Timeout,
    }

    pub struct Listener {
        pipe_name: String,
        rx: std::sync::mpsc::Receiver<Result<Stream, String>>,
        stop: Arc<AtomicBool>,
    }

    impl Listener {
        pub fn bind(dir: &Path) -> Result<Self, String> {
            let pipe_name = windows_pipe_name(dir);
            // Verify we can create the initial private pipe instance before
            // spawning the acceptor thread.
            let first = create_private_pipe(&pipe_name)?;
            let (tx, rx) = std::sync::mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let name_bg = pipe_name.clone();
            std::thread::Builder::new()
                .name("checkpointd-pipe-accept".into())
                .spawn(move || {
                    let mut next = Some(first);
                    while !stop_bg.load(Ordering::Acquire) {
                        let handle = match next.take() {
                            Some(h) => h,
                            None => match create_private_pipe(&name_bg) {
                                Ok(h) => h,
                                Err(e) => {
                                    let _ = tx.send(Err(e));
                                    break;
                                }
                            },
                        };
                        // SAFETY: `handle` is a valid named pipe handle owned by this thread.
                        let ok = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
                        let connected = ok != 0
                            || std::io::Error::last_os_error().raw_os_error()
                                == Some(ERROR_PIPE_CONNECTED);
                        if !connected {
                            unsafe { CloseHandle(handle) };
                            if stop_bg.load(Ordering::Acquire) {
                                break;
                            }
                            continue;
                        }
                        if stop_bg.load(Ordering::Acquire) {
                            unsafe { CloseHandle(handle) };
                            break;
                        }
                        // SAFETY: `handle` is an exclusive valid OS handle.
                        let file = unsafe { File::from_raw_handle(handle as RawHandle) };
                        if tx.send(Ok(file)).is_err() {
                            break;
                        }
                    }
                    if let Some(h) = next {
                        unsafe { CloseHandle(h) };
                    }
                })
                .map_err(|e| format!("spawn pipe accept thread: {e}"))?;
            Ok(Self {
                pipe_name,
                rx,
                stop,
            })
        }

        pub fn notify_wake(&self) {
            self.stop.store(true, Ordering::Release);
            // Poke our own pipe so a blocked ConnectNamedPipe returns.
            let _ = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.pipe_name);
        }

        pub fn accept_within(&self, timeout: Duration) -> Result<AcceptResult, String> {
            match self.rx.recv_timeout(timeout) {
                Ok(Ok(stream)) => Ok(AcceptResult::Connected(stream)),
                Ok(Err(e)) => Err(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.stop.load(Ordering::Acquire) {
                        Ok(AcceptResult::Woken)
                    } else {
                        Ok(AcceptResult::Timeout)
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(AcceptResult::Woken),
            }
        }

        pub fn cleanup(&self) {
            self.notify_wake();
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    pub fn set_stream_timeouts(_stream: &Stream, _timeout: Duration) -> Result<(), String> {
        Ok(())
    }

    pub fn connect(dir: &Path, timeout: Duration) -> Result<Stream, String> {
        let pipe_name = windows_pipe_name(dir);
        let wide = wide_str(&pipe_name);
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                Ok(file) => return Ok(file),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(format!("timed out waiting for {pipe_name}"));
                    }
                    let ms = u32::try_from(rem.as_millis().min(100))
                        .unwrap_or(100)
                        .max(1);
                    // SAFETY: `wide` is NUL-terminated UTF-16.
                    unsafe { WaitNamedPipeW(wide.as_ptr(), ms) };
                }
                Err(e) => return Err(format!("cannot connect to {pipe_name}: {e}")),
            }
        }
    }
}
