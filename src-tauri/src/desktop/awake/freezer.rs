// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! App and process freezing (`SIGSTOP`/`SIGCONT`) for Keep Awake lid-closed mode.
//!
//! Safety and disjointness invariants:
//! - Pure [`FreezePlanner`] separates candidate filtering from OS signalling.
//! - Hard denylist ALWAYS spares:
//!   - `com.apple.*`
//!   - Waylode's own bundle ID (`dev.vbcr.waylode`, legacy `com.gitpulse.*`) and
//!     own host process tree (`self`, `ppid`, `pgrp`, `sid`)
//!   - `com.docker.docker` (managed exclusively by [`super::docker::DockerRule`])
//!   - user-configured `agent_list`
//!   - Waylode/suite binaries (`waylode`, `wayloded`, `waylode-ptyd`,
//!     `waylode-mcp`, `waylode-hook`, `devmap`, `manvi`)
//! - When `freeze_all_apps` is enabled, a built-in protected set spares editors,
//!   terminals, agent hosts, browsers, VPN/local runtimes, meeting/recording/
//!   dictation apps, and their helper prefixes.
//! - Disjointness from `sysload::relief`: NEVER freezes processes already stopped
//!   (`p_stat == SSTOP`) and NEVER freezes any PID present in
//!   `<config>/relief/journal.v1.json`.
//! - Sends `SIGSTOP`/`SIGCONT` exclusively via
//!   `crate::procguard::signal::signal_process` after re-checking `ppid` and
//!   `boot_session`.

use super::model::{AwakeConfig, FrozenProcess, RunningAppInfo};
#[cfg(unix)]
use crate::procguard::signal::Me;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

/// Hard-denylisted suite binary stems that are never frozen under any config.
pub const SUITE_BINARIES: [&str; 7] = [
    "waylode",
    "wayloded",
    "waylode-ptyd",
    "waylode-mcp",
    "waylode-hook",
    "devmap",
    "manvi",
];

/// Waylode's own bundle identifiers (current + legacy).
pub const OWN_BUNDLE_IDS: [&str; 3] = ["dev.vbcr.waylode", "dev.vbcr.gitpulse", "com.gitpulse.app"];

/// Built-in protected bundle IDs when `freeze_all_apps` is enabled.
/// Covers editors, terminals, agent hosts, browsers, VPN/local runtimes, and
/// meeting/recording/dictation apps.
pub const PROTECTED_BUNDLE_IDS: &[&str] = &[
    // Editors & IDEs
    "com.microsoft.VSCode",
    "com.microsoft.VSCodeInsiders",
    "com.todesktop.230313mzl4w4u92", // Cursor
    "com.google.antigravity",
    "com.exafunction.windsurf",
    "dev.zed.Zed",
    "com.sublimetext.4",
    "com.sublimetext.3",
    "com.panic.Nova",
    "com.barebones.bbedit",
    "org.vim.MacVim",
    "com.neovide.neovide",
    // Terminals
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "org.alacritty",
    "net.kovidgoyal.kitty",
    "com.github.wez.wezterm",
    "dev.warp.Warp-Stable",
    "com.raphaelamorim.rio",
    "co.zeit.hyper",
    "org.tabby",
    // Agent hosts
    "com.anthropic.claudefordesktop",
    "com.openai.chat",
    "ai.elementlabs.lmstudio",
    "com.electron.ollama",
    "jan.ai.app",
    // Browsers
    "com.google.Chrome",
    "com.google.Chrome.canary",
    "org.chromium.Chromium",
    "company.thebrowser.Browser", // Arc
    "company.thebrowser.dia",     // Dia
    "com.brave.Browser",
    "com.microsoft.edgemac",
    "com.vivaldi.Vivaldi",
    "org.mozilla.firefox",
    "org.mozilla.firefoxdeveloperedition",
    "app.zen-browser.zen",
    "com.operasoftware.Opera",
    "com.kagi.kagimacOS",
    "ai.perplexity.comet",
    "com.perplexity.comet",
    // VPN & local runtimes
    "io.tailscale.ipn.macos",
    "com.cloudflare.1dot1dot1dot1.macos",
    "net.mullvad.vpn",
    "com.wireguard.macos",
    "com.viscosityvpn.Viscosity",
    "net.tunnelblick.tunnelblick",
    "dev.orbstack.OrbStack",
    "io.podman_desktop.PodmanDesktop",
    "io.rancherdesktop.app",
    // Meeting, recording, and dictation apps
    "us.zoom.xos",
    "com.microsoft.teams2",
    "com.microsoft.teams",
    "com.cisco.webexmeetingsapp",
    "com.obsproject.obs-studio",
    "com.loom.desktop",
    "com.timpler.screenstudio",
    "pl.maketheweb.cleanshotx",
    "com.superduper.superwhisper",
    "com.wispr.flow",
    "com.goodsnooze.MacWhisper",
    "ai.krisp.krispMac",
    "com.descript.ScreenRecorder",
];

