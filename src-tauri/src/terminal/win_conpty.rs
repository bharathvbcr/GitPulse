//! Native Win32 ConPTY backend with atomic suspended Job Object containment.
//!
//! Replaces `portable_pty` on Windows so terminal shells launch through
//! `CreateProcessW` with `EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED`
//! under [`crate::procguard::with_inheritance_lock`] and are assigned to a
//! kill-on-close Job Object (without `JOB_OBJECT_LIMIT_BREAKAWAY_OK`) before
//! `ResumeThread` runs. That closes both detached-descendant leaks and the
//! startup race window where a fast-spawning shell or shim launches helpers
//! before containment can be applied.

use crate::procguard::{self, PtyJob};
use portable_pty::{Child, ChildKiller, CommandBuilder, ExitStatus, PtySize};
use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};
use windows_sys::Win32::Foundation::{
    HANDLE, INVALID_HANDLE_VALUE, S_OK, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    PSEUDOCONSOLE_INHERIT_CURSOR,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// An anonymous pipe pair with non-inheritable handles (`bInheritHandle = 0`).
struct PipePair {
    read: OwnedHandle,
    write: OwnedHandle,
}

impl PipePair {
    fn new() -> io::Result<Self> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: 0,
        };
        let mut read_raw: HANDLE = ptr::null_mut();
        let mut write_raw: HANDLE = ptr::null_mut();
        // SAFETY: `read_raw`, `write_raw`, and `sa` are valid pointers; `sa`
        // requests non-inheritable handles with default security.
        let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, &sa, 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreatePipe` succeeded and returned two freshly created,
        // exclusively owned pipe handles.
        let read = unsafe { OwnedHandle::from_raw_handle(read_raw as RawHandle) };
        // SAFETY: as above.
        let write = unsafe { OwnedHandle::from_raw_handle(write_raw as RawHandle) };
        Ok(Self { read, write })
    }
}

/// Owned Windows pseudoconsole (`HPCON`). Dropping it calls
/// `ClosePseudoConsole`, which flushes buffered output to the output pipe and
/// then closes ConPTY's pipe ends so the reader observes EOF.
struct PseudoConsole(HPCON);

// SAFETY: `HPCON` is an opaque kernel pseudoconsole handle, not thread-local
// memory. Access is serialized by `ConPtyInner`'s `Mutex` and closed once in
// `Drop`.
unsafe impl Send for PseudoConsole {}
// SAFETY: as above; all operations require `&mut` or mutex serialization.
unsafe impl Sync for PseudoConsole {}

impl PseudoConsole {
    fn new(size: PtySize, input_read: OwnedHandle, output_write: OwnedHandle) -> io::Result<Self> {
        let coord = pty_size_to_coord(size);
        let mut hpc: HPCON = 0;
        // SAFETY: `input_read` and `output_write` are live pipe handles owned
        // by this function for the duration of the call, and `hpc` is a valid
        // out-parameter. `PSEUDOCONSOLE_INHERIT_CURSOR` requests the standard
        // DSR 6 cursor-position handshake handled by `cursor_query`.
        let hr = unsafe {
            CreatePseudoConsole(
                coord,
                input_read.as_raw_handle() as HANDLE,
                output_write.as_raw_handle() as HANDLE,
                PSEUDOCONSOLE_INHERIT_CURSOR,
                &mut hpc,
            )
        };
        if hr != S_OK || hpc == 0 {
            return Err(io::Error::other(format!(
                "CreatePseudoConsole failed: HRESULT 0x{:08x}",
                hr as u32
            )));
        }
        // Drop the parent's copies of the ConPTY-side pipe ends immediately.
        // `CreatePseudoConsole` duplicates what it needs internally; keeping
        // `output_write` open here would prevent the reader from seeing EOF
        // when `ClosePseudoConsole` runs.
        drop(input_read);
        drop(output_write);
        Ok(Self(hpc))
    }

    fn resize(&self, size: PtySize) -> io::Result<()> {
        let coord = pty_size_to_coord(size);
        // SAFETY: `self.0` is a live `HPCON` owned by `self`.
        let hr = unsafe { ResizePseudoConsole(self.0, coord) };
        if hr != S_OK {
            return Err(io::Error::other(format!(
                "ResizePseudoConsole({}x{}) failed: HRESULT 0x{:08x}",
                coord.X, coord.Y, hr as u32
            )));
        }
        Ok(())
    }

    fn raw(&self) -> HPCON {
        self.0
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreatePseudoConsole` and is closed
        // nowhere else.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

/// Owned `PROC_THREAD_ATTRIBUTE_LIST` holding `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
struct ProcThreadAttributeList {
    // Pointer-width aligned backing storage for the Win32 attribute list.
    storage: Vec<usize>,
}

impl ProcThreadAttributeList {
    fn with_pseudoconsole(hpc: HPCON) -> io::Result<Self> {
        let mut bytes_required: usize = 0;
        // SAFETY: querying the required buffer size by passing a null list
        // pointer is the documented first step of
        // `InitializeProcThreadAttributeList`.
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes_required);
        }
        if bytes_required == 0 {
            return Err(io::Error::last_os_error());
        }
        let words = bytes_required.div_ceil(mem::size_of::<usize>());
        let mut storage = vec![0usize; words];
        let attr_ptr = storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `storage` is pointer-aligned and at least `bytes_required`
        // bytes long; `bytes_required` is live.
        let init_ok =
            unsafe { InitializeProcThreadAttributeList(attr_ptr, 1, 0, &mut bytes_required) };
        if init_ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut list = Self { storage };
        // SAFETY: `list` is initialized with capacity 1. For
        // `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`, Win32 specifies passing the
        // `HPCON` value itself (not a pointer to it) as `lpValue` with size
        // `size_of::<HPCON>()`.
        let update_ok = unsafe {
            UpdateProcThreadAttribute(
                list.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                mem::size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if update_ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(list)
    }

    fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
    }
}

