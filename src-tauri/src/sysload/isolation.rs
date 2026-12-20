// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Container lane memory budget calculation under host memory pressure.

use crate::isolation::policy::{recommend_container_limits, ResourceLimits};

const FALLBACK_RAM_MIB: u64 = 8192;

/// Computes the cgroup/microVM memory budget for a new container lane from host RAM and active lanes.
pub fn container_lane_memory_budget(
    requested: &ResourceLimits,
    active_container_lanes: usize,
) -> ResourceLimits {
    let available_ram_mib = super::disk::physical_memory()
        .map(|bytes| bytes / (1024 * 1024))
        .filter(|mib| *mib > 0)
        .unwrap_or(FALLBACK_RAM_MIB);
    recommend_container_limits(available_ram_mib, active_container_lanes, requested)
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
        assert!(one_lane.memory_mib >= 256);
        assert!(four_lanes.memory_mib >= 256);
        assert!(four_lanes.memory_mib <= one_lane.memory_mib);
    }
}
