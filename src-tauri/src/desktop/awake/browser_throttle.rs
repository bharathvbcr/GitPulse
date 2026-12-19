// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Chromium-based browser occlusion-throttling detection and safe relaunch.
//!
//! Scans running Chromium, Arc, Brave, Edge, Vivaldi, and Comet browsers for
//! `--disable-backgrounding-occluded-windows` and
//! `--disable-renderer-backgrounding` using start-time bracketed
//! `/bin/ps -o args= -p <pid>` reads (preventing PID-reuse races), and supports
//! a user-confirmed quit -> wait -> `open -b <bundle_id> --args ...` relaunch
//! that preserves the user's remaining flags.

use super::model::ThrottledBrowserInfo;
use std::time::{Duration, Instant};

/// Flags indicating occlusion/background throttling was disabled at browser launch.
pub const THROTTLE_DISABLE_FLAGS: [&str; 2] = [
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
];

/// Supported Chromium-family macOS browser bundles.
pub const SUPPORTED_BROWSER_BUNDLES: [(&str, &str); 9] = [
    ("com.google.Chrome", "Google Chrome"),
    ("com.google.Chrome.canary", "Google Chrome Canary"),
    ("org.chromium.Chromium", "Chromium"),
    ("company.thebrowser.Browser", "Arc"),
    ("company.thebrowser.dia", "Dia"),
    ("com.brave.Browser", "Brave Browser"),
    ("com.microsoft.edgemac", "Microsoft Edge"),
    ("com.vivaldi.Vivaldi", "Vivaldi"),
    ("ai.perplexity.comet", "Comet"),
];

#[cfg(target_os = "macos")]
const PS_TIMEOUT: Duration = Duration::from_secs(3);
const QUIT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Checks if a bundle identifier is a supported Chromium-family browser.
pub fn browser_display_name(bundle_id: &str) -> Option<&'static str> {
    SUPPORTED_BROWSER_BUNDLES
        .iter()
        .find(|(bid, _)| *bid == bundle_id)
        .map(|(_, name)| *name)
        .or_else(|| (bundle_id == "com.perplexity.comet").then_some("Comet"))
}

/// Tokenizes a `ps -o args=` command line while respecting quoted arguments.
pub fn split_ps_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.trim().chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                args.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// Returns which [`THROTTLE_DISABLE_FLAGS`] are missing from `argv` (ignoring
/// `=false` / `=0` explicit opt-outs).
pub fn missing_throttle_disable_flags(argv: &[String]) -> Vec<String> {
    let mut missing = Vec::new();
    for flag in THROTTLE_DISABLE_FLAGS {
        let present = argv.iter().any(|arg| {
            arg == flag || arg == &format!("{flag}=1") || arg == &format!("{flag}=true")
        });
        if !present {
            missing.push(flag.to_string());
        }
    }
    missing
}

/// Builds relaunch `argv[1..]` preserving all existing user-supplied flags and
/// appending [`THROTTLE_DISABLE_FLAGS`] (deduplicated) so Chromium stops
/// throttling occluded/lid-closed windows.
pub fn unthrottled_relaunch_flags(argv: &[String]) -> Vec<String> {
    let mut out: Vec<String> = argv
        .iter()
        .skip(1)
        .filter(|arg| {
            !THROTTLE_DISABLE_FLAGS
                .iter()
                .any(|flag| arg.as_str() == *flag || arg.starts_with(&format!("{flag}=")))
        })
        .cloned()
        .collect();
    for flag in THROTTLE_DISABLE_FLAGS {
        out.push(flag.to_string());
    }
    out
}

/// Reads `/bin/ps -o args= -p <pid>` bracketed by `start_of(pid)` before and
/// after execution so a recycled PID is never misattributed.
pub fn read_bracketed_ps_args(
    pid: i32,
    start_of: &dyn Fn(i32) -> Option<u64>,
    run_ps: &dyn Fn(i32) -> Result<String, String>,
) -> Result<Option<(u64, Vec<String>)>, String> {
    if pid <= 1 {
        return Ok(None);
    }
    let Some(before) = start_of(pid) else {
        return Ok(None);
    };
    let raw = run_ps(pid)?;
    let Some(after) = start_of(pid) else {
        return Ok(None);
    };
    if before != after {
        return Err(format!(
            "pid {pid} start time changed during ps read ({before} -> {after}); possible PID reuse"
        ));
    }
    Ok(Some((before, split_ps_args(&raw))))
}

