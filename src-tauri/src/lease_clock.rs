//! Boot-scoped monotonic lease clock with bounded wall-clock fallback.
//!
//! Persisted leases (`FileClaim`, `ReleasedMarker`, `AgentLaneClaim`) record
//! an optional OS `boot_id` and `mono_ms` alongside their wall-clock
//! timestamp. Within the same OS boot session, freshness is evaluated from
//! elapsed monotonic milliseconds so NTP adjustments, VM resumes, or manual
//! wall-clock steps neither freeze expiration nor prematurely expire live
//! leases.
//!
//! Legacy rows (missing `boot_id` or `mono_ms`), cross-boot reads, and hosts
//! where the OS boot ID is unavailable fall back to a bounded wall-clock
//! check with a 30-second backward-skew tolerance so a backward clock jump
//! cannot keep expired records live indefinitely.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum tolerated backward wall-clock skew in fallback mode (30 seconds).
pub const WALL_CLOCK_SKEW_TOLERANCE_MS: u64 = 30_000;

/// Snapshot of wall-clock and boot-scoped monotonic clocks at evaluation time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseNow {
    pub wall_ms: u64,
    pub boot_id: Option<String>,
    pub mono_ms: Option<u64>,
}

impl LeaseNow {
    /// Captures the current wall clock, OS boot ID, and OS monotonic clock.
    pub fn capture() -> Self {
        Self::from_wall_ms(now_wall_ms())
    }

    /// Pairs a caller-provided wall-clock timestamp (ms since Unix epoch) with
    /// the current OS boot ID and monotonic clock.
    pub fn from_wall_ms(wall_ms: u64) -> Self {
        Self {
            wall_ms,
            boot_id: current_boot_id().map(str::to_string),
            mono_ms: current_mono_ms(),
        }
    }

    /// Constructs a wall-clock-only reading (no monotonic metadata), forcing
    /// bounded wall-clock evaluation. Useful for deterministic tests and
    /// fallback verification.
    pub fn wall_only(wall_ms: u64) -> Self {
        Self {
            wall_ms,
            boot_id: None,
            mono_ms: None,
        }
    }
}

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn now_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Stable identifier for the current OS boot session, or `None` when the host
/// cannot provide one. Cached for the lifetime of the process.
pub fn current_boot_id() -> Option<&'static str> {
    static BOOT_ID: OnceLock<Option<String>> = OnceLock::new();
    BOOT_ID.get_or_init(platform::read_boot_id).as_deref()
}

/// Current OS-wide monotonic clock reading in milliseconds, or `None` when
/// unavailable on this platform.
pub fn current_mono_ms() -> Option<u64> {
    platform::read_mono_ms()
}

/// Bounded wall-clock freshness check with [`WALL_CLOCK_SKEW_TOLERANCE_MS`]
/// backward-skew tolerance.
///
/// - When `now_wall_ms >= written_wall_ms`: fresh iff elapsed `<= ttl_ms`.
/// - When `written_wall_ms > now_wall_ms` (backward skew): fresh iff the
///   future offset is at most 30 seconds; larger backward jumps expire the
///   record rather than freezing TTL expiration indefinitely.
pub fn wall_clock_is_fresh(written_wall_ms: u64, now_wall_ms: u64, ttl_ms: u64) -> bool {
    if written_wall_ms > now_wall_ms {
        written_wall_ms - now_wall_ms <= WALL_CLOCK_SKEW_TOLERANCE_MS
    } else {
        now_wall_ms - written_wall_ms <= ttl_ms
    }
}

/// Evaluates whether a lease written at `(written_wall_ms, written_boot_id, written_mono_ms)`
/// is still within `ttl_ms` at `now`.
///
/// Uses elapsed monotonic milliseconds whenever `written_boot_id` matches
/// `now.boot_id` and both monotonic readings are present; otherwise falls back
/// to [`wall_clock_is_fresh`].
pub fn is_fresh(
    written_wall_ms: u64,
    written_boot_id: Option<&str>,
    written_mono_ms: Option<u64>,
    now: &LeaseNow,
    ttl_ms: u64,
) -> bool {
    if let (Some(wb), Some(nb), Some(wm), Some(nm)) = (
        written_boot_id,
        now.boot_id.as_deref(),
        written_mono_ms,
        now.mono_ms,
    ) {
        if !wb.is_empty() && wb == nb {
            return nm.checked_sub(wm).is_some_and(|elapsed| elapsed <= ttl_ms);
        }
    }
    wall_clock_is_fresh(written_wall_ms, now.wall_ms, ttl_ms)
}