/// Bundle ID prefixes protected in `freeze_all_apps` mode (including JetBrains IDEs
/// and helper processes spawned under protected bundles).
pub const PROTECTED_BUNDLE_PREFIXES: &[&str] = &[
    "com.jetbrains.",
    "com.microsoft.VSCode.",
    "com.google.Chrome.",
    "org.chromium.",
    "company.thebrowser.",
    "com.brave.Browser.",
    "com.microsoft.edgemac.",
    "com.vivaldi.Vivaldi.",
    "org.mozilla.",
    "com.anthropic.claudefordesktop.",
    "com.todesktop.230313mzl4w4u92.",
    "com.google.antigravity.",
    "us.zoom.",
];

/// Process binary names protected in `freeze_all_apps` mode (e.g. CLI local
/// runtimes, VPN daemons, and agent tools).
pub const PROTECTED_BINARY_NAMES: &[&str] = &[
    "claude",
    "codex",
    "agy",
    "ollama",
    "tailscaled",
    "wireguard-go",
    "colima",
    "limactl",
    "orbstack",
    "ngrok",
    "ssh",
    "tmux",
    "screen",
];

const RELIEF_JOURNAL_MAX_BYTES: u64 = 4 << 20;

#[derive(Debug, Deserialize)]
struct ReliefJournalFile {
    #[serde(default)]
    entries: Vec<ReliefJournalEntry>,
}

#[derive(Debug, Deserialize)]
struct ReliefJournalEntry {
    pid: i32,
}

/// Reads `<config_dir>/relief/journal.v1.json` safely (`O_NOFOLLOW`, bounded read)
/// and returns all PIDs currently held by `sysload::relief`.
///
/// Fails closed with `Err` if the journal exists but is a symlink, oversized,
/// or unreadable/corrupt so the awake freezer never races `sysload::relief`.
pub fn read_relief_journal_pids(config_dir: &Path) -> Result<HashSet<i32>, String> {
    use std::io::Read as _;
    let path = config_dir.join("relief").join("journal.v1.json");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(format!("Cannot stat {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Refusing non-regular relief journal {}",
                    path.display()
                ));
            }
            if meta.len() > RELIEF_JOURNAL_MAX_BYTES {
                return Err("Relief journal exceeds 4 MiB safety bound".into());
            }
        }
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut raw = Vec::new();
    opts.open(&path)
        .and_then(|f| f.take(RELIEF_JOURNAL_MAX_BYTES + 1).read_to_end(&mut raw))
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if raw.len() as u64 > RELIEF_JOURNAL_MAX_BYTES {
        return Err("Relief journal exceeds 4 MiB safety bound".into());
    }
    let parsed: ReliefJournalFile = serde_json::from_slice(&raw)
        .map_err(|e| format!("Corrupt relief journal {}: {e}", path.display()))?;
    Ok(parsed.entries.into_iter().map(|e| e.pid).collect())
}

/// A process candidate inspected by [`FreezePlanner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCandidate {
    pub pid: i32,
    pub ppid: i32,
    pub pgrp: i32,
    pub sid: i32,
    pub started_at_us: u64,
    pub boot_session: String,
    pub bundle_id: Option<String>,
    pub name: String,
    pub exec_name: Option<String>,
    pub is_stopped: bool,
}

/// Checks whether a bundle identifier belongs to the hard denylist (never frozen
/// even if listed in `freeze_list`).
pub fn is_hard_denylisted_bundle(bundle_id: &str, own_bundle_id: Option<&str>) -> bool {
    if bundle_id.starts_with("com.apple.") || bundle_id == "com.docker.docker" {
        return true;
    }
    if OWN_BUNDLE_IDS.contains(&bundle_id) {
        return true;
    }
    if let Some(own) = own_bundle_id {
        if bundle_id == own {
            return true;
        }
    }
    false
}

/// Checks whether a process binary/command name is one of the Waylode/suite binaries.
pub fn is_suite_binary(name: &str, exec_name: Option<&str>) -> bool {
    let matches_stem = |raw: &str| {
        let base = Path::new(raw)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(raw);
        SUITE_BINARIES.contains(&base)
    };
    matches_stem(name) || exec_name.is_some_and(matches_stem)
}