/// Abstraction over inspecting running browsers and performing quit-wait-open relaunch.
pub trait BrowserControlling: Send + Sync {
    fn is_supported(&self) -> bool;
    /// Returns `(pid, bundle_id, name)` for running supported browsers.
    fn running_browsers(&self) -> Vec<(i32, String, String)>;
    fn process_start_us(&self, pid: i32) -> Option<u64>;
    fn read_ps_args(&self, pid: i32) -> Result<String, String>;
    fn request_graceful_quit(&self, pid: i32, started_at_us: u64) -> Result<(), String>;
    fn open_bundle_with_args(&self, bundle_id: &str, args: &[String]) -> Result<(), String>;
}

/// No-op fallback for unsupported platforms and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBrowserControl;

impl BrowserControlling for NoopBrowserControl {
    fn is_supported(&self) -> bool {
        false
    }

    fn running_browsers(&self) -> Vec<(i32, String, String)> {
        Vec::new()
    }

    fn process_start_us(&self, _pid: i32) -> Option<u64> {
        None
    }

    fn read_ps_args(&self, _pid: i32) -> Result<String, String> {
        Err("Browser throttling scan is supported only on macOS.".into())
    }

    fn request_graceful_quit(&self, _pid: i32, _started_at_us: u64) -> Result<(), String> {
        Err("Browser relaunch is supported only on macOS.".into())
    }

    fn open_bundle_with_args(&self, _bundle_id: &str, _args: &[String]) -> Result<(), String> {
        Err("Browser relaunch is supported only on macOS.".into())
    }
}

/// Scans running supported browsers using start-time bracketed `ps` reads and
/// returns those missing Chromium's occlusion-throttling disable flags.
pub fn scan_throttled_browsers(ctrl: &dyn BrowserControlling) -> Vec<ThrottledBrowserInfo> {
    if !ctrl.is_supported() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (pid, bundle_id, name) in ctrl.running_browsers() {
        let Ok(Some((started_at_us, argv))) =
            read_bracketed_ps_args(pid, &|p| ctrl.process_start_us(p), &|p| {
                ctrl.read_ps_args(p)
            })
        else {
            continue;
        };
        let missing_flags = missing_throttle_disable_flags(&argv);
        if !missing_flags.is_empty() {
            out.push(ThrottledBrowserInfo {
                bundle_id,
                name,
                pid,
                flags: missing_flags,
                started_at_us,
            });
        }
    }
    out
}

/// Performs a safe quit -> wait -> open relaunch for `target`, appending the
/// occlusion-throttling disable flags while preserving all other user flags.
pub fn relaunch_browser_unthrottled(
    ctrl: &dyn BrowserControlling,
    bundle_id: &str,
    pid: i32,
    expected_started_at_us: u64,
    quit_timeout: Duration,
    poll_interval: Duration,
) -> Result<(), String> {
    if !ctrl.is_supported() {
        return Err("Browser relaunch is supported only on macOS.".into());
    }
    if browser_display_name(bundle_id).is_none() {
        return Err(format!("Unsupported browser bundle {bundle_id:?}"));
    }

    let Some((live_start, argv)) =
        read_bracketed_ps_args(pid, &|p| ctrl.process_start_us(p), &|p| {
            ctrl.read_ps_args(p)
        })?
    else {
        return Err(format!("Browser pid {pid} is no longer running"));
    };
    if live_start != expected_started_at_us {
        return Err(format!(
            "Browser pid {pid} was recycled ({expected_started_at_us} -> {live_start}); aborting relaunch"
        ));
    }

    let relaunch_flags = unthrottled_relaunch_flags(&argv);
    ctrl.request_graceful_quit(pid, expected_started_at_us)?;

    let started = Instant::now();
    while ctrl.process_start_us(pid) == Some(expected_started_at_us) {
        if started.elapsed() >= quit_timeout {
            return Err(format!(
                "Browser {bundle_id} (pid {pid}) did not quit within {}s; relaunch aborted to avoid data loss",
                quit_timeout.as_secs()
            ));
        }
        std::thread::sleep(poll_interval);
    }

    ctrl.open_bundle_with_args(bundle_id, &relaunch_flags)
}