impl Drop for ProcThreadAttributeList {
    fn drop(&mut self) {
        // SAFETY: `self.storage` was initialized by
        // `InitializeProcThreadAttributeList` and is deleted once here.
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

struct ConPtyInner {
    console: PseudoConsole,
    readable: File,
    writable: Option<File>,
    size: PtySize,
}

/// Master control handle for a native Windows ConPTY session.
///
/// Dropping the last `ConPtyMaster` (after `ConPtySlave` has been dropped)
/// drops `PseudoConsole` and invokes `ClosePseudoConsole`.
pub struct ConPtyMaster {
    inner: Arc<Mutex<ConPtyInner>>,
}

impl ConPtyMaster {
    /// Resizes the pseudoconsole via `ResizePseudoConsole`.
    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.console.resize(size)?;
        inner.size = size;
        Ok(())
    }

    /// Returns the last known pseudoconsole dimensions.
    pub fn get_size(&self) -> io::Result<PtySize> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(inner.size)
    }

    /// Clones the ConPTY output pipe handle for the reader thread.
    pub fn try_clone_reader(&self) -> io::Result<Box<dyn Read + Send>> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Box::new(inner.readable.try_clone()?))
    }

    /// Takes ownership of the ConPTY input pipe handle for writing.
    pub fn take_writer(&self) -> io::Result<Box<dyn Write + Send>> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .writable
            .take()
            .map(|file| Box::new(file) as Box<dyn Write + Send>)
            .ok_or_else(|| io::Error::other("PTY writer already taken"))
    }
}

/// Slave side of a native Windows ConPTY pair, used once to spawn the shell
/// and then dropped so `ConPtyMaster` is the sole owner of `HPCON`.
pub struct ConPtySlave {
    inner: Arc<Mutex<ConPtyInner>>,
}

/// Pair returned by [`open`].
pub struct ConPtyPair {
    pub master: ConPtyMaster,
    pub slave: ConPtySlave,
}

/// Creates anonymous non-inheritable I/O pipes and a Windows pseudoconsole via
/// `CreatePseudoConsole`.
pub fn open(size: PtySize) -> io::Result<ConPtyPair> {
    let stdin_pipe = PipePair::new()?;
    let stdout_pipe = PipePair::new()?;
    let console = PseudoConsole::new(size, stdin_pipe.read, stdout_pipe.write)?;
    let inner = Arc::new(Mutex::new(ConPtyInner {
        console,
        readable: File::from(stdout_pipe.read),
        writable: Some(File::from(stdin_pipe.write)),
        size,
    }));
    Ok(ConPtyPair {
        master: ConPtyMaster {
            inner: Arc::clone(&inner),
        },
        slave: ConPtySlave { inner },
    })
}

