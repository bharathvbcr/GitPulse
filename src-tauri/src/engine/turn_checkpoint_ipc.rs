//! Cross-platform, peer-authenticated local IPC transport for turn checkpoints.
//!
//! `waylode-hook` is decide-only: it never writes Git refs directly. At each
//! turn boundary, when `turn_checkpoints.enabled` is on, it sends a
//! [`TurnCheckpointRequest`] over this local channel to the running Waylode
//! desktop app, which re-checks `turn_checkpoints.enabled` and repository
//! trust, bounds concurrency to [`MAX_CHECKPOINT_HANDLERS`], and writes the
//! checkpoint ref and ledger row.
//!
//! Platform peer authentication:
//! - **macOS & Linux (`#[cfg(unix)]`)**: private `0700` directory, `0600`
//!   Unix domain socket bound via [`crate::local_socket::bind_private`], and
//!   per-connection UID verification (`getpeereid` on macOS, `SO_PEERCRED` on
//!   Linux) against `geteuid()`. Mismatched or uncheckable peers are dropped
//!   before reading a byte.
//! - **Windows (`#[cfg(windows)]`)**: local named pipe created with
//!   `PIPE_REJECT_REMOTE_CLIENTS` and a `SECURITY_DESCRIPTOR` carrying a
//!   protected DACL restricted to the current user's token SID(s)
//!   ([`crate::win_private::private_acl`]).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::turn_checkpoint::{serve_turn_checkpoint, TurnCheckpointRequest};

/// Maximum concurrent turn-checkpoint captures in flight inside the desktop
/// app. Requests beyond this bound receive a fast `busy` error without
/// spawning unbounded Git work.
pub const MAX_CHECKPOINT_HANDLERS: usize = 2;

/// Maximum bytes accepted for one newline-delimited JSON frame.
pub const MAX_FRAME_BYTES: usize = 16 * 1024;

#[cfg(unix)]
const HANDLER_IO_TIMEOUT: Duration = Duration::from_secs(5);
const SOCKET_NAME: &str = "turn-checkpoint.sock";

/// Callback invoked by [`RecorderServer`] for each validated request.
pub type CheckpointHandler =
    Arc<dyn Fn(&TurnCheckpointRequest) -> Result<serde_json::Value, String> + Send + Sync>;

/// Wire response returned by the local recorder server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TurnCheckpointResponse {
    pub fn ok(result: serde_json::Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// Path of the Unix domain socket inside `profile_dir`.
pub fn socket_path_for_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(SOCKET_NAME)
}

/// Deterministic Windows named pipe path scoped to `profile_dir`.
pub fn pipe_name_for_dir(profile_dir: &Path) -> String {
    let canonical =
        std::fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
    let normalized = canonical.to_string_lossy().to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!(r"\\.\pipe\waylode-turn-checkpoint-{hex}")
}

/// Pure peer-UID check helper so tests on any platform can assert fail-closed
/// behavior when peer credentials are missing or belong to another user.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) fn peer_uid_matches(peer_uid: Option<u32>, own_uid: u32) -> bool {
    matches!(peer_uid, Some(uid) if uid == own_uid)
}

/// One of the [`MAX_CHECKPOINT_HANDLERS`] slots in flight, released on drop.
struct CheckpointSlot(Arc<AtomicUsize>);

impl CheckpointSlot {
    fn take(counter: &Arc<AtomicUsize>) -> Option<Self> {
        if counter.fetch_add(1, Ordering::AcqRel) >= MAX_CHECKPOINT_HANDLERS {
            counter.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(Arc::clone(counter)))
    }
}

impl Drop for CheckpointSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reads one newline-delimited UTF-8 line capped at `max_bytes`.
pub(crate) fn read_bounded_line<R: Read>(
    mut reader: R,
    max_bytes: usize,
) -> Result<String, String> {
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if buf.len() >= max_bytes {
                    return Err(format!("frame exceeds {max_bytes} bytes"));
                }
                buf.push(byte[0]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    if buf.is_empty() {
        return Err("empty frame".into());
    }
    String::from_utf8(buf).map_err(|_| "frame is not valid UTF-8".into())
}

fn write_json_line<W: Write, T: Serialize>(mut writer: W, value: &T) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| format!("encode failed: {e}"))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(format!("outgoing frame exceeds {MAX_FRAME_BYTES} bytes"));
    }
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .map_err(|e| format!("write failed: {e}"))?;
    let _ = writer.flush();
    Ok(())
}

