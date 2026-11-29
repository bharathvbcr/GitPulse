//! Privileged `pmset` sleep/low-power guard and unprivileged IOKit `ScreenAwake`
//! power assertions.
//!
//! # Privileged Command Boundary
//! [`PmsetSleepGuard`] executes ONLY four exact argument lists via
//! `/usr/bin/sudo -n /usr/bin/pmset`:
//! - `-a disablesleep 1`
//! - `-a disablesleep 0`
//! - `-b lowpowermode 1`
//! - `-b lowpowermode 0`
//!
//! Every privileged execution requires a held [`RecoveryLockHandle`] and hands a
//! duplicated lock descriptor (`dup_for_child`, `FD_CLOEXEC` cleared in `pre_exec`)
//! to the child so the kernel `flock(2)` stays held if the parent times out.
//! On timeout (20 s), the guard sends `SIGTERM` and waits a 3 s grace period
//! (NEVER `SIGKILL`!) and returns [`SleepGuardError::PrivilegedCommandRunning`]
//! if the child is still alive.

use super::lock::RecoveryLockHandle;
use super::model::AwakeSession;
use std::fmt;
use std::time::Duration;

/// Default privileged `sudo -n pmset` timeout before sending `SIGTERM`.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// Grace period after `SIGTERM` before returning `PrivilegedCommandRunning`.
pub const DEFAULT_SIGTERM_GRACE: Duration = Duration::from_secs(3);
/// Default settle delay after `disablesleep 1` before verifying `pmset -g`.
pub const DEFAULT_DISABLESLEEP_VERIFY_DELAY: Duration = Duration::from_secs(5);

/// Closed enum of the ONLY 4 privileged `pmset` mutations Waylode ever invokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmsetCommand {
    DisableSleep,
    RestoreSleep,
    EnableLowPower,
    DisableLowPower,
}

impl PmsetCommand {
    pub const fn args(self) -> [&'static str; 4] {
        match self {
            Self::DisableSleep => ["/usr/bin/pmset", "-a", "disablesleep", "1"],
            Self::RestoreSleep => ["/usr/bin/pmset", "-a", "disablesleep", "0"],
            Self::EnableLowPower => ["/usr/bin/pmset", "-b", "lowpowermode", "1"],
            Self::DisableLowPower => ["/usr/bin/pmset", "-b", "lowpowermode", "0"],
        }
    }

    pub const fn action_name(self) -> &'static str {
        match self {
            Self::DisableSleep => "disable_sleep",
            Self::RestoreSleep => "restore_sleep",
            Self::EnableLowPower => "enable_low_power",
            Self::DisableLowPower => "disable_low_power",
        }
    }
}

/// Live `pmset -g` power settings parsed from macOS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PmsetLiveStatus {
    pub sleep_disabled: Option<bool>,
    pub low_power_mode: Option<bool>,
}