impl ConPtySlave {
    /// Launches `cmd` attached to this pseudoconsole with `CREATE_SUSPENDED`
    /// under [`procguard::with_inheritance_lock`], assigns the suspended
    /// process to a strict kill-on-close Job Object in `procguard`, and then
    /// calls `ResumeThread`.
    pub fn spawn(
        &self,
        cmd: CommandBuilder,
        label: &str,
    ) -> io::Result<Box<dyn Child + Send + Sync>> {
        let (app_name, mut cmdline) = build_command_line(&cmd)?;
        let env_block = build_environment_block(&cmd)?;
        let cwd = build_current_directory(&cmd)?;

        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut attrs = ProcThreadAttributeList::with_pseudoconsole(inner.console.raw())?;

        // SAFETY: all-zero is a valid initial state for `STARTUPINFOEXW`; its
        // `cb` size and fields are populated immediately below.
        let mut si: STARTUPINFOEXW = unsafe { mem::zeroed() };
        si.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        // Mark std handles invalid so a child never inherits redirected stdio
        // handles from a daemonized or GUI parent instead of the pseudoconsole.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        si.lpAttributeList = attrs.as_mut_ptr();

        // SAFETY: all-zero is a valid initial state for the out-parameter
        // `PROCESS_INFORMATION`.
        let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
        let creation_flags =
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED;
        let app_ptr = app_name.as_ref().map_or(ptr::null(), Vec::as_ptr);
        let cwd_ptr = cwd.as_ref().map_or(ptr::null(), Vec::as_ptr);

        let created = procguard::with_inheritance_lock(|| {
            // SAFETY: all pointers (`app_ptr`, `cmdline`, `env_block`,
            // `cwd_ptr`, `si`, `pi`) are valid and NUL-terminated for the
            // duration of `CreateProcessW`; `bInheritHandles = 0` prevents
            // handle inheritance; `attrs` stays alive across the call.
            unsafe {
                CreateProcessW(
                    app_ptr,
                    cmdline.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    creation_flags,
                    env_block.as_ptr().cast(),
                    cwd_ptr,
                    &si.StartupInfo,
                    &mut pi,
                )
            }
        });
        drop(attrs);
        drop(inner);

        if created == 0 {
            return Err(io::Error::last_os_error());
        }

        // Wrap both handles immediately so no error path can leak either one.
        // SAFETY: `CreateProcessW` succeeded and returned newly created,
        // exclusively owned process and primary-thread handles.
        let process = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as RawHandle) };
        // SAFETY: as above.
        let thread = unsafe { OwnedHandle::from_raw_handle(pi.hThread as RawHandle) };

        // Assign the suspended process to a kill-on-close Job Object (without
        // `JOB_OBJECT_LIMIT_BREAKAWAY_OK`) before resuming its primary thread.
        // If `ResumeThread` fails, `adopt_suspended_pty` terminates and reaps
        // the process before returning `Err`.
        // SAFETY: `process` and `thread` are live owned handles for the
        // suspended child just created by `CreateProcessW`.
        let pty_job = unsafe {
            procguard::adopt_suspended_pty(
                process.as_raw_handle() as HANDLE,
                thread.as_raw_handle() as HANDLE,
                label,
            )?
        };
        drop(thread);

        Ok(Box::new(WinConPtyChild {
            process: Arc::new(Mutex::new(process)),
            pid: pi.dwProcessId,
            pty_job,
        }))
    }
}

/// Child process handle for a native Windows ConPTY session, owning both the
/// process handle and the session's kill-on-close [`PtyJob`].
#[derive(Debug)]
pub struct WinConPtyChild {
    process: Arc<Mutex<OwnedHandle>>,
    pid: u32,
    pty_job: PtyJob,
}

impl WinConPtyChild {
    /// Returns the Job Object containing this PTY session's process tree.
    pub fn pty_job(&self) -> &PtyJob {
        &self.pty_job
    }
}