/// Parses, validates, and dispatches one serialized request line.
pub(crate) fn dispatch_request_line(
    line: &str,
    handler: &CheckpointHandler,
) -> TurnCheckpointResponse {
    let req: TurnCheckpointRequest = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(e) => return TurnCheckpointResponse::err(format!("malformed request: {e}")),
    };
    if let Err(reason) = req.validate() {
        return TurnCheckpointResponse::err(reason);
    }
    match handler(&req) {
        Ok(val) => TurnCheckpointResponse::ok(val),
        Err(reason) => TurnCheckpointResponse::err(reason),
    }
}

/// Running local recorder server handle. Stopping or dropping it tears down
/// the listener thread and cleans up the endpoint.
pub struct RecorderServer {
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    wake: Arc<crate::local_socket::Wake>,
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(windows)]
    pipe_name: String,
    join: Option<JoinHandle<()>>,
}

impl RecorderServer {
    /// Starts a peer-authenticated local recorder in `profile_dir`.
    pub fn start(profile_dir: &Path, handler: CheckpointHandler) -> Result<Self, String> {
        #[cfg(unix)]
        {
            unix_impl::start(profile_dir, handler)
        }
        #[cfg(windows)]
        {
            windows_impl::start(profile_dir, handler)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (profile_dir, handler);
            Err("turn checkpoint local recorder is unsupported on this platform".into())
        }
    }

    /// Signals the accept loop to exit and waits for it to finish.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            self.wake.notify();
        }
        #[cfg(windows)]
        {
            windows_impl::wake_pipe(&self.pipe_name);
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        {
            if let Ok(meta) = std::fs::symlink_metadata(&self.socket_path) {
                use std::os::unix::fs::FileTypeExt;
                if meta.file_type().is_socket() {
                    let _ = std::fs::remove_file(&self.socket_path);
                }
            }
        }
    }
}

impl Drop for RecorderServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Sends one [`TurnCheckpointRequest`] to the running desktop app's local
/// recorder in `profile_dir` within `deadline`.
pub fn send_turn_checkpoint(
    profile_dir: &Path,
    request: &TurnCheckpointRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    request.validate()?;
    #[cfg(unix)]
    {
        unix_impl::send(profile_dir, request, deadline)
    }
    #[cfg(windows)]
    {
        windows_impl::send(profile_dir, request, deadline)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (profile_dir, request, deadline);
        Err("turn checkpoint local recorder is unsupported on this platform".into())
    }
}

// ── Global desktop app singleton ──────────────────────────────────────────────

static GLOBAL_RECORDER: OnceLock<Mutex<Option<RecorderServer>>> = OnceLock::new();

fn global_slot() -> &'static Mutex<Option<RecorderServer>> {
    GLOBAL_RECORDER.get_or_init(|| Mutex::new(None))
}

/// Starts the global turn-checkpoint recorder in the default profile directory
/// if it is not already running. Called during desktop startup on macOS, Linux,
/// and Windows.
pub fn start_default() -> Result<(), String> {
    let Some(dir) = crate::tool_config::default_config_dir() else {
        return Err("cannot resolve profile directory for turn checkpoint recorder".into());
    };
    let mut guard = global_slot().lock().unwrap_or_else(PoisonError::into_inner);
    if guard.is_some() {
        return Ok(());
    }
    let server = RecorderServer::start(&dir, Arc::new(serve_turn_checkpoint))?;
    *guard = Some(server);
    Ok(())
}

/// Stops the global turn-checkpoint recorder during desktop exit/teardown.
pub fn shutdown_default() {
    let mut guard = global_slot().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(mut server) = guard.take() {
        server.shutdown();
    }
}