/// Parses `pmset -g` stdout into `sleep_disabled` and `low_power_mode`.
///
/// Handles both `lowpowermode` (`0` | `1`) and macOS 27 `powermode`
/// (`0` -> `Some(false)`, `1` -> `Some(true)`, `2` High Power -> `None`).
pub fn parse_pmset_g(output: &str) -> PmsetLiveStatus {
    let mut status = PmsetLiveStatus::default();
    let mut saw_powermode = false;
    for raw_line in output.lines() {
        let mut parts = raw_line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val) = parts.next() else {
            continue;
        };
        match key {
            "SleepDisabled" => {
                status.sleep_disabled = match val {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                };
            }
            "powermode" => {
                saw_powermode = true;
                status.low_power_mode = match val {
                    "0" => Some(false),
                    "1" => Some(true),
                    // `2` is High Power mode: neither off nor Low Power Mode.
                    _ => None,
                };
            }
            "lowpowermode" if !saw_powermode => {
                status.low_power_mode = match val {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    status
}

/// Parses `pmset -g custom` output specifically inside the `Battery Power:`
/// section so `low_power_mode` reflects the battery profile that
/// `pmset -b lowpowermode 0|1` reads and writes even when connected to AC power.
pub fn parse_pmset_custom_battery_lpm(output: &str) -> Option<bool> {
    let mut in_battery = false;
    let mut saw_powermode = false;
    let mut result = None;

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "Battery Power:" {
            in_battery = true;
            saw_powermode = false;
            continue;
        }
        if trimmed.ends_with(':') {
            in_battery = false;
            continue;
        }
        if !in_battery {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val) = parts.next() else {
            continue;
        };
        match key {
            "powermode" => {
                saw_powermode = true;
                result = match val {
                    "0" => Some(false),
                    "1" => Some(true),
                    _ => None,
                };
            }
            "lowpowermode" if !saw_powermode => {
                result = match val {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    result
}

/// True when `pmset -g` reports `SleepDisabled 1` and our session journal did
/// not set `sleep_disabled_by_us`.
pub fn is_foreign_sleep_disabled(live: PmsetLiveStatus, session: Option<&AwakeSession>) -> bool {
    live.sleep_disabled == Some(true) && !session.is_some_and(|s| s.runtime.sleep_disabled_by_us)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SleepGuardError {
    Unsupported,
    SudoRequired(String),
    CommandFailed { code: Option<i32>, stderr: String },
    VerificationFailed(String),
    PrivilegedCommandRunning { pid: u32 },
    Io(String),
}

impl fmt::Display for SleepGuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "pmset sleep guard is unsupported on this platform"),
            Self::SudoRequired(why) => write!(f, "sudo permission required: {why}"),
            Self::CommandFailed { code, stderr } => {
                write!(f, "pmset command failed (code={code:?}): {stderr}")
            }
            Self::VerificationFailed(why) => write!(f, "pmset verification failed: {why}"),
            Self::PrivilegedCommandRunning { pid } => {
                write!(
                    f,
                    "privileged pmset command (pid {pid}) is still running after SIGTERM grace"
                )
            }
            Self::Io(why) => write!(f, "pmset I/O error: {why}"),
        }
    }
}

impl std::error::Error for SleepGuardError {}

/// Trait abstracting `pmset` sleep/LPM operations so unit tests never run real `sudo`.
pub trait SleepGuarding: Send + Sync {
    fn probe_status(&self) -> Result<PmsetLiveStatus, SleepGuardError>;
    fn run_command(
        &self,
        cmd: PmsetCommand,
        lock: &RecoveryLockHandle,
    ) -> Result<(), SleepGuardError>;

    fn disable_sleep(&self, lock: &RecoveryLockHandle) -> Result<(), SleepGuardError> {
        self.run_command(PmsetCommand::DisableSleep, lock)
    }

    fn restore_sleep(&self, lock: &RecoveryLockHandle) -> Result<(), SleepGuardError> {
        self.run_command(PmsetCommand::RestoreSleep, lock)
    }

    fn set_low_power_mode(
        &self,
        enabled: bool,
        lock: &RecoveryLockHandle,
    ) -> Result<(), SleepGuardError> {
        let cmd = if enabled {
            PmsetCommand::EnableLowPower
        } else {
            PmsetCommand::DisableLowPower
        };
        self.run_command(cmd, lock)
    }
}

/// No-op / unsupported double for non-macOS builds and headless tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSleepGuard;

impl SleepGuarding for NoopSleepGuard {
    fn probe_status(&self) -> Result<PmsetLiveStatus, SleepGuardError> {
        Err(SleepGuardError::Unsupported)
    }

    fn run_command(
        &self,
        _cmd: PmsetCommand,
        _lock: &RecoveryLockHandle,
    ) -> Result<(), SleepGuardError> {
        Err(SleepGuardError::Unsupported)
    }
}

/// Live macOS `pmset` sleep guard backed by `/usr/bin/sudo -n /usr/bin/pmset`.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct PmsetSleepGuard {
    pub command_timeout: Duration,
    pub sigterm_grace: Duration,
    pub verify_delay: Duration,
}

#[cfg(target_os = "macos")]
impl Default for PmsetSleepGuard {
    fn default() -> Self {
        Self {
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            sigterm_grace: DEFAULT_SIGTERM_GRACE,
            verify_delay: DEFAULT_DISABLESLEEP_VERIFY_DELAY,
        }
    }
}

#[cfg(target_os = "macos")]
impl PmsetSleepGuard {
    fn run_pmset_read(&self, args: &[&str]) -> Result<String, SleepGuardError> {
        use crate::procguard::LockedSpawn as _;
        use std::io::Read;
        use std::process::{Command, Stdio};

        let mut cmd = Command::new("/usr/bin/pmset");
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn_locked()
            .map_err(|e| SleepGuardError::Io(format!("spawn pmset {}: {e}", args.join(" "))))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(s) = stdout {
                let _ = s.take(64 * 1024).read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(s) = stderr {
                let _ = s.take(16 * 1024).read_to_end(&mut buf);
            }
            buf
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Ok(None) => {
                    // SAFETY: child is still unwaited and owned by us.
                    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
                    let _ = child.wait();
                    return Err(SleepGuardError::Io(format!(
                        "pmset {} timed out",
                        args.join(" ")
                    )));
                }
                Err(e) => {
                    return Err(SleepGuardError::Io(format!(
                        "wait pmset {}: {e}",
                        args.join(" ")
                    )))
                }
            }
        };
        let out_bytes = out_handle.join().unwrap_or_default();
        let err_bytes = err_handle.join().unwrap_or_default();
        if !status.success() {
            return Err(SleepGuardError::CommandFailed {
                code: status.code(),
                stderr: String::from_utf8_lossy(&err_bytes).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out_bytes).into_owned())
    }
}

#[cfg(target_os = "macos")]
impl SleepGuarding for PmsetSleepGuard {
    fn probe_status(&self) -> Result<PmsetLiveStatus, SleepGuardError> {
        let out = self.run_pmset_read(&["-g"])?;
        let mut status = parse_pmset_g(&out);
        if let Ok(custom_out) = self.run_pmset_read(&["-g", "custom"]) {
            if custom_out.lines().any(|l| l.trim() == "Battery Power:") {
                status.low_power_mode = parse_pmset_custom_battery_lpm(&custom_out);
            }
        }
        Ok(status)
    }

    fn run_command(
        &self,
        pmset_cmd: PmsetCommand,
        lock: &RecoveryLockHandle,
    ) -> Result<(), SleepGuardError> {
        use crate::procguard::LockedSpawn as _;
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let child_lock_fd = lock
            .dup_for_child()
            .map_err(|e| SleepGuardError::Io(format!("dup recovery lock for child: {e}")))?;
        let raw_lock_fd = child_lock_fd.as_raw_fd();

        let args = pmset_cmd.args();
        let mut cmd = Command::new("/usr/bin/sudo");
        cmd.arg("-n")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // SAFETY: async-signal-safe `fcntl` clears FD_CLOEXEC only on `raw_lock_fd`
        // so the child inherits the kernel flock across `exec`.
        unsafe {
            cmd.pre_exec(move || {
                let flags = libc::fcntl(raw_lock_fd, libc::F_GETFD);
                if flags < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::fcntl(raw_lock_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let child = cmd
            .spawn_locked()
            .map_err(|e| SleepGuardError::Io(format!("spawn sudo pmset: {e}")))?;
        // Drop parent copy of the dup'd descriptor; the child now holds its own
        // descriptor while `lock` retains the parent's original descriptor.
        drop(child_lock_fd);

        let result = wait_privileged_child(child, self.command_timeout, self.sigterm_grace)?;
        if pmset_cmd == PmsetCommand::DisableSleep {
            if !self.verify_delay.is_zero() {
                std::thread::sleep(self.verify_delay);
            }
            let live = self.probe_status()?;
            if live.sleep_disabled != Some(true) {
                return Err(SleepGuardError::VerificationFailed(format!(
                    "expected SleepDisabled 1 after pmset, got {:?}",
                    live.sleep_disabled
                )));
            }
        }
        Ok(result)
    }
}

/// Bounded child waiter implementing the strict 20s timeout -> SIGTERM + 3s grace
/// (NEVER SIGKILL!) contract. Separated for pure subprocess unit testing without `sudo`.
#[cfg(unix)]
pub(crate) fn wait_privileged_child(
    mut child: std::process::Child,
    command_timeout: Duration,
    sigterm_grace: Duration,
) -> Result<(), SleepGuardError> {
    use std::io::Read;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let _out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr {
            let _ = s.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = std::time::Instant::now() + command_timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let err_bytes = err_handle.join().unwrap_or_default();
                let stderr_text = String::from_utf8_lossy(&err_bytes).trim().to_string();
                if status.success() {
                    return Ok(());
                }
                if stderr_text
                    .to_ascii_lowercase()
                    .contains("password is required")
                    || stderr_text
                        .to_ascii_lowercase()
                        .contains("a password is required")
                {
                    return Err(SleepGuardError::SudoRequired(stderr_text));
                }
                return Err(SleepGuardError::CommandFailed {
                    code: status.code(),
                    stderr: stderr_text,
                });
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let pid = child.id();
                // Timeout reached: send SIGTERM ONLY (never SIGKILL!).
                // SAFETY: `pid` is our unwaited child process.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                let grace_deadline = std::time::Instant::now() + sigterm_grace;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            return Err(SleepGuardError::CommandFailed {
                                code: None,
                                stderr: "privileged command timed out and exited on SIGTERM".into(),
                            });
                        }
                        Ok(None) if std::time::Instant::now() < grace_deadline => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Ok(None) | Err(_) => {
                            // NEVER send SIGKILL to sudo/pmset; surface running PID.
                            return Err(SleepGuardError::PrivilegedCommandRunning { pid });
                        }
                    }
                }
            }
            Err(e) => return Err(SleepGuardError::Io(format!("try_wait failed: {e}"))),
        }
    }
}

