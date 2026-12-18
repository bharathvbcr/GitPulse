//! Host-tier capability profile: computes dynamic defaults for repository
//! watch caps, pooled repository handles, active agent lanes, launch-gate
//! session thresholds, and git spawn rates from local CPU count, installed
//! RAM, and OS watch limits (Linux `fs.inotify.max_user_watches`).
//!
//! Constrained machines keep the conservative legacy ceilings (`32` watches,
//! `32` pooled repos, `48` sessions, `64` lanes, `192` burst / `8/s` spawn
//! rate), while high-spec workstations (`>= 16` cores and `>= 32 GiB` RAM)
//! scale proportionally. Whenever the host-load sampler reports elevated
//! memory pressure, runtime downscaling tightens dynamic caps back toward
//! conservative bounds without discarding explicit user overrides in
//! `tools.json`.

use std::sync::OnceLock;

use serde::Serialize;

use super::governor::{self, Binding};
use crate::tool_config::HostLoadSessions;

const GIB: u64 = 1 << 30;

/// Hardware tier derived from logical CPU count and installed physical RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostTier {
    /// <= 8 GiB RAM or <= 4 logical cores (or unreadable memory on <= 4 cores).
    Constrained,
    /// Mid-range laptop/desktop between constrained and high-spec thresholds.
    Standard,
    /// >= 16 logical cores and >= 32 GiB RAM (< 64 GiB).
    High,
    /// >= 16 logical cores and >= 64 GiB RAM.
    Workstation,
}

impl HostTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constrained => "constrained",
            Self::Standard => "standard",
            Self::High => "high",
            Self::Workstation => "workstation",
        }
    }
}

/// Dynamic concurrency and resource caps derived for this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HostTierCaps {
    pub tier: HostTier,
    pub logical_cores: usize,
    pub memory_bytes: Option<u64>,
    pub inotify_max_user_watches: Option<u64>,
    pub max_watches: usize,
    pub max_pooled_repos: usize,
    pub max_active_lanes: usize,
    pub sessions: HostLoadSessions,
    pub spawn_burst: u32,
    pub spawn_per_sec: u32,
    pub memory_pressure_downscaled: bool,
}

/// Conservative baseline caps matching legacy compile-time ceilings.
pub const BASELINE_MAX_WATCHES: usize = 32;
pub const BASELINE_MAX_POOLED_REPOS: usize = 32;
pub const BASELINE_MAX_ACTIVE_LANES: usize = 64;
pub const BASELINE_SPAWN_BURST: u32 = 192;
pub const BASELINE_SPAWN_PER_SEC: u32 = 8;

/// Conservative estimate of inotify directory watches consumed per watched repo
/// when budgeting safe headroom against `fs.inotify.max_user_watches`.
const INOTIFY_WATCHES_PER_REPO_BUDGET: u64 = 512;
/// Minimum watch cap even on tight Linux inotify limits so core UX remains usable.
const INOTIFY_MIN_WATCH_CAP: usize = 8;
/// Upper bound on watch slots derived from inotify headroom.
const INOTIFY_MAX_WATCH_CAP: usize = 256;

/// Parses `/proc/sys/fs/inotify/max_user_watches` text into a positive integer.
pub fn parse_inotify_max_user_watches(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok().filter(|&v| v > 0)
}

/// Reads Linux `fs.inotify.max_user_watches` from procfs; returns `None` on
/// non-Linux platforms or when unreadable.
pub fn probe_inotify_max_user_watches() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok()?;
        parse_inotify_max_user_watches(&text)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Computes the maximum safe number of watched repositories from Linux's
/// `fs.inotify.max_user_watches`, reserving 50% headroom for the OS and other
/// user tools so Waylode does not trigger `ENOSPC` watch degradation.
pub const fn inotify_safe_watch_cap(max_user_watches: u64) -> usize {
    let half_headroom = max_user_watches / 2;
    let repos = half_headroom / INOTIFY_WATCHES_PER_REPO_BUDGET;
    if repos < INOTIFY_MIN_WATCH_CAP as u64 {
        INOTIFY_MIN_WATCH_CAP
    } else if repos > INOTIFY_MAX_WATCH_CAP as u64 {
        INOTIFY_MAX_WATCH_CAP
    } else {
        repos as usize
    }
}