// ── Unix (macOS & Linux) implementation ───────────────────────────────────────

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::net::Shutdown;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;

    pub(super) fn start(
        profile_dir: &Path,
        handler: CheckpointHandler,
    ) -> Result<RecorderServer, String> {
        let socket_path = socket_path_for_dir(profile_dir);
        let listener = crate::local_socket::bind_private(&socket_path, "turn checkpoint recorder")?;
        let wake = Arc::new(
            crate::local_socket::Wake::new()
                .map_err(|e| format!("turn checkpoint recorder wake pipe failed: {e}"))?,
        );
        let stop = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));

        let loop_stop = Arc::clone(&stop);
        let loop_wake = Arc::clone(&wake);
        let join = crate::supervisor::spawn_once(
            "turn-checkpoint-recorder",
            "turn checkpoint recorder",
            move || {
                // SAFETY: `geteuid` has no preconditions and cannot fail.
                let own_uid = unsafe { libc::geteuid() };
                while !loop_stop.load(Ordering::Acquire) {
                    let ready = crate::local_socket::wait_readable_or_woken(
                        listener.as_raw_fd(),
                        loop_wake.reader_fd(),
                    );
                    if ready.woken {
                        loop_wake.drain();
                    }
                    if loop_stop.load(Ordering::Acquire) {
                        break;
                    }
                    if !ready.listener {
                        continue;
                    }
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                handle_accepted(stream, own_uid, &in_flight, &handler);
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) => {
                                log::warn!(
                                    target: "turn_checkpoint",
                                    "turn checkpoint recorder accept failed: {e}"
                                );
                                break;
                            }
                        }
                    }
                }
            },
        )
        .map_err(|e| format!("failed to spawn turn checkpoint recorder thread: {e}"))?;

        Ok(RecorderServer {
            stop,
            wake,
            socket_path,
            join: Some(join),
        })
    }

    fn handle_accepted(
        mut stream: UnixStream,
        own_uid: u32,
        in_flight: &Arc<AtomicUsize>,
        handler: &CheckpointHandler,
    ) {
        let peer_uid = crate::local_socket::peer_uid(&stream);
        if !peer_uid_matches(peer_uid, own_uid) {
            log::warn!(
                target: "turn_checkpoint",
                "rejected turn checkpoint peer with uid {peer_uid:?} (expected {own_uid})"
            );
            return;
        }
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(HANDLER_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HANDLER_IO_TIMEOUT));

        let Some(slot) = CheckpointSlot::take(in_flight) else {
            let _ = write_json_line(
                &mut stream,
                &TurnCheckpointResponse::err("the turn checkpoint is busy"),
            );
            return;
        };
        let handler = Arc::clone(handler);
        let spawn = crate::supervisor::spawn_one_of_many(
            "turn-checkpoint-worker",
            "turn checkpoint recorder",
            move || {
                let _slot = slot;
                let response = match read_bounded_line(&mut stream, MAX_FRAME_BYTES) {
                    Ok(line) => dispatch_request_line(&line, &handler),
                    Err(reason) => TurnCheckpointResponse::err(reason),
                };
                let _ = write_json_line(&mut stream, &response);
                let _ = stream.shutdown(Shutdown::Both);
            },
        );
        if let Err(e) = spawn {
            log::warn!(
                target: "turn_checkpoint",
                "failed to spawn turn checkpoint worker: {e}"
            );
        }
    }

    pub(super) fn send(
        profile_dir: &Path,
        request: &TurnCheckpointRequest,
        deadline: Duration,
    ) -> Result<serde_json::Value, String> {
        let socket_path = socket_path_for_dir(profile_dir);
        let mut stream = UnixStream::connect(&socket_path)
            .map_err(|_| "no Waylode app recorder is answering".to_string())?;
        let _ = stream.set_read_timeout(Some(deadline));
        let _ = stream.set_write_timeout(Some(deadline));
        write_json_line(&mut stream, request)?;
        let _ = stream.shutdown(Shutdown::Write);
        let reply_line = read_bounded_line(&mut stream, MAX_FRAME_BYTES)?;
        let reply: TurnCheckpointResponse = serde_json::from_str(&reply_line)
            .map_err(|e| format!("invalid recorder response: {e}"))?;
        if reply.ok {
            reply
                .result
                .ok_or_else(|| "recorder returned ok without result".into())
        } else {
            Err(reply
                .error
                .unwrap_or_else(|| "recorder rejected request".into()))
        }
    }
}