/// Checks whether a bundle ID or binary belongs to the built-in protected set
/// used by `freeze_all_apps` (editors, terminals, agent hosts, browsers, VPN/local
/// runtimes, meeting/recording/dictation apps, plus helper prefixes).
pub fn is_builtin_protected(bundle_id: Option<&str>, name: &str, exec_name: Option<&str>) -> bool {
    if let Some(bid) = bundle_id {
        if PROTECTED_BUNDLE_IDS.contains(&bid) {
            return true;
        }
        if PROTECTED_BUNDLE_PREFIXES
            .iter()
            .any(|prefix| bid.starts_with(prefix))
        {
            return true;
        }
        // Protect helper variants of any protected parent bundle ID
        // (e.g. `<protected>.helper` or `<protected>.renderer`).
        if PROTECTED_BUNDLE_IDS.iter().any(|parent| {
            bid.strip_prefix(parent)
                .is_some_and(|rest| rest.starts_with('.'))
        }) {
            return true;
        }
    }
    let check_bin = |raw: &str| {
        let base = Path::new(raw)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(raw);
        PROTECTED_BINARY_NAMES.contains(&base)
    };
    check_bin(name) || exec_name.is_some_and(check_bin)
}

#[cfg(unix)]
fn matches_user_list(entry_list: &[String], candidate: &ProcessCandidate) -> bool {
    for raw in entry_list {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if let Some(bid) = candidate.bundle_id.as_deref() {
            if bid == item {
                return true;
            }
            if bid
                .strip_prefix(item)
                .is_some_and(|rest| rest.starts_with('.'))
            {
                return true;
            }
        }
        if candidate.name == item || candidate.exec_name.as_deref() == Some(item) {
            return true;
        }
    }
    false
}

/// Pure candidate planner for Keep Awake app freezing. Unix only: it reasons
/// about process groups and sessions, which Windows does not have, and only
/// the macOS freezer calls it.
#[cfg(unix)]
pub struct FreezePlanner;

#[cfg(unix)]
impl FreezePlanner {
    /// Selects which candidates should receive `SIGSTOP` given `config`,
    /// `relief_pids`, our own process tree `me`, `own_bundle_id`, and
    /// `current_boot_session`.
    pub fn plan<'a>(
        candidates: &'a [ProcessCandidate],
        config: &AwakeConfig,
        relief_pids: &HashSet<i32>,
        me: Me,
        own_bundle_id: Option<&str>,
        current_boot_session: &str,
    ) -> Vec<&'a ProcessCandidate> {
        let mut selected = Vec::new();
        for c in candidates {
            if c.pid <= 1 || c.started_at_us == 0 {
                continue;
            }
            if c.boot_session != current_boot_session {
                continue;
            }
            // Never signal self, parent, process group, or session.
            if c.pid == me.pid
                || c.pid == me.ppid
                || c.pid == me.pgrp
                || c.pid == me.sid
                || c.pgrp == me.pgrp
                || c.sid == me.sid
            {
                continue;
            }
            // Disjointness from sysload::relief: skip already-stopped processes
            // and any PID currently tracked in relief/journal.v1.json.
            if c.is_stopped || relief_pids.contains(&c.pid) {
                continue;
            }
            // Hard denylist: suite binaries & protected system/app bundle IDs.
            if is_suite_binary(&c.name, c.exec_name.as_deref()) {
                continue;
            }
            if let Some(bid) = c.bundle_id.as_deref() {
                if is_hard_denylisted_bundle(bid, own_bundle_id) {
                    continue;
                }
            }
            // User-configured agent_list is always spared.
            if matches_user_list(&config.agent_list, c) {
                continue;
            }

            let in_freeze_list = matches_user_list(&config.freeze_list, c);
            if in_freeze_list {
                selected.push(c);
            } else if config.freeze_all_apps {
                // Only freeze GUI apps (those carrying a non-protected bundle ID)
                // when freeze_all_apps is enabled, never arbitrary background daemons.
                let has_bundle = c.bundle_id.is_some();
                if has_bundle
                    && !is_builtin_protected(
                        c.bundle_id.as_deref(),
                        &c.name,
                        c.exec_name.as_deref(),
                    )
                {
                    selected.push(c);
                }
            }
        }
        selected
    }
}