// ============================================================================
// ScreenAwake (IOPMAssertionCreateWithProperties)
// ============================================================================

/// Kind of IOKit power assertion requested by [`ScreenAwake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenAssertionKind {
    /// `PreventUserIdleDisplaySleep` (keeps screen lit and system awake).
    DisplaySleep,
    /// `PreventUserIdleSystemSleep` (Tier-0 fallback / screen can dim).
    SystemSleep,
}

impl ScreenAssertionKind {
    pub const fn iokit_type_name(self) -> &'static str {
        match self {
            Self::DisplaySleep => "PreventUserIdleDisplaySleep",
            Self::SystemSleep => "PreventUserIdleSystemSleep",
        }
    }
}

/// Seam for creating, renewing, and releasing IOKit power assertions.
pub trait AssertionBackend: Send + Sync {
    fn create(&self, kind: ScreenAssertionKind, timeout_secs: u64) -> Result<u32, String>;
    fn renew(&self, id: u32, timeout_secs: u64) -> Result<(), String>;
    fn release(&self, id: u32) -> Result<(), String>;
}

/// No-op assertion backend for non-macOS platforms and unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAssertionBackend;

impl AssertionBackend for NoopAssertionBackend {
    fn create(&self, _kind: ScreenAssertionKind, _timeout_secs: u64) -> Result<u32, String> {
        Err("IOKit power assertions are unsupported on this platform".into())
    }

