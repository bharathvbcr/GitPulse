#![cfg_attr(not(windows), allow(dead_code))]

//! Cross-platform scorers and native Win32 queries for Windows host-load
//! sensing (`GlobalMemoryStatusEx`, `GetSystemTimes`, `GetTickCount64`, and
//! `GetThreadTimes`).
//!
//! Kept outside `#[cfg(windows)]` so macOS and Linux test runs exercise every
//! memory-load scoring rule, swap derivation, and CPU delta edge case directly.

#[cfg(any(windows, test))]
use super::super::sensor::Why;
use super::super::sensor::{CpuUsage, Level, MemorySample, Reading};
use super::cpu_usage_from_deltas;

/// Physical and commit-limit memory snapshot from Win32 `GlobalMemoryStatusEx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowsMemoryStatus {
    /// Win32 `dwMemoryLoad` (0..=100): approximate percentage of physical
    /// memory in use.
    pub memory_load_pct: u32,
    pub total_phys: u64,
    pub avail_phys: u64,
    pub total_page_file: u64,
    pub avail_page_file: u64,
}

/// Cumulative system CPU ticks (100-nanosecond intervals) from `GetSystemTimes`.
///
/// Note: Win32 `GetSystemTimes` includes `idle` time inside `kernel`, so actual
/// kernel-busy time is `d_kernel.saturating_sub(d_idle)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowsCpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// Scores Windows memory pressure from `MEMORYSTATUSEX` into [`Level`].
///
/// Escalates to `Critical` when `dwMemoryLoad >= 92`, available physical RAM
/// drops to <= 8% of total, or available commit (pagefile + RAM) drops to <= 5%.
/// Escalates to `Warn` when `dwMemoryLoad >= 80`, available physical RAM drops
/// to <= 18%, or available commit drops to <= 15%.
pub(crate) fn score_windows_memory_pressure(mem: &WindowsMemoryStatus) -> Level {
    let low_phys_crit =
        mem.total_phys > 0 && u128::from(mem.avail_phys) * 100 <= u128::from(mem.total_phys) * 8;
    let low_commit_crit = mem.total_page_file > 0
        && u128::from(mem.avail_page_file) * 100 <= u128::from(mem.total_page_file) * 5;
    if mem.memory_load_pct >= 92 || low_phys_crit || low_commit_crit {
        return Level::Critical;
    }

    let low_phys_warn =
        mem.total_phys > 0 && u128::from(mem.avail_phys) * 100 <= u128::from(mem.total_phys) * 18;
    let low_commit_warn = mem.total_page_file > 0
        && u128::from(mem.avail_page_file) * 100 <= u128::from(mem.total_page_file) * 15;
    if mem.memory_load_pct >= 80 || low_phys_warn || low_commit_warn {
        return Level::Warn;
    }

    Level::Normal
}

/// Builds a [`MemorySample`] from [`WindowsMemoryStatus`].
pub(crate) fn windows_memory_sample(mem: &WindowsMemoryStatus) -> MemorySample {
    MemorySample {
        used_bytes: mem.total_phys.saturating_sub(mem.avail_phys),
        app_bytes: None,
        wired_bytes: None,
        compressed_bytes: None,
        cached_bytes: None,
    }
}

/// Derives `(swap_used, swap_total)` from Windows commit-limit counters.
///
/// `ullTotalPageFile` is the total commit limit (physical RAM + pagefile), so
/// pagefile capacity is `total_page_file.saturating_sub(total_phys)` and
/// pagefile usage is the portion of committed memory beyond physical usage.
pub(crate) fn windows_swap_readings(mem: &WindowsMemoryStatus) -> (Reading<u64>, Reading<u64>) {
    let swap_total = mem.total_page_file.saturating_sub(mem.total_phys);
    let phys_used = mem.total_phys.saturating_sub(mem.avail_phys);
    let commit_used = mem.total_page_file.saturating_sub(mem.avail_page_file);
    let swap_used = commit_used.saturating_sub(phys_used).min(swap_total);
    (Reading::Value(swap_used), Reading::Value(swap_total))
}