/// Pure derivation of [`HostTierCaps`] from hardware readings and OS watch limits.
pub fn derive_host_tier_caps(
    logical_cores: usize,
    memory_bytes: Option<u64>,
    inotify_max_user_watches: Option<u64>,
    is_linux: bool,
) -> HostTierCaps {
    let cores = logical_cores.max(1);
    let mem = memory_bytes.filter(|&b| b > 0);
    let tier = match mem {
        Some(bytes) if bytes >= 64 * GIB && cores >= 16 => HostTier::Workstation,
        Some(bytes) if bytes >= 32 * GIB && cores >= 16 => HostTier::High,
        Some(bytes) if bytes <= 8 * GIB || cores <= 4 => HostTier::Constrained,
        Some(_) => HostTier::Standard,
        None if cores <= 4 => HostTier::Constrained,
        None => HostTier::Standard,
    };

    let (raw_watches, max_pooled_repos, max_active_lanes, sessions, spawn_burst, spawn_per_sec) =
        match tier {
            HostTier::Constrained => (
                BASELINE_MAX_WATCHES,
                BASELINE_MAX_POOLED_REPOS,
                BASELINE_MAX_ACTIVE_LANES,
                HostLoadSessions::default(),
                BASELINE_SPAWN_BURST,
                BASELINE_SPAWN_PER_SEC,
            ),
            HostTier::Standard => (
                48,
                48,
                96,
                HostLoadSessions {
                    warn_at: 48,
                    refuse_at: 64,
                    elevated_refuse_above: 28,
                },
                256,
                12,
            ),
            HostTier::High => (
                96,
                96,
                128,
                HostLoadSessions {
                    warn_at: 72,
                    refuse_at: 96,
                    elevated_refuse_above: 36,
                },
                384,
                16,
            ),
            HostTier::Workstation => (
                128,
                128,
                192,
                HostLoadSessions {
                    warn_at: 96,
                    refuse_at: 128,
                    elevated_refuse_above: 48,
                },
                512,
                24,
            ),
        };

    let max_watches = if is_linux {
        match inotify_max_user_watches {
            Some(limit) => raw_watches.min(inotify_safe_watch_cap(limit)),
            // Unreadable inotify limit on Linux: stay conservative to avoid ENOSPC.
            None => raw_watches.min(BASELINE_MAX_WATCHES),
        }
    } else {
        raw_watches
    };

    HostTierCaps {
        tier,
        logical_cores: cores,
        memory_bytes: mem,
        inotify_max_user_watches,
        max_watches,
        max_pooled_repos,
        max_active_lanes,
        sessions,
        spawn_burst,
        spawn_per_sec,
        memory_pressure_downscaled: false,
    }
}

impl HostTierCaps {
    /// Returns caps tightened toward conservative bounds whenever live memory
    /// pressure is elevated or worse.
    pub fn scaled_for_pressure(self, memory_elevated: bool) -> Self {
        if !memory_elevated {
            return self;
        }
        let default_sessions = HostLoadSessions::default();
        let downscaled_refuse = (self.sessions.refuse_at / 2).max(default_sessions.refuse_at);
        let downscaled_warn = (self.sessions.warn_at / 2)
            .max(default_sessions.warn_at)
            .min(downscaled_refuse);
        let downscaled_elevated = (self.sessions.elevated_refuse_above / 2)
            .max(default_sessions.elevated_refuse_above)
            .min(downscaled_refuse);

        Self {
            max_watches: (self.max_watches / 2).max(BASELINE_MAX_WATCHES.min(self.max_watches)),
            max_pooled_repos: (self.max_pooled_repos / 2).max(BASELINE_MAX_POOLED_REPOS),
            max_active_lanes: (self.max_active_lanes / 2).max(BASELINE_MAX_ACTIVE_LANES),
            sessions: HostLoadSessions {
                warn_at: downscaled_warn,
                refuse_at: downscaled_refuse,
                elevated_refuse_above: downscaled_elevated,
            },
            spawn_burst: (self.spawn_burst / 2).max(BASELINE_SPAWN_BURST),
            spawn_per_sec: (self.spawn_per_sec / 2).max(BASELINE_SPAWN_PER_SEC),
            memory_pressure_downscaled: true,
            ..self
        }
    }

