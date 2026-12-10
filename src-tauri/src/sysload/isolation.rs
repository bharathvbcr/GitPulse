//! Live host resource sensing and container lane pool budgeting under host memory pressure.

use super::governor::Tier;
use crate::isolation::policy::{
    recommend_container_limits_for_pool, ResourceLimits, MIN_LANE_MEMORY_MIB,
};

const FALLBACK_RAM_MIB: u64 = 8192;
const FALLBACK_CPUS: u32 = 4;

/// Live host memory, CPU, and load-governor state used for container admission and rebalancing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostResourceSnapshot {
    /// Total physical RAM in MiB.
    pub total_ram_mib: u64,
    /// Estimated live available RAM in MiB (`total - used`), when the host sensor reports it.
    pub available_ram_mib: Option<u64>,
    /// Logical CPU count on the host.
    pub logical_cpus: u32,
    /// Current host load governor tier (`Clear`, `Elevated`, `Severe`).
    pub tier: Tier,
    /// Whether the host load governor currently admits new launches.
    pub admit: bool,
}

/// Effective aggregate pool limits that all running container lanes must stay within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerPoolCaps {
    /// Maximum aggregate memory (MiB) committed across all running container lanes.
    pub max_ram_mib: u64,
    /// Maximum aggregate vCPUs committed across all running container lanes.
    pub max_cpus: u32,
    /// Whether new container launches may be admitted right now.
    pub admit_new_lanes: bool,
}

/// Samples live host memory, CPU core count, and governor pressure tier from `sysload`.
///
/// Falls back cleanly to `physical_memory()`, `std::thread::available_parallelism()`, and
/// conservative defaults when the sampler snapshot is unavailable.
pub fn live_host_resource_snapshot() -> HostResourceSnapshot {
    let status = super::sampler::status();
    let verdict = &status.governor.verdict;
    let host = status.snapshot.as_ref().map(|snap| &snap.host);

    let total_bytes = host
        .and_then(|h| h.memsize.value())
        .filter(|&b| b > 0)
        .or_else(super::disk::physical_memory);

    let total_ram_mib = total_bytes
        .map(|bytes| bytes / (1024 * 1024))
        .filter(|&mib| mib > 0)
        .unwrap_or(FALLBACK_RAM_MIB);

    let available_ram_mib = total_bytes.and_then(|total| {
        host.and_then(|h| h.memory.value())
            .map(|mem| total.saturating_sub(mem.used_bytes) / (1024 * 1024))
    });

    let logical_cpus = host
        .and_then(|h| h.cores.value())
        .map(|c| u32::from(c.logical))
        .filter(|&n| n > 0)
        .or_else(|| {
            std::thread::available_parallelism()
                .ok()
                .and_then(|n| u32::try_from(n.get()).ok())
                .filter(|&n| n > 0)
        })
        .unwrap_or(FALLBACK_CPUS);

    HostResourceSnapshot {
        total_ram_mib,
        available_ram_mib,
        logical_cpus,
        tier: verdict.tier,
        admit: verdict.admit,
    }
}

/// Computes the aggregate host container pool caps from a [`HostResourceSnapshot`].
///
/// `committed_ram_mib` is added back to `available_ram_mib` when clamping against live free memory
/// so already-committed container memory is not double-penalized while still respecting heavy
/// non-container host memory usage.
pub fn host_container_pool_caps(
    snapshot: &HostResourceSnapshot,
    committed_ram_mib: u64,
) -> ContainerPoolCaps {
    let (tier_ram_mib, tier_cpus, tier_admits) = match snapshot.tier {
        Tier::Clear => (
            snapshot.total_ram_mib.saturating_mul(3) / 4,
            (snapshot.logical_cpus.saturating_mul(3) / 4).max(1),
            true,
        ),
        Tier::Elevated => (
            snapshot.total_ram_mib / 2,
            (snapshot.logical_cpus / 2).max(1),
            true,
        ),
        Tier::Severe => (
            snapshot.total_ram_mib.saturating_mul(35) / 100,
            (snapshot.logical_cpus / 4).max(1),
            false,
        ),
    };

    let live_bounded_ram = match snapshot.available_ram_mib {
        Some(avail) => tier_ram_mib.min(avail.saturating_add(committed_ram_mib)),
        None => tier_ram_mib,
    };

    ContainerPoolCaps {
        max_ram_mib: live_bounded_ram.max(MIN_LANE_MEMORY_MIB.min(snapshot.total_ram_mib)),
        max_cpus: tier_cpus.max(1),
        admit_new_lanes: snapshot.admit && tier_admits,
    }
}

/// Computes the cgroup/microVM resource budget for a container lane from live host RAM, CPUs,
/// governor pressure tier, and active lane count.
pub fn container_lane_memory_budget(
    requested: &ResourceLimits,
    active_container_lanes: usize,
) -> ResourceLimits {
    let snapshot = live_host_resource_snapshot();
    let caps = host_container_pool_caps(&snapshot, 0);
    recommend_container_limits_for_pool(
        caps.max_ram_mib,
        caps.max_cpus,
        active_container_lanes,
        requested,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_lane_budget_scales_and_keeps_safe_floor() {
        let requested = ResourceLimits {
            memory_mib: 65536,
            cpus: 4,
            pids_limit: 512,
        };
        let one_lane = container_lane_memory_budget(&requested, 1);
        let four_lanes = container_lane_memory_budget(&requested, 4);
        assert!(one_lane.memory_mib >= MIN_LANE_MEMORY_MIB);
        assert!(four_lanes.memory_mib >= MIN_LANE_MEMORY_MIB);
        assert!(four_lanes.memory_mib <= one_lane.memory_mib);
        assert!(four_lanes.cpus >= 1);
        assert!(four_lanes.cpus <= one_lane.cpus);
    }

    #[test]
    fn host_pool_caps_tighten_under_elevated_and_refuse_under_severe() {
        let base = HostResourceSnapshot {
            total_ram_mib: 16384,
            available_ram_mib: Some(14000),
            logical_cpus: 8,
            tier: Tier::Clear,
            admit: true,
        };
        let clear = host_container_pool_caps(&base, 0);
        assert_eq!(clear.max_ram_mib, 12288);
        assert_eq!(clear.max_cpus, 6);
        assert!(clear.admit_new_lanes);

        let elevated = host_container_pool_caps(
            &HostResourceSnapshot {
                tier: Tier::Elevated,
                ..base
            },
            0,
        );
        assert_eq!(elevated.max_ram_mib, 8192);
        assert_eq!(elevated.max_cpus, 4);
        assert!(elevated.admit_new_lanes);

        let severe = host_container_pool_caps(
            &HostResourceSnapshot {
                tier: Tier::Severe,
                admit: false,
                ..base
            },
            0,
        );
        assert_eq!(severe.max_ram_mib, 5734);
        assert_eq!(severe.max_cpus, 2);
        assert!(!severe.admit_new_lanes);
    }

    #[test]
    fn host_pool_caps_respect_low_available_ram_without_double_counting_committed() {
        let low_free = HostResourceSnapshot {
            total_ram_mib: 16384,
            available_ram_mib: Some(2048),
            logical_cpus: 8,
            tier: Tier::Clear,
            admit: true,
        };
        // With 0 committed container RAM, pool cap is bounded by live available RAM (2048 MiB).
        assert_eq!(host_container_pool_caps(&low_free, 0).max_ram_mib, 2048);
        // With 4096 MiB already committed to containers, cap reflects avail + committed (6144 MiB).
        assert_eq!(host_container_pool_caps(&low_free, 4096).max_ram_mib, 6144);
    }
}