/// Convenience wrapper using the production quit wait and poll interval.
pub fn relaunch_browser_default(
    ctrl: &dyn BrowserControlling,
    bundle_id: &str,
    pid: i32,
    expected_started_at_us: u64,
) -> Result<(), String> {
    relaunch_browser_unthrottled(
        ctrl,
        bundle_id,
        pid,
        expected_started_at_us,
        QUIT_WAIT_TIMEOUT,
        QUIT_POLL_INTERVAL,
    )
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::{NSArray, NSString};

    /// Live macOS Chromium-family browser scanner and relauncher.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct MacBrowserControl;

    impl MacBrowserControl {
        pub const fn new() -> Self {
            Self
        }
    }

    impl BrowserControlling for MacBrowserControl {
        fn is_supported(&self) -> bool {
            true
        }

        fn running_browsers(&self) -> Vec<(i32, String, String)> {
            autoreleasepool(|_| {
                // SAFETY: NSWorkspace.sharedWorkspace.runningApplications is standard AppKit API.
                unsafe {
                    let ws: Option<Retained<AnyObject>> =
                        msg_send![class!(NSWorkspace), sharedWorkspace];
                    let Some(ws) = ws else {
                        return Vec::new();
                    };
                    let apps: Option<Retained<NSArray<AnyObject>>> =
                        msg_send![&*ws, runningApplications];
                    let Some(apps) = apps else {
                        return Vec::new();
                    };
                    let mut out = Vec::new();
                    for app in apps.iter() {
                        let pid: i32 = msg_send![&*app, processIdentifier];
                        let terminated: Bool = msg_send![&*app, isTerminated];
                        if pid <= 1 || terminated.as_bool() {
                            continue;
                        }
                        let bundle: Option<Retained<NSString>> = msg_send![&*app, bundleIdentifier];
                        let Some(bundle_id) = bundle.map(|b| b.to_string()) else {
                            continue;
                        };
                        let Some(default_name) = browser_display_name(&bundle_id) else {
                            continue;
                        };
                        let name: Option<Retained<NSString>> = msg_send![&*app, localizedName];
                        out.push((
                            pid,
                            bundle_id,
                            name.map(|n| n.to_string())
                                .unwrap_or_else(|| default_name.to_string()),
                        ));
                    }
                    out
                }
            })
        }

        fn process_start_us(&self, pid: i32) -> Option<u64> {
            u32::try_from(pid)
                .ok()
                .and_then(crate::sysload::process_start_us)
        }

        fn read_ps_args(&self, pid: i32) -> Result<String, String> {
            let pid_str = pid.to_string();
            let output = crate::engine::process::capture_command(
                "/bin/ps",
                &["-o", "args=", "-p", &pid_str],
                None,
                PS_TIMEOUT,
                &[],
            )
            .map_err(|e| format!("/bin/ps failed for pid {pid}: {}", e.message()))?;
            if !output.success {
                return Err(format!(
                    "/bin/ps exited {} for pid {pid}",
                    output.status_code
                ));
            }
            Ok(output.stdout_text())
        }

        fn request_graceful_quit(&self, pid: i32, started_at_us: u64) -> Result<(), String> {
            // Try AppKit NSRunningApplication.terminate first, then fall back to SIGTERM via procguard.
            let terminated_via_appkit = autoreleasepool(|_| unsafe {
                let app: Option<Retained<AnyObject>> = msg_send![
                    class!(NSRunningApplication),
                    runningApplicationWithProcessIdentifier: pid
                ];
                let Some(app) = app else {
                    return false;
                };
                let ok: Bool = msg_send![&*app, terminate];
                ok.as_bool()
            });
            if terminated_via_appkit {
                return Ok(());
            }
            let start_of = |p: i32| {
                u32::try_from(p)
                    .ok()
                    .and_then(crate::sysload::process_start_us)
            };
            crate::procguard::signal::signal_process(
                pid,
                started_at_us,
                &start_of,
                libc::SIGTERM,
                "awake_browser_relaunch",
            )
            .map_err(|e| format!("Could not request graceful quit for pid {pid}: {e}"))
        }

        fn open_bundle_with_args(&self, bundle_id: &str, args: &[String]) -> Result<(), String> {
            let mut open_args: Vec<&str> = vec!["-b", bundle_id];
            if !args.is_empty() {
                open_args.push("--args");
                for a in args {
                    open_args.push(a.as_str());
                }
            }
            let output = crate::engine::process::capture_command(
                "/usr/bin/open",
                &open_args,
                None,
                Duration::from_secs(10),
                &[],
            )
            .map_err(|e| format!("/usr/bin/open failed: {}", e.message()))?;
            if !output.success {
                return Err(format!(
                    "/usr/bin/open -b {bundle_id} exited {}: {}",
                    output.status_code,
                    output.stderr_text()
                ));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::MacBrowserControl;

#[cfg(target_os = "macos")]
pub type PlatformBrowserControl = MacBrowserControl;

#[cfg(not(target_os = "macos"))]
pub type PlatformBrowserControl = NoopBrowserControl;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeBrowserCtrl {
        browsers: Vec<(i32, String, String)>,
        starts: Mutex<HashMap<i32, u64>>,
        ps_lines: Mutex<HashMap<i32, String>>,
        quit_succeeds: bool,
        opened: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl BrowserControlling for FakeBrowserCtrl {
        fn is_supported(&self) -> bool {
            true
        }

        fn running_browsers(&self) -> Vec<(i32, String, String)> {
            self.browsers.clone()
        }

        fn process_start_us(&self, pid: i32) -> Option<u64> {
            self.starts.lock().unwrap().get(&pid).copied()
        }

        fn read_ps_args(&self, pid: i32) -> Result<String, String> {
            let line = self
                .ps_lines
                .lock()
                .unwrap()
                .get(&pid)
                .cloned()
                .unwrap_or_default();
            Ok(line)
        }

        fn request_graceful_quit(&self, pid: i32, _started_at_us: u64) -> Result<(), String> {
            if self.quit_succeeds {
                self.starts.lock().unwrap().remove(&pid);
            }
            Ok(())
        }

        fn open_bundle_with_args(&self, bundle_id: &str, args: &[String]) -> Result<(), String> {
            self.opened
                .lock()
                .unwrap()
                .push((bundle_id.to_string(), args.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn scans_throttled_browsers_and_relaunches_adding_disable_flags_and_preserving_user_flags() {
        let ctrl = FakeBrowserCtrl {
            browsers: vec![
                (101, "com.google.Chrome".into(), "Google Chrome".into()),
                (102, "company.thebrowser.Browser".into(), "Arc".into()),
            ],
            starts: Mutex::new(HashMap::from([(101, 555_000), (102, 666_000)])),
            ps_lines: Mutex::new(HashMap::from([
                (
                    101,
                    "\"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome\" --profile-directory=\"Profile 2\" --remote-debugging-port=9222".into(),
                ),
                (
                    102,
                    "/Applications/Arc.app/Contents/MacOS/Arc --disable-backgrounding-occluded-windows --disable-renderer-backgrounding".into(),
                ),
            ])),
            quit_succeeds: true,
            opened: Mutex::new(Vec::new()),
        };

        let found = scan_throttled_browsers(&ctrl);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].bundle_id, "com.google.Chrome");
        assert_eq!(
            found[0].flags,
            vec![
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding"
            ]
        );

        relaunch_browser_unthrottled(
            &ctrl,
            "com.google.Chrome",
            101,
            555_000,
            Duration::from_millis(100),
            Duration::from_millis(5),
        )
        .unwrap();

        let opened = ctrl.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, "com.google.Chrome");
        assert_eq!(
            opened[0].1,
            vec![
                "--profile-directory=Profile 2",
                "--remote-debugging-port=9222",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding"
            ]
        );
    }

    #[test]
    fn bracketed_ps_detects_pid_reuse_and_quit_timeout_aborts_relaunch() {
        let tick = std::cell::Cell::new(0u64);
        let start_of = |_pid: i32| {
            let n = tick.get() + 1;
            tick.set(n);
            Some(if n == 1 { 100 } else { 200 })
        };
        let err =
            read_bracketed_ps_args(900, &start_of, &|_| Ok("chrome --foo".into())).unwrap_err();
        assert!(err.contains("PID reuse"));

        let stuck_ctrl = FakeBrowserCtrl {
            browsers: vec![(101, "com.brave.Browser".into(), "Brave Browser".into())],
            starts: Mutex::new(HashMap::from([(101, 555_000)])),
            ps_lines: Mutex::new(HashMap::from([(
                101,
                "/Applications/Brave.app/MacOS/Brave --disable-renderer-backgrounding".into(),
            )])),
            quit_succeeds: false,
            opened: Mutex::new(Vec::new()),
        };
        let err2 = relaunch_browser_unthrottled(
            &stuck_ctrl,
            "com.brave.Browser",
            101,
            555_000,
            Duration::from_millis(15),
            Duration::from_millis(5),
        )
        .unwrap_err();
        assert!(err2.contains("did not quit"));
        assert!(stuck_ctrl.opened.lock().unwrap().is_empty());
    }
}