    /// Human-readable one-line summary for startup diagnostics.
    pub fn diagnostic_summary(&self) -> String {
        let ram = match self.memory_bytes {
            Some(bytes) => format!("{} GiB", bytes / GIB),
            None => "unknown".to_string(),
        };
        let inotify = match self.inotify_max_user_watches {
            Some(limit) => format!(", inotify_max_user_watches={limit}"),
            None => String::new(),
        };
        format!(
            "host_tier={} (cores={}, ram={}{}): max_watches={}, max_pooled_repos={}, max_active_lanes={}, sessions={}/{}/{} (warn/refuse/elevated), spawn_rate={}/{}/s{}",
            self.tier.as_str(),
            self.logical_cores,
            ram,
            inotify,
            self.max_watches,
            self.max_pooled_repos,
            self.max_active_lanes,
            self.sessions.warn_at,
            self.sessions.refuse_at,
            self.sessions.elevated_refuse_above,
            self.spawn_burst,
            self.spawn_per_sec,
            if self.memory_pressure_downscaled {
                " [downscaled: memory_pressure]"
            } else {
                ""
            },
        )
    }
}

/// Computes the startup host-tier capability profile once for this process.
pub fn startup_caps() -> HostTierCaps {
    static STARTUP: OnceLock<HostTierCaps> = OnceLock::new();
    *STARTUP.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4);
        let mem = super::physical_memory();
        let inotify = probe_inotify_max_user_watches();
        derive_host_tier_caps(cores, mem, inotify, cfg!(target_os = "linux"))
    })
}

/// Returns true when the host-load governor is currently shedding due to
/// elevated (or worse) memory, swap, or compressor pressure.
pub fn is_memory_pressure_elevated() -> bool {
    let shed = governor::shed();
    if !shed.background {
        return false;
    }
    matches!(
        governor::shed_cause(),
        Some(
            Binding::MemoryPressure
                | Binding::CompressorThrash
                | Binding::CompressorSegments
                | Binding::Swap
        )
    )
}

/// Returns live effective caps for this host, applying runtime downscaling
/// whenever the host-load sampler reports elevated memory pressure.
pub fn effective_caps() -> HostTierCaps {
    startup_caps().scaled_for_pressure(is_memory_pressure_elevated())
}

