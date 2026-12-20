// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Screen locking support for macOS Keep Awake lid-close transitions.
//!
//! Uses `login.framework`'s private `SACLockScreenImmediate` symbol via `dlopen`
//! and `dlsym` on macOS, strictly opt-in (`lock_screen_on_lid_close`), and
//! surfaces clear errors if the framework, symbol, or call fails. Non-macOS
//! platforms compile cleanly with an unsupported fallback.

use std::fmt;

/// Abstraction over locking the interactive user session screen.
pub trait ScreenLocking: Send + Sync {
    /// Whether this platform implementation supports locking the screen.
    fn is_supported(&self) -> bool;

    /// Immediately locks the screen.
    fn lock_screen(&self) -> Result<(), String>;
}

/// Test double / disabled-mode locker that succeeds without touching the OS.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopScreenLocker;

impl ScreenLocking for NoopScreenLocker {
    fn is_supported(&self) -> bool {
        false
    }

    fn lock_screen(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Non-macOS fallback that refuses cleanly when screen locking is requested.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedScreenLocker;

impl ScreenLocking for UnsupportedScreenLocker {
    fn is_supported(&self) -> bool {
        false
    }

    fn lock_screen(&self) -> Result<(), String> {
        Err("Screen locking is supported only on macOS.".to_string())
    }
}

/// Opt-in helper: only calls `locker.lock_screen()` when `enabled` is true.
/// Returns `Ok(true)` if locked, `Ok(false)` if not enabled.
pub fn lock_if_enabled(enabled: bool, locker: &dyn ScreenLocking) -> Result<bool, String> {
    if !enabled {
        return Ok(false);
    }
    locker.lock_screen()?;
    Ok(true)
}

/// Pure status interpreter for `SACLockScreenImmediate` return codes.
pub fn interpret_sac_status(rc: i32) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "SACLockScreenImmediate failed with non-zero status {rc}"
        ))
    }
}