// ── Windows named pipe implementation ─────────────────────────────────────────

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::time::Instant;

    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_PIPE_BUSY: u32 = 231;
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    struct SecurityDescriptor {
        _buf: [usize; 8],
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
            lp_security_attributes: *const SecurityAttributes,
        ) -> *mut c_void;
        fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(h_named_pipe: *mut c_void) -> i32;
        fn FlushFileBuffers(h_file: *mut c_void) -> i32;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const SecurityAttributes,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        #[allow(clashing_extern_declarations)]
        fn ReadFile(
            h_file: *mut c_void,
            lp_buffer: *mut c_void,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        #[allow(clashing_extern_declarations)]
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const c_void,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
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

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct OwnedHandle(*mut c_void);

    // SAFETY: Windows pipe handles are kernel handles safe to move across threads.
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: handle is valid and owned exclusively by `self`.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct PipeStream(OwnedHandle);

    impl Read for PipeStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: valid handle and writable buffer for the duration of the call.
            let ok = unsafe {
                ReadFile(
                    self.0 .0,
                    buf.as_mut_ptr().cast(),
                    len,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(109) {
                    // ERROR_BROKEN_PIPE -> EOF
                    return Ok(0);
                }
                return Err(err);
            }
            Ok(read as usize)
        }
    }

    impl Write for PipeStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut written = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: valid handle and readable buffer for the duration of the call.
            let ok = unsafe {
                WriteFile(
                    self.0 .0,
                    buf.as_ptr().cast(),
                    len,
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
            // SAFETY: valid handle.
            let _ = unsafe { FlushFileBuffers(self.0 .0) };
            Ok(())
        }
    }

    fn create_private_pipe(pipe_wide: &[u16]) -> Result<OwnedHandle, String> {
        let sids = crate::sysload::winproc::sys::own_token_sids();
        if sids.is_empty() {
            return Err("cannot determine current user SID for named pipe ACL".into());
        }
        let sid_slices: Vec<&[u8]> = sids.iter().map(Vec::as_slice).collect();
        let mut acl = crate::win_private::private_acl(&sid_slices);
        let mut sd = SecurityDescriptor { _buf: [0; 8] };
        // SAFETY: `sd` is sized for a Windows SECURITY_DESCRIPTOR and `acl` is
        // DWORD-aligned and lives across `CreateNamedPipeW`.
        unsafe {
            if InitializeSecurityDescriptor(
                std::ptr::addr_of_mut!(sd).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            ) == 0
            {
                return Err(format!(
                    "InitializeSecurityDescriptor failed: {}",
                    GetLastError()
                ));
            }
            if SetSecurityDescriptorDacl(
                std::ptr::addr_of_mut!(sd).cast(),
                1,
                acl.as_mut_ptr().cast(),
                0,
            ) == 0
            {
                return Err(format!(
                    "SetSecurityDescriptorDacl failed: {}",
                    GetLastError()
                ));
            }
            let sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: std::ptr::addr_of_mut!(sd).cast(),
                b_inherit_handle: 0,
            };
            let handle = CreateNamedPipeW(
                pipe_wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                MAX_FRAME_BYTES as u32,
                MAX_FRAME_BYTES as u32,
                1000,
                &sa,
            );
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(format!("CreateNamedPipeW failed: {}", GetLastError()));
            }
            Ok(OwnedHandle(handle))
        }
    }

    pub(super) fn wake_pipe(pipe_name: &str) {
        let wide = to_wide(pipe_name);
        // SAFETY: best-effort dummy connect to unblock `ConnectNamedPipe` on shutdown.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            unsafe {
                CloseHandle(handle);
            }
        }
    }

    pub(super) fn start(
        profile_dir: &Path,
        handler: CheckpointHandler,
    ) -> Result<RecorderServer, String> {
        let pipe_name = pipe_name_for_dir(profile_dir);
        let pipe_wide = to_wide(&pipe_name);
        // Validate that we can bind the first pipe instance before returning Ok.
        let first_pipe = create_private_pipe(&pipe_wide)?;
        let stop = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicUsize::new(0));

        let loop_stop = Arc::clone(&stop);
        let join = crate::supervisor::spawn_once(
            "turn-checkpoint-recorder",
            "turn checkpoint recorder",
            move || {
                let mut next_pipe = Some(first_pipe);
                while !loop_stop.load(Ordering::Acquire) {
                    let pipe = match next_pipe.take() {
                        Some(p) => p,
                        None => match create_private_pipe(&pipe_wide) {
                            Ok(p) => p,
                            Err(e) => {
                                log::warn!(
                                    target: "turn_checkpoint",
                                    "turn checkpoint pipe create failed: {e}"
                                );
                                break;
                            }
                        },
                    };
                    // SAFETY: `pipe.0` is a valid server-side named pipe handle.
                    let connected = unsafe { ConnectNamedPipe(pipe.0, std::ptr::null_mut()) };
                    if connected == 0 {
                        let err = unsafe { GetLastError() };
                        if err != ERROR_PIPE_CONNECTED {
                            continue;
                        }
                    }
                    if loop_stop.load(Ordering::Acquire) {
                        unsafe {
                            DisconnectNamedPipe(pipe.0);
                        }
                        break;
                    }
                    let mut stream = PipeStream(pipe);
                    let Some(slot) = CheckpointSlot::take(&in_flight) else {
                        let _ = write_json_line(
                            &mut stream,
                            &TurnCheckpointResponse::err("the turn checkpoint is busy"),
                        );
                        unsafe {
                            DisconnectNamedPipe(stream.0 .0);
                        }
                        continue;
                    };
                    let handler = Arc::clone(&handler);
                    let spawn = crate::supervisor::spawn_one_of_many(
                        "turn-checkpoint-worker",
                        "turn checkpoint recorder",
                        move || {
                            let _slot = slot;
                            let response = match read_bounded_line(&mut stream, MAX_FRAME_BYTES) {
                                Ok(line) => dispatch_request_line(&line, &handler),
                                Err(reason) => TurnCheckpointResponse::err(reason),
                            };
                            let _ = write_json_line(&mut stream, &response);
                            unsafe {
                                FlushFileBuffers(stream.0 .0);
                                DisconnectNamedPipe(stream.0 .0);
                            }
                        },
                    );
                    if let Err(e) = spawn {
                        log::warn!(
                            target: "turn_checkpoint",
                            "failed to spawn turn checkpoint worker: {e}"
                        );
                    }
                }
            },
        )
        .map_err(|e| format!("failed to spawn turn checkpoint recorder thread: {e}"))?;

        Ok(RecorderServer {
            stop,
            pipe_name,
            join: Some(join),
        })
    }

    pub(super) fn send(
        profile_dir: &Path,
        request: &TurnCheckpointRequest,
        deadline: Duration,
    ) -> Result<serde_json::Value, String> {
        let pipe_name = pipe_name_for_dir(profile_dir);
        let pipe_wide = to_wide(&pipe_name);
        let started = Instant::now();
        let handle = loop {
            // SAFETY: valid NUL-terminated wide string for pipe path.
            let h = unsafe {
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
            if h != INVALID_HANDLE_VALUE && !h.is_null() {
                break OwnedHandle(h);
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_PIPE_BUSY {
                return Err("no Waylode app recorder is answering".into());
            }
            let remaining = deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err("no Waylode app recorder is answering (timed out)".into());
            }
            let wait_ms = u32::try_from(remaining.as_millis().max(1)).unwrap_or(u32::MAX);
            unsafe {
                WaitNamedPipeW(pipe_wide.as_ptr(), wait_ms);
            }
        };
        let mut stream = PipeStream(handle);
        write_json_line(&mut stream, request)?;
        let reply_line = read_bounded_line(&mut stream, MAX_FRAME_BYTES)?;
        let reply: TurnCheckpointResponse = serde_json::from_str(&reply_line)
            .map_err(|e| format!("invalid recorder response: {e}"))?;
        if reply.ok {
            reply
                .result
                .ok_or_else(|| "recorder returned ok without result".into())
        } else {
            Err(reply
                .error
                .unwrap_or_else(|| "recorder rejected request".into()))
        }
    }
}

#[cfg(test)]
#[path = "turn_checkpoint_ipc_tests.rs"]
mod tests;
