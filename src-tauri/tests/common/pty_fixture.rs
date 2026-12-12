//! Cross-platform PTY, process, and host IPC fixtures for integration tests.
//!
//! Provides uniform Unix (`/bin/sh`, POSIX signals, Unix domain sockets) and
//! Windows (`cmd.exe` / PowerShell ConPTY, Win32 process handles, user-ACL
//! Named Pipes) helpers so terminal integration suites run identically on
//! macOS, Linux, Windows x86_64, and Windows ARM64.

#![allow(dead_code)]

use std::path::Path;
use waylode_lib::terminal::host::transport::{
    HostTransport, IpcListener, IpcStream, PlatformTransport,
};

/// Returns the platform's default non-interactive command shell.
pub fn shell_program() -> String {
    #[cfg(unix)]
    {
        "/bin/sh".to_owned()
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_owned())
    }
}

/// Builds `(program, args)` for a one-shot shell command on Unix and Windows.
pub fn shell_cmd(unix_script: &str, windows_cmd: &str) -> (Option<String>, Option<Vec<String>>) {
    #[cfg(unix)]
    {
        let _ = windows_cmd;
        (
            Some("/bin/sh".to_owned()),
            Some(vec!["-c".to_owned(), unix_script.to_owned()]),
        )
    }
    #[cfg(windows)]
    {
        let _ = unix_script;
        (
            Some(shell_program()),
            Some(vec!["/C".to_owned(), windows_cmd.to_owned()]),
        )
    }
}

/// Returns `(program, args)` for an interactive shell that stays open until killed or sent `exit`.
pub fn interactive_shell() -> (Option<String>, Option<Vec<String>>) {
    #[cfg(unix)]
    {
        (Some("/bin/sh".to_owned()), None)
    }
    #[cfg(windows)]
    {
        (Some(shell_program()), None)
    }
}

/// Command that sleeps for `secs` seconds without reading stdin.
pub fn sleep_cmd(secs: u32) -> (Option<String>, Option<Vec<String>>) {
    let pings = secs.saturating_add(1);
    shell_cmd(
        &format!("sleep {secs}"),
        &format!("ping -n {pings} 127.0.0.1 >nul"),
    )
}

/// Command that prints `marker` and exits with status 0.
pub fn echo_cmd(marker: &str) -> (Option<String>, Option<Vec<String>>) {
    shell_cmd(
        &format!("printf '%s\\n' '{marker}'"),
        &format!("echo {marker}"),
    )
}

/// Command that prints `marker` and then sleeps for `secs` seconds.
pub fn echo_and_sleep_cmd(marker: &str, secs: u32) -> (Option<String>, Option<Vec<String>>) {
    let pings = secs.saturating_add(1);
    shell_cmd(
        &format!("printf '%s\\n' '{marker}'; sleep {secs}"),
        &format!("echo {marker} & ping -n {pings} 127.0.0.1 >nul"),
    )
}

/// Command that exits immediately with `code`.
pub fn exit_code_cmd(code: i32) -> (Option<String>, Option<Vec<String>>) {
    shell_cmd(&format!("exit {code}"), &format!("exit /b {code}"))
}

/// Command that writes its own PID to `pid_file` and then sleeps for `secs` seconds.
pub fn write_pid_and_sleep_cmd(
    pid_file: &Path,
    secs: u32,
) -> (Option<String>, Option<Vec<String>>) {
    #[cfg(unix)]
    {
        let escaped = pid_file.to_string_lossy().replace('\'', "'\\''");
        shell_cmd(
            &format!("printf '%s' \"$$\" > '{escaped}'; sleep {secs}"),
            "",
        )
    }
    #[cfg(windows)]
    {
        let escaped = pid_file.to_string_lossy().replace('\'', "''");
        (
            Some("powershell.exe".to_owned()),
            Some(vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                format!("[IO.File]::WriteAllText('{escaped}', $PID); Start-Sleep -Seconds {secs}"),
            ]),
        )
    }
}

/// Command that emits `repeats` copies of `chunk` to stdout.
pub fn burst_output_cmd(repeats: usize, chunk: &str) -> (Option<String>, Option<Vec<String>>) {
    #[cfg(unix)]
    {
        shell_cmd(
            &format!("i=0; while [ $i -lt {repeats} ]; do printf '%s' '{chunk}'; i=$((i+1)); done"),
            "",
        )
    }
    #[cfg(windows)]
    {
        let escaped = chunk.replace('\'', "''");
        (
            Some("powershell.exe".to_owned()),
            Some(vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                format!("[Console]::Out.Write('{escaped}' * {repeats})"),
            ]),
        )
    }
}

/// Returns whether the OS reports process `pid` as still running.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `kill(pid, 0)` only checks process existence.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(windows)]
    {
        type Handle = *mut core::ffi::c_void;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;

        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
            fn GetExitCodeProcess(handle: Handle, exit_code: *mut u32) -> i32;
            fn CloseHandle(handle: Handle) -> i32;
        }

        // SAFETY: Standard Win32 process liveness query; handle is always closed.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE
        }
    }
}

/// Forcefully terminates process `pid` (`SIGKILL` on Unix, `TerminateProcess` on Windows).
pub fn force_kill_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: Standard POSIX SIGKILL to a test-owned process.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) == 0 }
    }
    #[cfg(windows)]
    {
        type Handle = *mut core::ffi::c_void;
        const PROCESS_TERMINATE: u32 = 0x0001;

        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
            fn TerminateProcess(handle: Handle, exit_code: u32) -> i32;
            fn CloseHandle(handle: Handle) -> i32;
        }

        // SAFETY: Standard Win32 termination of a test-owned process; handle is always closed.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = TerminateProcess(handle, 1) != 0;
            CloseHandle(handle);
            ok
        }
    }
}

/// Gracefully terminates process `pid` (`SIGTERM` on Unix, `TerminateProcess` on Windows).
pub fn terminate_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: Standard POSIX SIGTERM to a test-owned process.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0 }
    }
    #[cfg(windows)]
    {
        force_kill_pid(pid)
    }
}

/// Binds a private host IPC test listener (Unix domain socket on Unix, user-ACL Named Pipe on Windows).
pub fn bind_test_endpoint(path: &Path) -> IpcListener {
    PlatformTransport::bind(path, "integration test endpoint").expect("bind test IPC endpoint")
}

/// Connects to a host IPC endpoint for `path`.
pub fn connect_test_endpoint(path: &Path) -> std::io::Result<IpcStream> {
    PlatformTransport::connect(path)
}
