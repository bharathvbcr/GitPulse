//! Console-window suppression for child processes on Windows.
//!
//! The release build is a GUI-subsystem program (`windows_subsystem =
//! "windows"`, `main.rs`), so it owns no console. A console-subsystem child
//! (`git.exe`, `gh.exe`, `devmap`, `sh`, ...) started without
//! `CREATE_NO_WINDOW` makes Windows allocate it a fresh, visible console, and
//! a status poll that spawns git every few seconds becomes a terminal flashing
//! forever. Every builder of a background child applies this; a launch that is
//! meant to show a console, and a PTY spawn (ConPTY gives the child its own
//! pseudo-console), do not. `scripts/no-console-window-contract.test.ts`
//! enforces the first and lists the second as explicit exemptions.
//!
//! `creation_flags` is a setter, not an OR: it replaces any flags set before.
//! No builder sets other flags today; one that needs `CREATE_NEW_PROCESS_GROUP`
//! or `DETACHED_PROCESS` must make one `creation_flags` call with
//! `CREATE_NO_WINDOW | ...` rather than apply this after (or before) its own.

/// Win32 process creation flag that starts a console program with no console
/// window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Starts `cmd`'s child with no console window on Windows; no-op elsewhere.
#[cfg(windows)]
pub fn apply_no_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Starts `cmd`'s child with no console window on Windows; no-op elsewhere.
#[cfg(not(windows))]
pub fn apply_no_window(_cmd: &mut std::process::Command) {}

/// [`apply_no_window`] for a `tokio::process::Command`.
#[cfg(windows)]
pub fn apply_no_window_tokio(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// [`apply_no_window`] for a `tokio::process::Command`.
#[cfg(not(windows))]
pub fn apply_no_window_tokio(_cmd: &mut tokio::process::Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn the_flag_is_the_win32_value() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }

    #[test]
    fn applying_it_leaves_a_command_that_still_runs() {
        let program = if cfg!(windows) { "cmd" } else { "true" };
        let mut cmd = std::process::Command::new(program);
        if cfg!(windows) {
            cmd.args(["/c", "exit", "0"]);
        }
        apply_no_window(&mut cmd);
        assert!(cmd.status_locked().expect("spawns").success());
    }
}
