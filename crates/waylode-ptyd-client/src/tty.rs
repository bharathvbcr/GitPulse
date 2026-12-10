//! Raw-mode TTY guard and `SIGWINCH` terminal resize watcher.

use std::io;

/// Terminal viewport dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtySize {
    /// Number of rows.
    pub rows: u16,
    /// Number of columns.
    pub cols: u16,
}

impl Default for TtySize {
    fn default() -> Self {
        Self { rows: 24, cols: 80 }
    }
}

/// Detects the current terminal size via `TIOCGWINSZ` on Unix, falling back to
/// `$LINES`/`$COLUMNS` or `24x80`.
pub fn detect_tty_size() -> TtySize {
    #[cfg(unix)]
    {
        for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
            let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
            // SAFETY: `ws` is a valid `winsize` struct for `TIOCGWINSZ`.
            let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
            if rc == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
                return TtySize {
                    rows: ws.ws_row,
                    cols: ws.ws_col,
                };
            }
        }
    }
    let cols = std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(80);
    let rows = std::env::var("LINES")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(24);
    TtySize { rows, cols }
}

/// RAII raw-mode terminal guard that unconditionally restores the original
/// `termios` attributes on [`Drop`].
pub struct RawModeGuard {
    #[cfg(unix)]
    fd: libc::c_int,
    #[cfg(unix)]
    original: Option<libc::termios>,
}

impl RawModeGuard {
    /// Puts standard input into raw mode if it is a TTY.
    pub fn enter() -> io::Result<Self> {
        #[cfg(unix)]
        {
            let fd = libc::STDIN_FILENO;
            // SAFETY: `isatty` is safe on any file descriptor.
            if unsafe { libc::isatty(fd) } == 0 {
                return Ok(Self { fd, original: None });
            }
            let mut original: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: `original` points to valid memory.
            if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = original;
            // SAFETY: `cfmakeraw` mutates the local `termios` copy.
            unsafe { libc::cfmakeraw(&mut raw) };
            // SAFETY: `tcsetattr` applies the raw `termios` copy to `fd`.
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                fd,
                original: Some(original),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    /// True if raw mode was actually activated on a TTY.
    pub fn is_active(&self) -> bool {
        #[cfg(unix)]
        {
            self.original.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(original) = self.original.take() {
            // SAFETY: Restores the saved `termios` attributes on drop.
            let _ = unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &original) };
        }
    }
}

#[cfg(unix)]
mod winch_unix {
    use super::{detect_tty_size, TtySize};
    use std::sync::atomic::{AtomicBool, Ordering};

    static SIGWINCH_FLAG: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_sigwinch(_sig: libc::c_int) {
        SIGWINCH_FLAG.store(true, Ordering::Release);
    }

    /// Watches for `SIGWINCH` terminal resize signals.
    pub struct WinchWatcher {
        prev: Option<libc::sigaction>,
    }

    impl WinchWatcher {
        /// Installs a `SIGWINCH` signal handler and clears any stale flag.
        pub fn install() -> Self {
            SIGWINCH_FLAG.store(false, Ordering::Release);
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = handle_sigwinch as *const () as usize;
            // SAFETY: `sigemptyset` initializes `sa_mask`.
            unsafe { libc::sigemptyset(&mut action.sa_mask) };
            action.sa_flags = 0;
            let mut prev: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: Installs async-signal-safe atomic flag handler for SIGWINCH.
            let rc = unsafe { libc::sigaction(libc::SIGWINCH, &action, &mut prev) };
            Self {
                prev: (rc == 0).then_some(prev),
            }
        }

        /// Returns the updated [`TtySize`] if `SIGWINCH` fired since the last check.
        pub fn take_resized(&self) -> Option<TtySize> {
            if SIGWINCH_FLAG.swap(false, Ordering::AcqRel) {
                Some(detect_tty_size())
            } else {
                None
            }
        }
    }

    impl Drop for WinchWatcher {
        fn drop(&mut self) {
            if let Some(prev) = self.prev.take() {
                // SAFETY: Restores the previous SIGWINCH handler.
                let _ = unsafe { libc::sigaction(libc::SIGWINCH, &prev, std::ptr::null_mut()) };
            }
        }
    }
}

#[cfg(unix)]
pub use winch_unix::WinchWatcher;

#[cfg(not(unix))]
/// No-op `SIGWINCH` watcher on non-Unix platforms.
pub struct WinchWatcher;

#[cfg(not(unix))]
impl WinchWatcher {
    /// Creates a no-op watcher.
    pub fn install() -> Self {
        Self
    }

    /// Always returns `None` on non-Unix platforms.
    pub fn take_resized(&self) -> Option<TtySize> {
        None
    }
}