/// Abstraction over process scanning and `SIGSTOP`/`SIGCONT` delivery.
pub trait Freezing: Send + Sync {
    fn is_supported(&self) -> bool;
    fn list_running_apps(
        &self,
        config: &AwakeConfig,
        own_bundle_id: Option<&str>,
    ) -> Result<Vec<RunningAppInfo>, String>;
    fn freeze_candidates_journaled(
        &self,
        config: &AwakeConfig,
        config_dir: &Path,
        own_bundle_id: Option<&str>,
        current_boot_session: &str,
        already_frozen: &[FrozenProcess],
        on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
    ) -> Result<Vec<FrozenProcess>, String>;
    fn freeze_candidates(
        &self,
        config: &AwakeConfig,
        config_dir: &Path,
        own_bundle_id: Option<&str>,
        current_boot_session: &str,
        already_frozen: &[FrozenProcess],
    ) -> Result<Vec<FrozenProcess>, String> {
        let mut noop = |_entry: &FrozenProcess| Ok(());
        self.freeze_candidates_journaled(
            config,
            config_dir,
            own_bundle_id,
            current_boot_session,
            already_frozen,
            &mut noop,
        )
    }
    fn thaw_processes(
        &self,
        frozen: &[FrozenProcess],
        current_boot_session: &str,
    ) -> (Vec<FrozenProcess>, Vec<String>);
    fn freeze_docker_processes_journaled(
        &self,
        config_dir: &Path,
        current_boot_session: &str,
        already_frozen: &[FrozenProcess],
        on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
    ) -> Result<Vec<FrozenProcess>, String>;
    fn freeze_docker_processes(
        &self,
        config_dir: &Path,
        current_boot_session: &str,
        already_frozen: &[FrozenProcess],
    ) -> Result<Vec<FrozenProcess>, String> {
        let mut noop = |_entry: &FrozenProcess| Ok(());
        self.freeze_docker_processes_journaled(
            config_dir,
            current_boot_session,
            already_frozen,
            &mut noop,
        )
    }
}

/// No-op freezer for tests and unsupported platforms.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopFreezer;

impl Freezing for NoopFreezer {
    fn is_supported(&self) -> bool {
        false
    }

    fn list_running_apps(
        &self,
        _config: &AwakeConfig,
        _own_bundle_id: Option<&str>,
    ) -> Result<Vec<RunningAppInfo>, String> {
        Ok(Vec::new())
    }

    fn freeze_candidates_journaled(
        &self,
        _config: &AwakeConfig,
        _config_dir: &Path,
        _own_bundle_id: Option<&str>,
        _current_boot_session: &str,
        _already_frozen: &[FrozenProcess],
        _on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
    ) -> Result<Vec<FrozenProcess>, String> {
        Ok(Vec::new())
    }

    fn thaw_processes(
        &self,
        _frozen: &[FrozenProcess],
        _current_boot_session: &str,
    ) -> (Vec<FrozenProcess>, Vec<String>) {
        (Vec::new(), Vec::new())
    }

    fn freeze_docker_processes_journaled(
        &self,
        _config_dir: &Path,
        _current_boot_session: &str,
        _already_frozen: &[FrozenProcess],
        _on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
    ) -> Result<Vec<FrozenProcess>, String> {
        Ok(Vec::new())
    }
}

/// Re-checks `ppid` and `boot_session` before signalling via `procguard::signal::signal_process`.
#[cfg(unix)]
pub fn send_verified_sigstop(
    pid: i32,
    expected_ppid: i32,
    expected_started_us: u64,
    expected_boot_session: &str,
    live_facts: &dyn Fn(i32) -> Option<(i32, u64, bool, String)>,
    signal_fn: &dyn Fn(i32, u64, i32, &str) -> std::io::Result<()>,
) -> Result<(), String> {
    let Some((live_ppid, live_started_us, is_stopped, live_boot)) = live_facts(pid) else {
        return Err(format!("pid {pid} is no longer running"));
    };
    if live_boot != expected_boot_session {
        return Err(format!(
            "pid {pid} boot_session mismatch (expected {expected_boot_session}, got {live_boot})"
        ));
    }
    if live_ppid != expected_ppid {
        return Err(format!(
            "pid {pid} ppid changed ({expected_ppid} -> {live_ppid}); refusing SIGSTOP"
        ));
    }
    if live_started_us != expected_started_us {
        return Err(format!("pid {pid} start time changed; refusing SIGSTOP"));
    }
    if is_stopped {
        return Err(format!(
            "pid {pid} is already stopped (SSTOP); refusing SIGSTOP"
        ));
    }
    signal_fn(pid, expected_started_us, libc::SIGSTOP, "awake_freeze")
        .map_err(|e| format!("SIGSTOP failed for pid {pid}: {e}"))
}