/// Testable resolver/invoker seam for `SACLockScreenImmediate`.
#[cfg(test)]
pub(crate) fn invoke_with_resolver<F>(resolve: F) -> Result<(), String>
where
    F: FnOnce(&str, &str) -> Result<unsafe extern "C" fn() -> i32, String>,
{
    let func = resolve(
        "/System/Library/PrivateFrameworks/login.framework/Versions/Current/login",
        "SACLockScreenImmediate",
    )?;
    // SAFETY: `func` was resolved for `SACLockScreenImmediate` (no args, returns int).
    let rc = unsafe { func() };
    interpret_sac_status(rc)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::sync::OnceLock;

    const LOGIN_FRAMEWORK_PATH: &str =
        "/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
    const SAC_SYMBOL: &str = "SACLockScreenImmediate";

    #[derive(Clone, Copy)]
    struct SacFn(unsafe extern "C" fn() -> i32);

    // SAFETY: `SACLockScreenImmediate` is a plain C function pointer in a system
    // framework loaded with RTLD_LAZY | RTLD_LOCAL and never unloaded.
    unsafe impl Send for SacFn {}
    unsafe impl Sync for SacFn {}

    impl fmt::Debug for SacFn {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("SacFn(..)")
        }
    }

    static SAC_FN: OnceLock<Result<SacFn, String>> = OnceLock::new();

    fn dlerror_string() -> String {
        // SAFETY: `dlerror` returns either null or a static/thread-local C string.
        let err = unsafe { libc::dlerror() };
        if err.is_null() {
            "unknown dynamic linker error".to_string()
        } else {
            // SAFETY: non-null NUL-terminated error string from `dlerror`.
            unsafe { CStr::from_ptr(err) }
                .to_string_lossy()
                .into_owned()
        }
    }

    fn resolve_sac_fn() -> Result<SacFn, String> {
        let path_c = CString::new(LOGIN_FRAMEWORK_PATH)
            .map_err(|_| "login.framework path contains interior NUL".to_string())?;
        let sym_c = CString::new(SAC_SYMBOL)
            .map_err(|_| "SACLockScreenImmediate symbol contains interior NUL".to_string())?;

        // SAFETY: `path_c` is a valid NUL-terminated path; RTLD_LAZY | RTLD_LOCAL
        // keeps the handle isolated and intentionally resident for process lifetime.
        let handle = unsafe { libc::dlopen(path_c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!(
                "Could not load login.framework ({LOGIN_FRAMEWORK_PATH}): {}",
                dlerror_string()
            ));
        }
        // Clear any prior dlerror before calling dlsym.
        unsafe {
            libc::dlerror();
        }
        // SAFETY: `handle` is non-null from `dlopen` and `sym_c` is NUL-terminated.
        let sym = unsafe { libc::dlsym(handle, sym_c.as_ptr()) };
        if sym.is_null() {
            return Err(format!(
                "Could not resolve {SAC_SYMBOL} in login.framework: {}",
                dlerror_string()
            ));
        }
        // SAFETY: `SACLockScreenImmediate` has C signature `int SACLockScreenImmediate(void)`.
        let func: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(sym) };
        Ok(SacFn(func))
    }

    /// Live macOS screen locker backed by `login.framework` (`SACLockScreenImmediate`).
    #[derive(Debug, Default, Clone, Copy)]
    pub struct LoginFrameworkScreenLocker;

    impl LoginFrameworkScreenLocker {
        pub const fn new() -> Self {
            Self
        }
    }

    impl ScreenLocking for LoginFrameworkScreenLocker {
        fn is_supported(&self) -> bool {
            true
        }

        fn lock_screen(&self) -> Result<(), String> {
            let sac = SAC_FN
                .get_or_init(resolve_sac_fn)
                .as_ref()
                .map_err(Clone::clone)?;
            // SAFETY: `SACLockScreenImmediate` takes no arguments and returns an int status.
            let rc = unsafe { (sac.0)() };
            interpret_sac_status(rc)
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::LoginFrameworkScreenLocker;

#[cfg(target_os = "macos")]
pub type PlatformScreenLocker = LoginFrameworkScreenLocker;

#[cfg(not(target_os = "macos"))]
pub type PlatformScreenLocker = UnsupportedScreenLocker;

impl fmt::Display for UnsupportedScreenLocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UnsupportedScreenLocker")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeLocker {
        calls: AtomicUsize,
        result: Result<(), String>,
    }

    impl FakeLocker {
        fn ok() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                result: Ok(()),
            }
        }

        fn err(msg: &str) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                result: Err(msg.to_string()),
            }
        }
    }

    impl ScreenLocking for FakeLocker {
        fn is_supported(&self) -> bool {
            true
        }

        fn lock_screen(&self) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    extern "C" fn fake_sac_ok() -> i32 {
        0
    }

    extern "C" fn fake_sac_nonzero() -> i32 {
        -53
    }

    #[test]
    fn lock_if_enabled_is_strictly_opt_in() {
        let locker = FakeLocker::ok();
        assert!(!lock_if_enabled(false, &locker).unwrap());
        assert_eq!(locker.calls.load(Ordering::SeqCst), 0);

        assert!(lock_if_enabled(true, &locker).unwrap());
        assert_eq!(locker.calls.load(Ordering::SeqCst), 1);

        let failing = FakeLocker::err("missing symbol");
        let err = lock_if_enabled(true, &failing).unwrap_err();
        assert!(err.contains("missing symbol"));
    }

    #[test]
    fn invoke_with_resolver_surfaces_missing_and_nonzero_errors() {
        let missing_fw = invoke_with_resolver(|_, _| Err("dlopen failed".to_string())).unwrap_err();
        assert!(missing_fw.contains("dlopen failed"));

        let nonzero = invoke_with_resolver(|path, sym| {
            assert!(path.ends_with("login.framework/Versions/Current/login"));
            assert_eq!(sym, "SACLockScreenImmediate");
            Ok(fake_sac_nonzero)
        })
        .unwrap_err();
        assert!(nonzero.contains("-53"));

        assert!(invoke_with_resolver(|_, _| Ok(fake_sac_ok)).is_ok());
    }

    #[test]
    fn noop_and_unsupported_fallbacks_behave_as_expected() {
        let noop = NoopScreenLocker;
        assert!(!noop.is_supported());
        assert!(noop.lock_screen().is_ok());

        let unsupported = UnsupportedScreenLocker;
        assert!(!unsupported.is_supported());
        assert!(unsupported.lock_screen().is_err());
    }
}