fn poll_exit(handle: &OwnedHandle) -> io::Result<Option<ExitStatus>> {
    let raw = handle.as_raw_handle() as HANDLE;
    // SAFETY: `raw` is a live process handle owned by `handle`; timeout 0 polls
    // without blocking.
    let wait = unsafe { WaitForSingleObject(raw, 0) };
    if wait == WAIT_TIMEOUT {
        return Ok(None);
    }
    if wait != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code: u32 = 0;
    // SAFETY: `raw` is live and `code` is a valid out-parameter.
    let ok = unsafe { GetExitCodeProcess(raw, &mut code) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(ExitStatus::with_exit_code(code)))
}

impl ChildKiller for WinConPtyChild {
    fn kill(&mut self) -> io::Result<()> {
        let proc = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `proc` owns the live process handle for this call.
        unsafe { procguard::terminate_process_handle(proc.as_raw_handle() as HANDLE, 1) }
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(WinConPtyChildKiller {
            process: Arc::clone(&self.process),
        })
    }
}

#[derive(Debug)]
struct WinConPtyChildKiller {
    process: Arc<Mutex<OwnedHandle>>,
}

impl ChildKiller for WinConPtyChildKiller {
    fn kill(&mut self) -> io::Result<()> {
        let proc = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `proc` owns the live process handle for this call.
        unsafe { procguard::terminate_process_handle(proc.as_raw_handle() as HANDLE, 1) }
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(Self {
            process: Arc::clone(&self.process),
        })
    }
}

impl Child for WinConPtyChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let proc = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        poll_exit(&proc)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let proc = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        let raw = proc.as_raw_handle() as HANDLE;
        // SAFETY: `raw` is a live process handle owned by `proc`.
        let wait = unsafe { WaitForSingleObject(raw, INFINITE) };
        if wait != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut code: u32 = 0;
        // SAFETY: `raw` is live and `code` is a valid out-parameter.
        let ok = unsafe { GetExitCodeProcess(raw, &mut code) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::with_exit_code(code))
    }

    fn process_id(&self) -> Option<u32> {
        (self.pid != 0).then_some(self.pid)
    }

    fn as_raw_handle(&self) -> Option<RawHandle> {
        let proc = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        Some(proc.as_raw_handle())
    }
}

fn pty_size_to_coord(size: PtySize) -> COORD {
    COORD {
        X: size.cols.clamp(1, i16::MAX as u16) as i16,
        Y: size.rows.clamp(1, i16::MAX as u16) as i16,
    }
}

fn search_path(cmd: &CommandBuilder, exe: &OsStr) -> OsString {
    if Path::new(exe).is_file() {
        return exe.to_owned();
    }
    if let Some(path) = cmd.get_env("PATH") {
        let extensions = cmd.get_env("PATHEXT").unwrap_or_else(|| OsStr::new(".EXE"));
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(exe);
            if candidate.is_file() {
                return candidate.into_os_string();
            }
            for ext in std::env::split_paths(&extensions) {
                let Some(ext_str) = ext.to_str() else {
                    continue;
                };
                let stripped = ext_str.strip_prefix('.').unwrap_or(ext_str);
                if stripped.is_empty() {
                    continue;
                }
                let with_ext = dir.join(exe).with_extension(stripped);
                if with_ext.is_file() {
                    return with_ext.into_os_string();
                }
            }
        }
    }
    exe.to_owned()
}

fn encode_wide_nul(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows argument or path contains an interior NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn build_command_line(cmd: &CommandBuilder) -> io::Result<(Option<Vec<u16>>, Vec<u16>)> {
    let exe: OsString = if cmd.is_default_prog() {
        cmd.get_env("ComSpec")
            .unwrap_or_else(|| OsStr::new("cmd.exe"))
            .to_owned()
    } else {
        search_path(cmd, &cmd.get_argv()[0])
    };
    if exe.encode_wide().any(|c| c == 0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows program path contains an interior NUL",
        ));
    }

    let mut cmdline = Vec::<u16>::new();
    append_quoted(&exe, &mut cmdline);
    for arg in cmd.get_argv().iter().skip(1) {
        if arg.encode_wide().any(|c| c == 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Windows command-line argument contains an interior NUL",
            ));
        }
        cmdline.push(' ' as u16);
        append_quoted(arg, &mut cmdline);
    }
    cmdline.push(0);

    // Pass `lpApplicationName` when `exe` resolved to a concrete file; leave
    // null for bare names so `CreateProcessW` still searches system paths.
    let app_name = if Path::new(&exe).is_file() {
        Some(encode_wide_nul(&exe)?)
    } else {
        None
    };
    Ok((app_name, cmdline))
}