/// Re-checks `boot_session` before sending `SIGCONT` via `procguard::signal::signal_process`.
#[cfg(unix)]
pub fn send_verified_sigcont(
    entry: &FrozenProcess,
    current_boot_session: &str,
    signal_fn: &dyn Fn(i32, u64, i32, &str) -> std::io::Result<()>,
) -> Result<bool, String> {
    if entry.boot_session != current_boot_session {
        // Different boot session: the PID cannot belong to the frozen process.
        return Ok(false);
    }
    match signal_fn(entry.pid, entry.started_at_us, libc::SIGCONT, "awake_thaw") {
        Ok(()) => Ok(true),
        Err(err)
            if err.raw_os_error() == Some(libc::ESRCH)
                || (crate::procguard::signal::is_refusal(&err)
                    && (err.to_string().contains("no longer running")
                        || err.to_string().contains("different process"))) =>
        {
            Ok(false)
        }
        Err(err) => Err(format!("SIGCONT failed for pid {}: {err}", entry.pid)),
    }
}

#[cfg(not(unix))]
pub fn send_verified_sigcont(
    _entry: &FrozenProcess,
    _current_boot_session: &str,
    _signal_fn: &dyn Fn(i32, u64, i32, &str) -> std::io::Result<()>,
) -> Result<bool, String> {
    Ok(false)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSArray, NSString};

    const POLICY_REGULAR: isize = 0;

    fn read_boot_session_uuid() -> String {
        let mut buf = [0u8; 128];
        let mut size = buf.len();
        // SAFETY: `buf` is a live buffer of `size` bytes.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return String::new();
        }
        std::ffi::CStr::from_bytes_until_nul(&buf[..size.min(buf.len())])
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn os_process_facts(pid: i32) -> Option<(i32, i32, i32, u64, bool, String)> {
        let size = std::mem::size_of::<libc::proc_bsdinfo>();
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        // SAFETY: `info` matches `PROC_PIDTBSDINFO` layout and size is checked.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size as i32,
            )
        };
        if usize::try_from(written).ok() != Some(size) {
            return None;
        }
        // SAFETY: fully initialized by kernel above.
        let info = unsafe { info.assume_init() };
        if info.pbi_status == libc::SZOMB {
            return None;
        }
        let start_us = info
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec);
        let mut name_bytes: Vec<u8> = info
            .pbi_name
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        if name_bytes.is_empty() {
            name_bytes = info
                .pbi_comm
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8)
                .collect();
        }
        let name = String::from_utf8_lossy(&name_bytes).into_owned();
        let sid = unsafe { libc::getsid(pid) };
        Some((
            i32::try_from(info.pbi_ppid).unwrap_or(0),
            i32::try_from(info.pbi_pgid).unwrap_or(0),
            sid,
            start_us,
            info.pbi_status == libc::SSTOP,
            name,
        ))
    }

    fn running_gui_apps_map() -> Vec<(i32, String, String, isize)> {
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
                    let policy: isize = msg_send![&*app, activationPolicy];
                    let bundle: Option<Retained<NSString>> = msg_send![&*app, bundleIdentifier];
                    let name: Option<Retained<NSString>> = msg_send![&*app, localizedName];
                    if let Some(bundle_id) = bundle.map(|b| b.to_string()) {
                        let name = name
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| bundle_id.clone());
                        out.push((pid, bundle_id, name, policy));
                    }
                }
                out
            }
        })
    }

    fn os_signal(pid: i32, started_us: u64, signo: i32, who: &str) -> std::io::Result<()> {
        let start_of = |p: i32| {
            u32::try_from(p)
                .ok()
                .and_then(crate::sysload::process_start_us)
        };
        crate::procguard::signal::signal_process(pid, started_us, &start_of, signo, who)
    }

    /// Live macOS app freezer backed by `NSWorkspace`, `proc_bsdinfo`, and
    /// `procguard::signal::signal_process`.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AppFreezer;

    impl AppFreezer {
        pub const fn new() -> Self {
            Self
        }

        fn gather_candidates(&self, boot_session: &str) -> Vec<ProcessCandidate> {
            let apps = running_gui_apps_map();
            let mut out = Vec::with_capacity(apps.len());
            for (pid, bundle_id, name, _policy) in apps {
                let Some((ppid, pgrp, sid, started_at_us, is_stopped, proc_name)) =
                    os_process_facts(pid)
                else {
                    continue;
                };
                out.push(ProcessCandidate {
                    pid,
                    ppid,
                    pgrp,
                    sid,
                    started_at_us,
                    boot_session: boot_session.to_string(),
                    bundle_id: Some(bundle_id),
                    name: if name.is_empty() {
                        proc_name.clone()
                    } else {
                        name
                    },
                    exec_name: Some(proc_name),
                    is_stopped,
                });
            }
            out
        }
    }

    impl Freezing for AppFreezer {
        fn is_supported(&self) -> bool {
            true
        }

        fn list_running_apps(
            &self,
            config: &AwakeConfig,
            own_bundle_id: Option<&str>,
        ) -> Result<Vec<RunningAppInfo>, String> {
            let apps = running_gui_apps_map();
            let mut out = Vec::new();
            for (pid, bundle_id, name, policy) in apps {
                if policy != POLICY_REGULAR {
                    continue;
                }
                if is_hard_denylisted_bundle(&bundle_id, own_bundle_id) {
                    continue;
                }
                let protected = is_builtin_protected(Some(&bundle_id), &name, None)
                    || config.agent_list.iter().any(|a| a.trim() == bundle_id);
                let in_freeze_list = config.freeze_list.iter().any(|f| f.trim() == bundle_id);
                out.push(RunningAppInfo {
                    bundle_id,
                    name,
                    pid,
                    protected,
                    in_freeze_list,
                });
            }
            out.sort_by_key(|a| a.name.to_lowercase());
            Ok(out)
        }

        fn freeze_candidates_journaled(
            &self,
            config: &AwakeConfig,
            config_dir: &Path,
            own_bundle_id: Option<&str>,
            current_boot_session: &str,
            already_frozen: &[FrozenProcess],
            on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
        ) -> Result<Vec<FrozenProcess>, String> {
            let relief_pids = read_relief_journal_pids(config_dir)?;
            let candidates = self.gather_candidates(current_boot_session);
            let me = Me::current();
            let planned = FreezePlanner::plan(
                &candidates,
                config,
                &relief_pids,
                me,
                own_bundle_id,
                current_boot_session,
            );
            let already: HashSet<(i32, u64)> = already_frozen
                .iter()
                .map(|f| (f.pid, f.started_at_us))
                .collect();

            let mut newly_frozen = Vec::new();
            for cand in planned {
                if already.contains(&(cand.pid, cand.started_at_us)) {
                    continue;
                }
                // Re-read relief journal immediately before signalling to minimize race.
                let fresh_relief = read_relief_journal_pids(config_dir)?;
                if fresh_relief.contains(&cand.pid) {
                    continue;
                }
                let entry = FrozenProcess {
                    pid: cand.pid,
                    started_at_us: cand.started_at_us,
                    boot_session: current_boot_session.to_string(),
                    bundle_id: cand.bundle_id.clone(),
                };
                if let Err(err) = on_before_freeze(&entry) {
                    log::warn!(target: "awake", "aborting freeze before SIGSTOP (journal failed for pid {}): {err}", cand.pid);
                    continue;
                }
                let live_facts = |p: i32| {
                    os_process_facts(p).map(|(ppid, _, _, start_us, stopped, _)| {
                        (ppid, start_us, stopped, read_boot_session_uuid())
                    })
                };
                match send_verified_sigstop(
                    cand.pid,
                    cand.ppid,
                    cand.started_at_us,
                    current_boot_session,
                    &live_facts,
                    &os_signal,
                ) {
                    Ok(()) => {
                        newly_frozen.push(entry);
                    }
                    Err(err) => {
                        log::warn!(target: "awake", "skipping freeze for pid {}: {err}", cand.pid);
                    }
                }
            }
            Ok(newly_frozen)
        }

        fn thaw_processes(
            &self,
            frozen: &[FrozenProcess],
            current_boot_session: &str,
        ) -> (Vec<FrozenProcess>, Vec<String>) {
            let mut still_frozen = Vec::new();
            let mut failures = Vec::new();
            for entry in frozen.iter().rev() {
                match send_verified_sigcont(entry, current_boot_session, &os_signal) {
                    Ok(_) => {}
                    Err(err) => {
                        failures.push(err);
                        still_frozen.push(entry.clone());
                    }
                }
            }
            still_frozen.reverse();
            (still_frozen, failures)
        }

        fn freeze_docker_processes_journaled(
            &self,
            config_dir: &Path,
            current_boot_session: &str,
            already_frozen: &[FrozenProcess],
            on_before_freeze: &mut dyn FnMut(&FrozenProcess) -> Result<(), String>,
        ) -> Result<Vec<FrozenProcess>, String> {
            let relief_pids = read_relief_journal_pids(config_dir)?;
            let candidates = self.gather_candidates(current_boot_session);
            let me = Me::current();
            let already: HashSet<(i32, u64)> = already_frozen
                .iter()
                .map(|f| (f.pid, f.started_at_us))
                .collect();
            let mut newly_frozen = Vec::new();

            for cand in &candidates {
                if cand.bundle_id.as_deref() != Some(super::super::docker::DOCKER_BUNDLE_ID) {
                    continue;
                }
                if cand.pid <= 1
                    || cand.started_at_us == 0
                    || cand.pid == me.pid
                    || cand.pid == me.ppid
                    || cand.is_stopped
                    || relief_pids.contains(&cand.pid)
                    || already.contains(&(cand.pid, cand.started_at_us))
                {
                    continue;
                }
                let entry = FrozenProcess {
                    pid: cand.pid,
                    started_at_us: cand.started_at_us,
                    boot_session: current_boot_session.to_string(),
                    bundle_id: cand.bundle_id.clone(),
                };
                if let Err(err) = on_before_freeze(&entry) {
                    log::warn!(target: "awake", "aborting Docker freeze before SIGSTOP (journal failed for pid {}): {err}", cand.pid);
                    continue;
                }
                let live_facts = |p: i32| {
                    os_process_facts(p).map(|(ppid, _, _, start_us, stopped, _)| {
                        (ppid, start_us, stopped, read_boot_session_uuid())
                    })
                };
                if send_verified_sigstop(
                    cand.pid,
                    cand.ppid,
                    cand.started_at_us,
                    current_boot_session,
                    &live_facts,
                    &os_signal,
                )
                .is_ok()
                {
                    newly_frozen.push(entry);
                }
            }
            Ok(newly_frozen)
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::AppFreezer;

#[cfg(target_os = "macos")]
pub type PlatformFreezer = AppFreezer;

#[cfg(not(target_os = "macos"))]
pub type PlatformFreezer = NoopFreezer;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ME: Me = Me {
        pid: 500,
        ppid: 100,
        pgrp: 400,
        sid: 300,
    };

    fn cand(pid: i32, bundle: Option<&str>, name: &str) -> ProcessCandidate {
        ProcessCandidate {
            pid,
            ppid: 1,
            pgrp: pid,
            sid: 999,
            started_at_us: 10_000,
            boot_session: "boot-1".into(),
            bundle_id: bundle.map(str::to_string),
            name: name.to_string(),
            exec_name: Some(name.to_string()),
            is_stopped: false,
        }
    }

    #[test]
    fn hard_denylist_spares_apple_waylode_docker_suite_and_host_tree() {
        // Even if the user put protected/hard-denylisted apps into freeze_list:
        let cfg = AwakeConfig {
            freeze_list: vec![
                "com.apple.Finder".into(),
                "dev.vbcr.waylode".into(),
                "com.docker.docker".into(),
                "com.tinyspeck.slackmacgap".into(),
                "com.custom.Agent".into(),
                "manvi".into(),
            ],
            agent_list: vec!["com.custom.Agent".into()],
            ..AwakeConfig::default()
        };

        let list = vec![
            cand(10, Some("com.apple.Finder"), "Finder"),
            cand(11, Some("dev.vbcr.waylode"), "Waylode"),
            cand(12, Some("com.docker.docker"), "Docker"),
            cand(13, Some("com.tinyspeck.slackmacgap"), "Slack"),
            cand(14, Some("com.custom.Agent"), "Agent"),
            cand(15, None, "wayloded"),
            cand(16, None, "manvi"),
            cand(17, None, "devmap"),
            cand(18, None, "waylode-ptyd"),
            cand(ME.pid, Some("com.tinyspeck.slackmacgap"), "Slack"),
            cand(ME.ppid, Some("com.tinyspeck.slackmacgap"), "Slack"),
            cand(1, Some("com.tinyspeck.slackmacgap"), "launchd"),
        ];

        let planned = FreezePlanner::plan(
            &list,
            &cfg,
            &HashSet::new(),
            ME,
            Some("dev.vbcr.waylode"),
            "boot-1",
        );
        let pids: Vec<i32> = planned.iter().map(|c| c.pid).collect();
        assert_eq!(pids, vec![13]);
    }

    #[test]
    fn freeze_all_apps_spares_builtin_protected_set_and_helpers() {
        let mut cfg = AwakeConfig::default();
        cfg.freeze_list.clear();
        cfg.freeze_all_apps = true;

        let list = vec![
            cand(20, Some("com.microsoft.VSCode"), "Code"),
            cand(21, Some("com.microsoft.VSCode.helper"), "Code Helper"),
            cand(22, Some("com.jetbrains.rustrover"), "RustRover"),
            cand(23, Some("com.googlecode.iterm2"), "iTerm2"),
            cand(24, Some("com.anthropic.claudefordesktop"), "Claude"),
            cand(25, Some("com.google.Chrome"), "Chrome"),
            cand(26, Some("io.tailscale.ipn.macos"), "Tailscale"),
            cand(27, Some("us.zoom.xos"), "zoom.us"),
            cand(28, Some("com.spotify.client"), "Spotify"),
            cand(29, None, "arbitrary-daemon"),
        ];

        let planned = FreezePlanner::plan(
            &list,
            &cfg,
            &HashSet::new(),
            ME,
            Some("dev.vbcr.waylode"),
            "boot-1",
        );
        let pids: Vec<i32> = planned.iter().map(|c| c.pid).collect();
        assert_eq!(pids, vec![28]);
    }

    #[test]
    fn disjointness_skips_sstop_and_relief_journal_pids() {
        let dir = tempfile::tempdir().unwrap();
        let relief_dir = dir.path().join("relief");
        std::fs::create_dir_all(&relief_dir).unwrap();
        std::fs::write(
            relief_dir.join("journal.v1.json"),
            r#"{"version":1,"writer_pid":999,"writer_start_us":1,"entries":[{"pid":31,"start_us":10000,"session_id":"s1","at_unix_ms":1,"rung":"freeze","was_running":true}]}"#,
        )
        .unwrap();

        let relief_pids = read_relief_journal_pids(dir.path()).unwrap();
        assert!(relief_pids.contains(&31));

        let mut stopped = cand(32, Some("com.tinyspeck.slackmacgap"), "Slack");
        stopped.is_stopped = true;

        let cfg = AwakeConfig::default();
        let list = vec![
            cand(30, Some("com.tinyspeck.slackmacgap"), "Slack"),
            cand(31, Some("com.hnc.Discord"), "Discord"),
            stopped,
        ];

        let planned = FreezePlanner::plan(
            &list,
            &cfg,
            &relief_pids,
            ME,
            Some("dev.vbcr.waylode"),
            "boot-1",
        );
        let pids: Vec<i32> = planned.iter().map(|c| c.pid).collect();
        assert_eq!(pids, vec![30]);
    }

    #[cfg(unix)]
    #[test]
    fn verified_sigstop_and_sigcont_recheck_ppid_and_boot_session() {
        let calls = AtomicUsize::new(0);
        let sig_fn = |pid: i32, _start: u64, signo: i32, _who: &str| -> std::io::Result<()> {
            assert_eq!(pid, 444);
            assert!(signo == libc::SIGSTOP || signo == libc::SIGCONT);
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };

        // ppid mismatch refuses SIGSTOP without signalling.
        let err = send_verified_sigstop(
            444,
            10,
            5000,
            "boot-1",
            &|_| Some((99, 5000, false, "boot-1".into())),
            &sig_fn,
        )
        .unwrap_err();
        assert!(err.contains("ppid changed"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // boot_session mismatch refuses SIGSTOP without signalling.
        let err2 = send_verified_sigstop(
            444,
            10,
            5000,
            "boot-1",
            &|_| Some((10, 5000, false, "boot-2".into())),
            &sig_fn,
        )
        .unwrap_err();
        assert!(err2.contains("boot_session mismatch"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Valid SIGSTOP proceeds.
        send_verified_sigstop(
            444,
            10,
            5000,
            "boot-1",
            &|_| Some((10, 5000, false, "boot-1".into())),
            &sig_fn,
        )
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // SIGCONT across reboot is ignored safely without signalling.
        let entry = FrozenProcess {
            pid: 444,
            started_at_us: 5000,
            boot_session: "boot-1".into(),
            bundle_id: Some("com.hnc.Discord".into()),
        };
        assert!(!send_verified_sigcont(&entry, "boot-2", &sig_fn).unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Same boot session signals SIGCONT.
        assert!(send_verified_sigcont(&entry, "boot-1", &sig_fn).unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