    fn renew(&self, _id: u32, _timeout_secs: u64) -> Result<(), String> {
        Ok(())
    }

    fn release(&self, _id: u32) -> Result<(), String> {
        Ok(())
    }
}

/// Live macOS IOKit `IOPMAssertionCreateWithProperties` backend.
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct MacAssertionBackend;

#[cfg(target_os = "macos")]
mod iokit_assertion {
    use super::ScreenAssertionKind;
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: CFIndex = 4;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithProperties(
            assertion_properties: CFTypeRef,
            assertion_id: *mut u32,
        ) -> libc::kern_return_t;
        fn IOPMAssertionSetProperty(
            assertion_id: u32,
            property_key: CFTypeRef,
            value: CFTypeRef,
        ) -> libc::kern_return_t;
        fn IOPMAssertionRelease(assertion_id: u32) -> libc::kern_return_t;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFRelease(cf: CFTypeRef);
        fn CFDictionaryCreate(
            allocator: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFTypeRef;
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFTypeRef;
        fn CFNumberCreate(
            allocator: CFTypeRef,
            the_type: CFIndex,
            value_ptr: *const c_void,
        ) -> CFTypeRef;
    }

    struct OwnedCf(CFTypeRef);
    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_str(s: &str) -> OwnedCf {
        OwnedCf(unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        })
    }

    fn cf_i64(v: i64) -> OwnedCf {
        OwnedCf(unsafe {
            CFNumberCreate(
                std::ptr::null(),
                K_CF_NUMBER_SINT64_TYPE,
                (&raw const v).cast(),
            )
        })
    }

    pub(super) fn create(kind: ScreenAssertionKind, timeout_secs: u64) -> Result<u32, String> {
        let k_type = cf_str("AssertType");
        let k_name = cf_str("AssertName");
        let k_timeout = cf_str("TimeoutSeconds");
        let k_action = cf_str("TimeoutAction");

        let v_type = cf_str(kind.iokit_type_name());
        let v_name = cf_str("Waylode Keep Awake");
        let timeout_i64 = i64::try_from(timeout_secs.max(1)).unwrap_or(i64::MAX);
        let v_timeout = cf_i64(timeout_i64);
        let v_action = cf_str("TimeoutActionRelease");

        if [
            k_type.0,
            k_name.0,
            k_timeout.0,
            k_action.0,
            v_type.0,
            v_name.0,
            v_timeout.0,
            v_action.0,
        ]
        .iter()
        .any(|p| p.is_null())
        {
            return Err("failed to allocate CoreFoundation assertion properties".into());
        }

        let keys = [k_type.0, k_name.0, k_timeout.0, k_action.0];
        let vals = [v_type.0, v_name.0, v_timeout.0, v_action.0];
        let dict = OwnedCf(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                4,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            )
        });
        if dict.0.is_null() {
            return Err("CFDictionaryCreate returned null".into());
        }

        let mut assertion_id: u32 = 0;
        let kr = unsafe { IOPMAssertionCreateWithProperties(dict.0, &mut assertion_id) };
        if kr != libc::KERN_SUCCESS || assertion_id == 0 {
            return Err(format!("IOPMAssertionCreateWithProperties failed: kr={kr}"));
        }
        Ok(assertion_id)
    }

    pub(super) fn renew(id: u32, timeout_secs: u64) -> Result<(), String> {
        let k_timeout = cf_str("TimeoutSeconds");
        let v_timeout = cf_i64(i64::try_from(timeout_secs.max(1)).unwrap_or(i64::MAX));
        if k_timeout.0.is_null() || v_timeout.0.is_null() {
            return Err("failed to allocate CoreFoundation timeout property".into());
        }
        let kr = unsafe { IOPMAssertionSetProperty(id, k_timeout.0, v_timeout.0) };
        if kr != libc::KERN_SUCCESS {
            return Err(format!("IOPMAssertionSetProperty failed: kr={kr}"));
        }
        Ok(())
    }

    pub(super) fn release(id: u32) -> Result<(), String> {
        let kr = unsafe { IOPMAssertionRelease(id) };
        if kr != libc::KERN_SUCCESS {
            return Err(format!("IOPMAssertionRelease failed: kr={kr}"));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl AssertionBackend for MacAssertionBackend {
    fn create(&self, kind: ScreenAssertionKind, timeout_secs: u64) -> Result<u32, String> {
        iokit_assertion::create(kind, timeout_secs)
    }

    fn renew(&self, id: u32, timeout_secs: u64) -> Result<(), String> {
        iokit_assertion::renew(id, timeout_secs)
    }

    fn release(&self, id: u32) -> Result<(), String> {
        iokit_assertion::release(id)
    }
}

/// Manages an active IOKit power assertion with deadline timeout, renewal on extend,
/// and guaranteed release on drop/end.
pub struct ScreenAwake<B: AssertionBackend> {
    backend: B,
    assertion_id: Option<u32>,
    kind: ScreenAssertionKind,
}

#[cfg(target_os = "macos")]
impl ScreenAwake<MacAssertionBackend> {
    pub fn live() -> Self {
        Self::new(MacAssertionBackend)
    }
}

impl ScreenAwake<NoopAssertionBackend> {
    pub fn noop() -> Self {
        Self::new(NoopAssertionBackend)
    }
}

impl<B: AssertionBackend> ScreenAwake<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            assertion_id: None,
            kind: ScreenAssertionKind::SystemSleep,
        }
    }

    pub fn is_active(&self) -> bool {
        self.assertion_id.is_some()
    }

    pub fn kind(&self) -> ScreenAssertionKind {
        self.kind
    }

    pub fn assertion_id(&self) -> Option<u32> {
        self.assertion_id
    }

    /// Acquires (or replaces) the assertion with the specified `kind` and `timeout_secs`.
    pub fn acquire(&mut self, kind: ScreenAssertionKind, timeout_secs: u64) -> Result<(), String> {
        let _ = self.release();
        let id = self.backend.create(kind, timeout_secs)?;
        self.assertion_id = Some(id);
        self.kind = kind;
        Ok(())
    }

    /// Renews the assertion's timeout on session extend (recreating if needed).
    pub fn renew(&mut self, timeout_secs: u64) -> Result<(), String> {
        let Some(id) = self.assertion_id else {
            return Err("no active power assertion to renew".into());
        };
        if self.backend.renew(id, timeout_secs).is_ok() {
            return Ok(());
        }
        self.acquire(self.kind, timeout_secs)
    }

    /// Releases the active assertion, if any.
    pub fn release(&mut self) -> Result<(), String> {
        if let Some(id) = self.assertion_id.take() {
            return self.backend.release(id);
        }
        Ok(())
    }
}