/// Computes host [`CpuUsage`] from two consecutive [`WindowsCpuTimes`] samples.
pub(crate) fn windows_cpu_usage_from_times(
    prev: WindowsCpuTimes,
    now: WindowsCpuTimes,
) -> Reading<CpuUsage> {
    let d_idle = now.idle.wrapping_sub(prev.idle);
    let d_kernel = now.kernel.wrapping_sub(prev.kernel);
    let d_user = now.user.wrapping_sub(prev.user);
    // Win32 GetSystemTimes kernel time includes idle time.
    let d_sys = d_kernel.saturating_sub(d_idle);
    cpu_usage_from_deltas(d_user, d_sys, d_idle)
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{Why, WindowsCpuTimes, WindowsMemoryStatus};

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    impl FileTime {
        fn as_u64(self) -> u64 {
            (u64::from(self.dw_high_date_time) << 32) | u64::from(self.dw_low_date_time)
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        fn GetSystemTimes(
            lp_idle_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn GetTickCount64() -> u64;
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn GetThreadTimes(
            h_thread: *mut std::ffi::c_void,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
    }

    pub(crate) fn query_memory_status() -> Result<WindowsMemoryStatus, Why> {
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        // SAFETY: `status` is properly initialized with `dw_length == sizeof(MEMORYSTATUSEX)`.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            return Err(Why::of_errno(
                std::io::Error::last_os_error().raw_os_error(),
            ));
        }
        if status.ull_total_phys == 0 {
            return Err(Why::Failed);
        }
        Ok(WindowsMemoryStatus {
            memory_load_pct: status.dw_memory_load,
            total_phys: status.ull_total_phys,
            avail_phys: status.ull_avail_phys,
            total_page_file: status.ull_total_page_file,
            avail_page_file: status.ull_avail_page_file,
        })
    }

    pub(crate) fn query_system_times() -> Result<WindowsCpuTimes, Why> {
        let mut idle = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: each out-pointer targets a valid writable `FileTime`.
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return Err(Why::of_errno(
                std::io::Error::last_os_error().raw_os_error(),
            ));
        }
        Ok(WindowsCpuTimes {
            idle: idle.as_u64(),
            kernel: kernel.as_u64(),
            user: user.as_u64(),
        })
    }

    pub(crate) fn monotonic_ns() -> u64 {
        // SAFETY: `GetTickCount64` has no memory preconditions.
        unsafe { GetTickCount64() }.saturating_mul(1_000_000)
    }

    pub(crate) fn thread_cpu_ns() -> Option<u64> {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: pseudo-handle from `GetCurrentThread` and valid out-pointers.
        let ok = unsafe {
            GetThreadTimes(
                GetCurrentThread(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok == 0 {
            return None;
        }
        // `FILETIME` counts 100-nanosecond intervals.
        Some(
            kernel
                .as_u64()
                .saturating_add(user.as_u64())
                .saturating_mul(100),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(load_pct: u32, total_gib: u64, avail_gib: u64) -> WindowsMemoryStatus {
        let gib = 1024 * 1024 * 1024;
        let total_phys = total_gib * gib;
        let avail_phys = avail_gib * gib;
        WindowsMemoryStatus {
            memory_load_pct: load_pct,
            total_phys,
            avail_phys,
            total_page_file: total_phys + 8 * gib,
            avail_page_file: avail_phys + 8 * gib,
        }
    }

    #[test]
    fn scores_normal_warn_and_critical_windows_memory_pressure() {
        assert_eq!(
            score_windows_memory_pressure(&status(45, 32, 18)),
            Level::Normal
        );
        assert_eq!(
            score_windows_memory_pressure(&status(82, 32, 6)),
            Level::Warn
        );
        assert_eq!(
            score_windows_memory_pressure(&status(94, 32, 2)),
            Level::Critical
        );

        // Low available physical RAM escalates even if dwMemoryLoad lags.
        assert_eq!(
            score_windows_memory_pressure(&status(75, 32, 2)),
            Level::Critical
        );
        assert_eq!(
            score_windows_memory_pressure(&status(70, 32, 5)),
            Level::Warn
        );

        // Commit/pagefile exhaustion escalates independently.
        let mut commit_crit = status(65, 32, 12);
        commit_crit.avail_page_file = commit_crit.total_page_file / 25; // 4% free
        assert_eq!(score_windows_memory_pressure(&commit_crit), Level::Critical);

        let mut commit_warn = status(65, 32, 12);
        commit_warn.avail_page_file = commit_warn.total_page_file / 10; // 10% free
        assert_eq!(score_windows_memory_pressure(&commit_warn), Level::Warn);
    }

    #[test]
    fn derives_windows_memory_and_swap_readings() {
        let gib = 1024 * 1024 * 1024;
        let mem = WindowsMemoryStatus {
            memory_load_pct: 75,
            total_phys: 16 * gib,
            avail_phys: 4 * gib,
            total_page_file: 24 * gib,
            avail_page_file: 9 * gib,
        };
        let sample = windows_memory_sample(&mem);
        assert_eq!(sample.used_bytes, 12 * gib);
        let (swap_used, swap_total) = windows_swap_readings(&mem);
        assert_eq!(swap_total, Reading::Value(8 * gib));
        // Commit used = 24 - 9 = 15 GiB; phys used = 12 GiB -> 3 GiB in pagefile.
        assert_eq!(swap_used, Reading::Value(3 * gib));
    }

    #[test]
    fn computes_windows_cpu_usage_subtracting_idle_from_kernel() {
        let prev = WindowsCpuTimes {
            idle: 1_000,
            kernel: 1_500,
            user: 500,
        };
        // Delta: idle = 600, kernel = 700 (so sys = 100), user = 300 -> total = 1000.
        let now = WindowsCpuTimes {
            idle: 1_600,
            kernel: 2_200,
            user: 800,
        };
        assert_eq!(
            windows_cpu_usage_from_times(prev, now),
            Reading::Value(CpuUsage {
                total_pct: 40.0,
                user_pct: 30.0,
                system_pct: 10.0,
            })
        );
        // Zero delta returns NotYet.
        assert_eq!(
            windows_cpu_usage_from_times(now, now),
            Reading::Unavailable(Why::NotYet)
        );
    }
}