fn build_environment_block(cmd: &CommandBuilder) -> io::Result<Vec<u16>> {
    let mut block = Vec::<u16>::new();
    for (key, value) in cmd.iter_full_env_as_str() {
        if key.is_empty() || key.contains('\0') || key.contains('=') || value.contains('\0') {
            continue;
        }
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    // Double-NUL terminator required by `CreateProcessW` with
    // `CREATE_UNICODE_ENVIRONMENT`.
    block.push(0);
    Ok(block)
}

fn build_current_directory(cmd: &CommandBuilder) -> io::Result<Option<Vec<u16>>> {
    let cwd = cmd
        .get_cwd()
        .map(OsString::as_os_str)
        .filter(|path| Path::new(path).is_dir());
    let home = cmd
        .get_env("USERPROFILE")
        .filter(|path| Path::new(path).is_dir());
    let Some(dir) = cwd.or(home) else {
        return Ok(None);
    };
    if Path::new(dir).is_relative() {
        if let Ok(current) = std::env::current_dir() {
            return Ok(Some(encode_wide_nul(current.join(dir).as_os_str())?));
        }
    }
    Ok(Some(encode_wide_nul(dir)?))
}

/// Quotes a single argument according to Windows `CommandLineToArgvW` rules.
fn append_quoted(arg: &OsStr, cmdline: &mut Vec<u16>) {
    if !arg.is_empty()
        && !arg.encode_wide().any(|c| {
            c == ' ' as u16
                || c == '\t' as u16
                || c == '\n' as u16
                || c == '\x0b' as u16
                || c == '"' as u16
        })
    {
        cmdline.extend(arg.encode_wide());
        return;
    }
    cmdline.push('"' as u16);
    let units: Vec<u16> = arg.encode_wide().collect();
    let mut i = 0;
    while i < units.len() {
        let mut backslashes = 0usize;
        while i < units.len() && units[i] == '\\' as u16 {
            i += 1;
            backslashes += 1;
        }
        if i == units.len() {
            for _ in 0..backslashes * 2 {
                cmdline.push('\\' as u16);
            }
            break;
        } else if units[i] == '"' as u16 {
            for _ in 0..backslashes * 2 + 1 {
                cmdline.push('\\' as u16);
            }
            cmdline.push(units[i]);
        } else {
            for _ in 0..backslashes {
                cmdline.push('\\' as u16);
            }
            cmdline.push(units[i]);
        }
        i += 1;
    }
    cmdline.push('"' as u16);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coord_clamps_to_valid_positive_i16_range() {
        let zero = pty_size_to_coord(PtySize {
            rows: 0,
            cols: 0,
            pixel_width: 0,
            pixel_height: 0,
        });
        assert_eq!((zero.X, zero.Y), (1, 1));

        let huge = pty_size_to_coord(PtySize {
            rows: u16::MAX,
            cols: u16::MAX,
            pixel_width: 0,
            pixel_height: 0,
        });
        assert_eq!((huge.X, huge.Y), (i16::MAX, i16::MAX));
    }

    #[test]
    fn append_quoted_handles_spaces_quotes_and_trailing_backslashes() {
        let quote = |s: &str| -> String {
            let mut out = Vec::new();
            append_quoted(OsStr::new(s), &mut out);
            String::from_utf16(&out).unwrap()
        };
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("two words"), "\"two words\"");
        assert_eq!(quote("C:\\Program Files\\"), "\"C:\\Program Files\\\\\"");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn environment_block_is_double_nul_terminated() {
        let mut cmd = CommandBuilder::new("cmd.exe");
        cmd.env_clear();
        let empty = build_environment_block(&cmd).unwrap();
        assert_eq!(empty, vec![0, 0]);

        cmd.env("FOO", "bar");
        let non_empty = build_environment_block(&cmd).unwrap();
        let expected: Vec<u16> = "FOO=bar\0\0".encode_utf16().collect();
        assert_eq!(non_empty, expected);
    }
}