impl<B: AssertionBackend> Drop for ScreenAwake<B> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn closed_pmset_command_table_matches_exact_four_commands() {
        assert_eq!(
            PmsetCommand::DisableSleep.args(),
            ["/usr/bin/pmset", "-a", "disablesleep", "1"]
        );
        assert_eq!(
            PmsetCommand::RestoreSleep.args(),
            ["/usr/bin/pmset", "-a", "disablesleep", "0"]
        );
        assert_eq!(
            PmsetCommand::EnableLowPower.args(),
            ["/usr/bin/pmset", "-b", "lowpowermode", "1"]
        );
        assert_eq!(
            PmsetCommand::DisableLowPower.args(),
            ["/usr/bin/pmset", "-b", "lowpowermode", "0"]
        );
    }

    #[test]
    fn parse_pmset_g_handles_lowpowermode_macos27_powermode_and_foreign_sleep_disabled() {
        let sample_15 = "\
System-wide power settings:
Currently in use:
 standby              1
 SleepDisabled        1
 lowpowermode         1
";
        assert_eq!(
            parse_pmset_g(sample_15),
            PmsetLiveStatus {
                sleep_disabled: Some(true),
                low_power_mode: Some(true),
            }
        );

        let macos27_auto = "SleepDisabled\t0\npowermode\t0\n";
        assert_eq!(
            parse_pmset_g(macos27_auto),
            PmsetLiveStatus {
                sleep_disabled: Some(false),
                low_power_mode: Some(false),
            }
        );

        let macos27_lpm = "SleepDisabled\t0\npowermode\t1\n";
        assert_eq!(
            parse_pmset_g(macos27_lpm),
            PmsetLiveStatus {
                sleep_disabled: Some(false),
                low_power_mode: Some(true),
            }
        );

        let macos27_high_power = "SleepDisabled\t0\npowermode\t2\n";
        assert_eq!(
            parse_pmset_g(macos27_high_power),
            PmsetLiveStatus {
                sleep_disabled: Some(false),
                low_power_mode: None,
            }
        );

        assert!(is_foreign_sleep_disabled(
            PmsetLiveStatus {
                sleep_disabled: Some(true),
                low_power_mode: Some(false),
            },
            None
        ));
        let mut ours = AwakeSession::default();
        ours.runtime.sleep_disabled_by_us = true;
        assert!(!is_foreign_sleep_disabled(
            PmsetLiveStatus {
                sleep_disabled: Some(true),
                low_power_mode: Some(false),
            },
            Some(&ours)
        ));
    }

    #[test]
    fn parse_pmset_custom_reads_battery_section_ignoring_ac_and_high_power() {
        let laptop_custom = "\
Battery Power:
 lidwake              1
 lowpowermode         1
AC Power:
 lidwake              1
 lowpowermode         0
";
        assert_eq!(parse_pmset_custom_battery_lpm(laptop_custom), Some(true));

        let laptop_high_power = "\
Battery Power:
 powermode            2
AC Power:
 powermode            0
";
        assert_eq!(parse_pmset_custom_battery_lpm(laptop_high_power), None);

        let desktop_custom = "\
AC Power:
 powermode            0
";
        assert_eq!(parse_pmset_custom_battery_lpm(desktop_custom), None);
    }

    #[cfg(unix)]
    #[test]
    fn wait_privileged_child_sends_sigterm_only_and_reports_running_if_still_alive() {
        use crate::procguard::LockedSpawn as _;
        use std::process::{Command, Stdio};

        // Spawn a subprocess that traps SIGTERM and refuses to exit immediately.
        let child = Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let pid = child.id();

        let err =
            wait_privileged_child(child, Duration::from_millis(40), Duration::from_millis(60))
                .unwrap_err();
        assert_eq!(err, SleepGuardError::PrivilegedCommandRunning { pid });

        // Clean up the test shell process ourselves in test cleanup.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        let mut status = 0;
        unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
    }

    #[test]
    fn screen_awake_acquires_renews_and_releases_on_drop() {
        #[derive(Clone, Default)]
        struct FakeBackend {
            events: Arc<Mutex<Vec<String>>>,
        }
        impl AssertionBackend for FakeBackend {
            fn create(&self, kind: ScreenAssertionKind, timeout_secs: u64) -> Result<u32, String> {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("create:{}:{timeout_secs}", kind.iokit_type_name()));
                Ok(77)
            }
            fn renew(&self, id: u32, timeout_secs: u64) -> Result<(), String> {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("renew:{id}:{timeout_secs}"));
                Ok(())
            }
            fn release(&self, id: u32) -> Result<(), String> {
                self.events.lock().unwrap().push(format!("release:{id}"));
                Ok(())
            }
        }

        let backend = FakeBackend::default();
        let events = backend.events.clone();
        {
            let mut awake = ScreenAwake::new(backend);
            awake
                .acquire(ScreenAssertionKind::DisplaySleep, 3600)
                .unwrap();
            assert!(awake.is_active());
            awake.renew(7200).unwrap();
            awake
                .acquire(ScreenAssertionKind::SystemSleep, 1800)
                .unwrap();
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "create:PreventUserIdleDisplaySleep:3600",
                "renew:77:7200",
                "release:77",
                "create:PreventUserIdleSystemSleep:1800",
                "release:77",
            ]
        );
    }
}