#[cfg(target_os = "linux")]
mod platform {
    pub(super) fn read_boot_id() -> Option<String> {
        let raw = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    pub(super) fn read_mono_ms() -> Option<u64> {
        clock_ms(libc::CLOCK_BOOTTIME).or_else(|| clock_ms(libc::CLOCK_MONOTONIC))
    }

    fn clock_ms(clock: libc::clockid_t) -> Option<u64> {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid mutable `timespec` pointer.
        if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
            return None;
        }
        let secs = u64::try_from(ts.tv_sec).ok()?;
        let nanos = u64::try_from(ts.tv_nsec).ok()?;
        secs.checked_mul(1_000)?.checked_add(nanos / 1_000_000)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub(super) fn read_boot_id() -> Option<String> {
        crate::sysload::boot_session_uuid()
    }

    pub(super) fn read_mono_ms() -> Option<u64> {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid mutable `timespec` pointer.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
            return None;
        }
        let secs = u64::try_from(ts.tv_sec).ok()?;
        let nanos = u64::try_from(ts.tv_nsec).ok()?;
        secs.checked_mul(1_000)?.checked_add(nanos / 1_000_000)
    }
}

#[cfg(target_os = "windows")]
mod platform {
    // SystemBootEnvironmentInformation (class 90) starts with a 16-byte
    // kernel-generated GUID (`BootIdentifier`) that is unique per OS boot and
    // unaffected by wall-clock changes.
    const SYSTEM_BOOT_ENVIRONMENT_INFORMATION: u32 = 90;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut u8,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    pub(super) fn read_boot_id() -> Option<String> {
        let mut buf = [0u8; 64];
        let mut ret_len: u32 = 0;
        // SAFETY: `buf` is a writable 64-byte buffer and `ret_len` is a valid out-pointer.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_BOOT_ENVIRONMENT_INFORMATION,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut ret_len,
            )
        };
        if status != 0 || ret_len < 16 {
            return None;
        }
        let guid = &buf[..16];
        if guid.iter().all(|&b| b == 0) {
            return None;
        }
        let mut hex = String::with_capacity(32);
        for byte in guid {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Some(hex)
    }

    pub(super) fn read_mono_ms() -> Option<u64> {
        // SAFETY: `GetTickCount64` takes no pointers and always returns ms since boot.
        Some(unsafe { GetTickCount64() })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    pub(super) fn read_boot_id() -> Option<String> {
        None
    }

    pub(super) fn read_mono_ms() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_boot_monotonic_ignores_backward_and_forward_wall_clock_jumps() {
        let ttl = 60_000;
        let written_wall = 1_700_000_000_000;
        let written_mono = 500_000;

        // Wall clock jumps backward by 1 hour, but monotonic elapsed is only 10s -> fresh.
        let now_back = LeaseNow {
            wall_ms: written_wall - 3_600_000,
            boot_id: Some("boot-a".into()),
            mono_ms: Some(written_mono + 10_000),
        };
        assert!(is_fresh(
            written_wall,
            Some("boot-a"),
            Some(written_mono),
            &now_back,
            ttl,
        ));

        // Wall clock jumps forward by 1 hour, but monotonic elapsed is only 59s -> still fresh.
        let now_fwd = LeaseNow {
            wall_ms: written_wall + 3_600_000,
            boot_id: Some("boot-a".into()),
            mono_ms: Some(written_mono + 59_000),
        };
        assert!(is_fresh(
            written_wall,
            Some("boot-a"),
            Some(written_mono),
            &now_fwd,
            ttl,
        ));

        // Wall clock jumped backward, and monotonic elapsed passed TTL -> expired.
        let now_expired = LeaseNow {
            wall_ms: written_wall - 3_600_000,
            boot_id: Some("boot-a".into()),
            mono_ms: Some(written_mono + ttl + 1),
        };
        assert!(!is_fresh(
            written_wall,
            Some("boot-a"),
            Some(written_mono),
            &now_expired,
            ttl,
        ));
    }

    #[test]
    fn cross_boot_and_legacy_rows_use_bounded_wall_clock_with_30s_skew_tolerance() {
        let ttl = 60_000;
        let written_wall = 1_700_000_100_000;

        // Legacy row (no boot_id/mono_ms): within 30s backward skew -> fresh.
        let now_small_back = LeaseNow {
            wall_ms: written_wall - WALL_CLOCK_SKEW_TOLERANCE_MS,
            boot_id: Some("boot-b".into()),
            mono_ms: Some(1_000),
        };
        assert!(is_fresh(written_wall, None, None, &now_small_back, ttl));

        // Legacy row: 31s backward skew -> expired (not frozen indefinitely).
        let now_large_back = LeaseNow {
            wall_ms: written_wall - WALL_CLOCK_SKEW_TOLERANCE_MS - 1,
            boot_id: Some("boot-b".into()),
            mono_ms: Some(1_000),
        };
        assert!(!is_fresh(written_wall, None, None, &now_large_back, ttl));

        // Cross-boot row: boot_id differs -> falls back to wall clock, ignoring mono_ms.
        let now_cross_boot = LeaseNow {
            wall_ms: written_wall + ttl + 1,
            boot_id: Some("boot-b".into()),
            mono_ms: Some(10_000),
        };
        assert!(!is_fresh(
            written_wall,
            Some("boot-a"),
            Some(9_999),
            &now_cross_boot,
            ttl,
        ));
    }

    #[test]
    fn capture_returns_current_platform_clock_primitives() {
        let snap = LeaseNow::capture();
        assert!(snap.wall_ms > 0);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert!(snap.mono_ms.is_some());
        }
    }
}