/// Logs the startup host-tier capability profile for diagnostics.
pub fn log_startup_diagnostics() -> HostTierCaps {
    let caps = startup_caps();
    log::info!(target: "host_load", "{}", caps.diagnostic_summary());
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_spec_and_workstation_hosts_scale_above_legacy_ceilings() {
        let high = derive_host_tier_caps(16, Some(32 * GIB), Some(524_288), true);
        assert_eq!(high.tier, HostTier::High);
        assert!(high.max_watches > BASELINE_MAX_WATCHES);
        assert!(high.max_pooled_repos > BASELINE_MAX_POOLED_REPOS);
        assert!(high.max_active_lanes > BASELINE_MAX_ACTIVE_LANES);
        assert!(high.sessions.refuse_at > HostLoadSessions::default().refuse_at);
        assert!(high.spawn_burst > BASELINE_SPAWN_BURST);
        assert!(high.spawn_per_sec > BASELINE_SPAWN_PER_SEC);
        assert!(high.spawn_per_sec < 40, "must retain storm protection");

        let ws = derive_host_tier_caps(16, Some(64 * GIB), None, false);
        assert_eq!(ws.tier, HostTier::Workstation);
        assert_eq!(ws.max_watches, 128);
        assert_eq!(ws.max_pooled_repos, 128);
        assert_eq!(ws.max_active_lanes, 192);
        assert_eq!(ws.sessions.refuse_at, 128);
        assert!(ws.spawn_per_sec < 40, "must retain storm protection");
        assert!(ws.diagnostic_summary().contains("host_tier=workstation"));
    }

    #[test]
    fn constrained_hosts_keep_conservative_bounds() {
        let low_ram = derive_host_tier_caps(8, Some(8 * GIB), None, false);
        assert_eq!(low_ram.tier, HostTier::Constrained);
        assert_eq!(low_ram.max_watches, BASELINE_MAX_WATCHES);
        assert_eq!(low_ram.max_pooled_repos, BASELINE_MAX_POOLED_REPOS);
        assert_eq!(low_ram.max_active_lanes, BASELINE_MAX_ACTIVE_LANES);
        assert_eq!(low_ram.sessions, HostLoadSessions::default());
        assert_eq!(low_ram.spawn_burst, BASELINE_SPAWN_BURST);
        assert_eq!(low_ram.spawn_per_sec, BASELINE_SPAWN_PER_SEC);

        let low_cores = derive_host_tier_caps(4, Some(32 * GIB), None, false);
        assert_eq!(low_cores.tier, HostTier::Constrained);
        assert_eq!(low_cores.max_active_lanes, BASELINE_MAX_ACTIVE_LANES);
    }

    #[test]
    fn linux_inotify_limit_clamps_watch_cap_with_headroom() {
        // 8192 watches -> half is 4096 -> 4096 / 512 = 8 repos.
        let tight = derive_host_tier_caps(16, Some(64 * GIB), Some(8_192), true);
        assert_eq!(tight.max_watches, 8);

        // 65536 watches -> half is 32768 -> 32768 / 512 = 64 repos (clamps 128 down to 64).
        let medium = derive_host_tier_caps(16, Some(64 * GIB), Some(65_536), true);
        assert_eq!(medium.max_watches, 64);

        // 524288 watches -> half is 262144 -> 512 repos -> workstation keeps 128.
        let generous = derive_host_tier_caps(16, Some(64 * GIB), Some(524_288), true);
        assert_eq!(generous.max_watches, 128);

        // Unreadable procfs on Linux stays conservative (<= 32).
        let unreadable = derive_host_tier_caps(16, Some(64 * GIB), None, true);
        assert_eq!(unreadable.max_watches, BASELINE_MAX_WATCHES);
    }

    #[test]
    fn elevated_memory_pressure_downscales_runtime_caps() {
        let ws = derive_host_tier_caps(16, Some(64 * GIB), None, false);
        let pressured = ws.scaled_for_pressure(true);
        assert!(pressured.memory_pressure_downscaled);
        assert!(pressured.max_watches < ws.max_watches);
        assert!(pressured.max_pooled_repos < ws.max_pooled_repos);
        assert!(pressured.max_active_lanes < ws.max_active_lanes);
        assert!(pressured.sessions.refuse_at < ws.sessions.refuse_at);
        assert!(pressured.sessions.warn_at <= pressured.sessions.refuse_at);
        assert!(pressured.spawn_burst < ws.spawn_burst);
        assert!(pressured.spawn_per_sec < ws.spawn_per_sec);
        assert!(pressured.max_watches >= BASELINE_MAX_WATCHES);
        assert!(pressured.max_active_lanes >= BASELINE_MAX_ACTIVE_LANES);
        assert!(pressured
            .diagnostic_summary()
            .contains("[downscaled: memory_pressure]"));
    }

    #[test]
    fn parses_inotify_procfs_values() {
        assert_eq!(parse_inotify_max_user_watches("524288\n"), Some(524_288));
        assert_eq!(parse_inotify_max_user_watches("0\n"), None);
        assert_eq!(parse_inotify_max_user_watches("invalid"), None);
    }
}
