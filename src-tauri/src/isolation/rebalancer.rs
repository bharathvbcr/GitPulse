//! Dynamic cgroup rebalancing for OCI container lanes with strict remaining-pool admission
//! fallback for non-resizable microVM backends (such as `AppleContainerBackend`).
//!
//! Safety invariants:
//! - Never shrink an OCI container's memory limit below `memory_used_bytes + safety_headroom_mib`
//!   (and never shrink memory if live usage stats are unavailable).
//! - Shrink over-budget lanes first, then grow under-budget lanes only into actual remaining
//!   host pool headroom.
//! - Commit updated limits to `ContainerLaneState` and `EffectiveIsolation` ONLY after
//!   `ContainerBackend::update_lane_limits` succeeds.
//! - Skip non-resizable (`!supports_live_limit_updates`) and `RemoteSsh` lanes during live
//!   rebalancing; enforce strict zero-overcommit remaining-pool caps at admission time instead.

use crate::isolation::backend::ContainerBackend;
use crate::isolation::policy::{
    recommend_container_limits_for_pool, ContainerRuntimeKind, ResourceLimits, MIN_LANE_MEMORY_MIB,
};
use crate::sysload::{host_container_pool_caps, HostResourceSnapshot};
use std::collections::HashMap;

/// Default headroom (MiB) kept above measured container working set when shrinking memory limits.
pub const DEFAULT_SAFETY_HEADROOM_MIB: u64 = 256;

/// Event that triggered an asynchronous background rebalance pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebalanceTrigger {
    LaneStarted,
    LaneExited,
    GovernorTierChanged,
}

/// Snapshot of an active container lane in the committed-resource ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebalanceLaneEntry {
    pub session_id: String,
    pub lane_id: String,
    pub runtime: ContainerRuntimeKind,
    pub supports_live_limit_updates: bool,
    pub requested_limits: ResourceLimits,
    pub committed_limits: ResourceLimits,
}

impl RebalanceLaneEntry {
    /// Whether this lane is eligible for local OCI live cgroup rebalancing.
    pub fn is_rebalanceable_oci(&self) -> bool {
        self.supports_live_limit_updates && self.runtime != ContainerRuntimeKind::RemoteSsh
    }
}

/// Summary of a single rebalance pass (useful for diagnostics and tests).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebalanceReport {
    pub updated: usize,
    pub clamped_for_safety: usize,
    pub failed: usize,
    pub skipped_non_resizable: usize,
}

/// Computes the admission-time resource limits for a new container lane against the live
/// committed-resource ledger and host load snapshot.
///
/// - Under severe host pressure (`!caps.admit_new_lanes`), admission is refused.
/// - For non-resizable backends (`AppleContainerBackend`), enforces strict remaining-pool
///   budgeting with zero overcommit and refuses admission if remaining pool is exhausted.
/// - For live-resizable OCI backends, allocates within remaining pool headroom (or a minimal
///   bootstrap floor when existing OCI lanes currently occupy the pool and will be shrunk
///   asynchronously by the background rebalancer).
pub fn plan_lane_admission(
    snapshot: &HostResourceSnapshot,
    active_lanes: &[RebalanceLaneEntry],
    requested: &ResourceLimits,
    supports_live_limit_updates: bool,
) -> Result<ResourceLimits, String> {
    let base = requested.sanitized();
    let committed_ram_mib: u64 = active_lanes
        .iter()
        .map(|l| l.committed_limits.memory_mib)
        .fold(0u64, u64::saturating_add);
    let committed_cpus: u32 = active_lanes
        .iter()
        .map(|l| l.committed_limits.cpus)
        .fold(0u32, u32::saturating_add);

    let caps = host_container_pool_caps(snapshot, committed_ram_mib);
    if !caps.admit_new_lanes {
        return Err(
            "Host load governor is under severe pressure; refusing new container lane launch."
                .into(),
        );
    }

    let remaining_ram_mib = caps.max_ram_mib.saturating_sub(committed_ram_mib);
    let remaining_cpus = caps.max_cpus.saturating_sub(committed_cpus);

    if !supports_live_limit_updates {
        if remaining_ram_mib < MIN_LANE_MEMORY_MIB {
            return Err(format!(
                "Insufficient remaining host memory pool for non-resizable container lane ({remaining_ram_mib} MiB remaining of {} MiB pool cap; {committed_ram_mib} MiB committed).",
                caps.max_ram_mib
            ));
        }
        if remaining_cpus == 0 {
            return Err(format!(
                "Insufficient remaining host CPU pool for non-resizable container lane (0 vCPUs remaining of {} vCPU pool cap; {committed_cpus} vCPUs committed).",
                caps.max_cpus
            ));
        }
        let total_lanes = active_lanes.len() + 1;
        let fair = recommend_container_limits_for_pool(
            caps.max_ram_mib,
            caps.max_cpus,
            total_lanes,
            &base,
        );
        let admitted_ram = base
            .memory_mib
            .min(fair.memory_mib)
            .min(remaining_ram_mib)
            .max(MIN_LANE_MEMORY_MIB)
            .min(remaining_ram_mib);
        let admitted_cpus = base
            .cpus
            .min(fair.cpus)
            .min(remaining_cpus)
            .max(1)
            .min(remaining_cpus);
        return Ok(ResourceLimits {
            memory_mib: admitted_ram,
            cpus: admitted_cpus,
            pids_limit: base.pids_limit,
        });
    }

    // Live-resizable OCI lane: reserve fixed (non-resizable) lanes first, then share the
    // remaining OCI pool across active OCI lanes + this new lane.
    let fixed_ram_mib: u64 = active_lanes
        .iter()
        .filter(|l| !l.is_rebalanceable_oci())
        .map(|l| l.committed_limits.memory_mib)
        .fold(0u64, u64::saturating_add);
    let fixed_cpus: u32 = active_lanes
        .iter()
        .filter(|l| !l.is_rebalanceable_oci())
        .map(|l| l.committed_limits.cpus)
        .fold(0u32, u32::saturating_add);

    let oci_pool_ram_mib = caps.max_ram_mib.saturating_sub(fixed_ram_mib);
    let oci_pool_cpus = caps.max_cpus.saturating_sub(fixed_cpus);
    let oci_lanes_after = active_lanes
        .iter()
        .filter(|l| l.is_rebalanceable_oci())
        .count()
        + 1;

    let min_required_ram = (oci_lanes_after as u64).saturating_mul(MIN_LANE_MEMORY_MIB);
    if oci_pool_ram_mib < min_required_ram {
        return Err(format!(
            "Insufficient host container memory pool for {oci_lanes_after} OCI lanes ({oci_pool_ram_mib} MiB available; need at least {min_required_ram} MiB)."
        ));
    }
    if oci_pool_cpus == 0 {
        return Err(
            "Insufficient host container CPU pool for new OCI lane (0 vCPUs available after fixed lanes)."
                .into(),
        );
    }

    let fair = recommend_container_limits_for_pool(
        oci_pool_ram_mib,
        oci_pool_cpus,
        oci_lanes_after,
        &base,
    );
    let admitted_ram = if remaining_ram_mib >= MIN_LANE_MEMORY_MIB {
        fair.memory_mib
            .min(remaining_ram_mib)
            .max(MIN_LANE_MEMORY_MIB)
    } else {
        // Existing OCI lanes currently occupy the pool; bootstrap at the safe floor and let
        // the background rebalancer shrink existing lanes and grow this lane into freed room.
        MIN_LANE_MEMORY_MIB
    };
    let admitted_cpus = if remaining_cpus >= 1 {
        fair.cpus.min(remaining_cpus).max(1)
    } else {
        1
    };

    Ok(ResourceLimits {
        memory_mib: admitted_ram,
        cpus: admitted_cpus,
        pids_limit: base.pids_limit,
    })
}

/// Computes water-filling fair-share targets across active OCI lanes within `(pool_ram_mib, pool_cpus)`.
pub fn compute_fair_share_targets(
    pool_ram_mib: u64,
    pool_cpus: u32,
    oci_lanes: &[&RebalanceLaneEntry],
) -> Vec<ResourceLimits> {
    if oci_lanes.is_empty() {
        return Vec::new();
    }

    let requested: Vec<ResourceLimits> = oci_lanes
        .iter()
        .map(|l| l.requested_limits.sanitized())
        .collect();

    // Water-filling for RAM (MiB).
    let mut ram_targets = vec![0u64; oci_lanes.len()];
    let mut ram_done = vec![false; oci_lanes.len()];
    let mut ram_left = pool_ram_mib;
    loop {
        let remaining_indices: Vec<usize> = ram_done
            .iter()
            .enumerate()
            .filter_map(|(i, &done)| (!done).then_some(i))
            .collect();
        if remaining_indices.is_empty() {
            break;
        }
        let share = ram_left / (remaining_indices.len() as u64);
        let mut capped_any = false;
        for &idx in &remaining_indices {
            if requested[idx].memory_mib <= share {
                ram_targets[idx] = requested[idx].memory_mib.max(MIN_LANE_MEMORY_MIB);
                ram_left = ram_left.saturating_sub(ram_targets[idx]);
                ram_done[idx] = true;
                capped_any = true;
            }
        }
        if !capped_any {
            let final_share = share.max(MIN_LANE_MEMORY_MIB);
            for &idx in &remaining_indices {
                ram_targets[idx] = requested[idx]
                    .memory_mib
                    .min(final_share)
                    .max(MIN_LANE_MEMORY_MIB);
            }
            break;
        }
    }

    // Water-filling for CPUs.
    let mut cpu_targets = vec![1u32; oci_lanes.len()];
    let mut cpu_done = vec![false; oci_lanes.len()];
    let mut cpus_left = pool_cpus;
    loop {
        let remaining_indices: Vec<usize> = cpu_done
            .iter()
            .enumerate()
            .filter_map(|(i, &done)| (!done).then_some(i))
            .collect();
        if remaining_indices.is_empty() {
            break;
        }
        let share = cpus_left / (u32::try_from(remaining_indices.len()).unwrap_or(u32::MAX));
        let mut capped_any = false;
        for &idx in &remaining_indices {
            if requested[idx].cpus <= share {
                cpu_targets[idx] = requested[idx].cpus.max(1);
                cpus_left = cpus_left.saturating_sub(cpu_targets[idx]);
                cpu_done[idx] = true;
                capped_any = true;
            }
        }
        if !capped_any {
            let final_share = share.max(1);
            for &idx in &remaining_indices {
                cpu_targets[idx] = requested[idx].cpus.min(final_share).max(1);
            }
            break;
        }
    }

    oci_lanes
        .iter()
        .enumerate()
        .map(|(i, lane)| ResourceLimits {
            memory_mib: ram_targets[i],
            cpus: cpu_targets[i],
            pids_limit: lane.committed_limits.pids_limit,
        })
        .collect()
}

/// Runs one synchronous shrink-then-grow rebalance pass over active OCI lanes.
///
/// Must always be called from a background worker thread (never on the UI thread).
pub fn rebalance_oci_lanes<FBackend, FCommit>(
    snapshot: &HostResourceSnapshot,
    active_lanes: &[RebalanceLaneEntry],
    safety_headroom_mib: u64,
    mut resolve_backend: FBackend,
    mut on_commit: FCommit,
) -> RebalanceReport
where
    FBackend: FnMut(ContainerRuntimeKind) -> Result<Box<dyn ContainerBackend>, String>,
    FCommit: FnMut(&str, &ResourceLimits),
{
    let mut report = RebalanceReport::default();
    if active_lanes.is_empty() {
        return report;
    }

    let mut oci_lanes: Vec<RebalanceLaneEntry> = Vec::new();
    let mut fixed_ram_mib = 0u64;
    let mut fixed_cpus = 0u32;

    for lane in active_lanes {
        if lane.is_rebalanceable_oci() {
            oci_lanes.push(lane.clone());
        } else {
            report.skipped_non_resizable += 1;
            fixed_ram_mib = fixed_ram_mib.saturating_add(lane.committed_limits.memory_mib);
            fixed_cpus = fixed_cpus.saturating_add(lane.committed_limits.cpus);
        }
    }

    if oci_lanes.is_empty() {
        return report;
    }

    let total_committed_ram: u64 = active_lanes
        .iter()
        .map(|l| l.committed_limits.memory_mib)
        .fold(0u64, u64::saturating_add);
    let caps = host_container_pool_caps(snapshot, total_committed_ram);
    let oci_pool_ram_mib = caps.max_ram_mib.saturating_sub(fixed_ram_mib);
    let oci_pool_cpus = caps.max_cpus.saturating_sub(fixed_cpus);

    let oci_refs: Vec<&RebalanceLaneEntry> = oci_lanes.iter().collect();
    let targets = compute_fair_share_targets(oci_pool_ram_mib, oci_pool_cpus, &oci_refs);

    let mut backends: HashMap<ContainerRuntimeKind, Box<dyn ContainerBackend>> = HashMap::new();

    // Phase 1: Shrink over-budget lanes first so cgroup headroom is freed before growing others.
    for (lane, target) in oci_lanes.iter_mut().zip(targets.iter()) {
        let wants_ram_shrink = target.memory_mib < lane.committed_limits.memory_mib;
        let wants_cpu_shrink = target.cpus < lane.committed_limits.cpus;
        if !wants_ram_shrink && !wants_cpu_shrink {
            continue;
        }

        let backend = match backends.entry(lane.runtime) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                match resolve_backend(lane.runtime) {
                    Ok(b) => slot.insert(b),
                    Err(err) => {
                        log::warn!(
                            target: "isolation",
                            "rebalancer could not resolve backend {:?} for lane '{}': {err}",
                            lane.runtime,
                            lane.lane_id
                        );
                        report.failed += 1;
                        continue;
                    }
                }
            }
        };

        if !backend.supports_live_limit_updates() {
            report.skipped_non_resizable += 1;
            continue;
        }

        let mut next_ram = lane.committed_limits.memory_mib;
        if wants_ram_shrink {
            match backend
                .lane_stats(&lane.lane_id)
                .ok()
                .and_then(|s| s.memory_used_bytes)
            {
                Some(used_bytes) => {
                    let used_mib = used_bytes.div_ceil(1024 * 1024);
                    let safe_floor_mib = used_mib
                        .saturating_add(safety_headroom_mib)
                        .max(MIN_LANE_MEMORY_MIB);
                    let clamped = target
                        .memory_mib
                        .max(safe_floor_mib)
                        .min(lane.committed_limits.memory_mib);
                    if clamped > target.memory_mib {
                        report.clamped_for_safety += 1;
                    }
                    next_ram = clamped;
                }
                None => {
                    // Safety guardrail: never shrink memory without a live working-set reading.
                    report.clamped_for_safety += 1;
                }
            }
        }

        let next_cpus = if wants_cpu_shrink {
            target.cpus.max(1)
        } else {
            lane.committed_limits.cpus
        };

        let next_limits = ResourceLimits {
            memory_mib: next_ram,
            cpus: next_cpus,
            pids_limit: lane.committed_limits.pids_limit,
        };
        if next_limits == lane.committed_limits {
            continue;
        }

        match backend.update_lane_limits(&lane.lane_id, &next_limits) {
            Ok(()) => {
                lane.committed_limits = next_limits.clone();
                on_commit(&lane.session_id, &next_limits);
                report.updated += 1;
            }
            Err(err) => {
                log::warn!(
                    target: "isolation",
                    "rebalancer shrink failed for lane '{}' (retaining prior limits {:?}): {err}",
                    lane.lane_id,
                    lane.committed_limits
                );
                report.failed += 1;
            }
        }
    }

    // Phase 2: Grow under-budget lanes only into actual remaining pool headroom.
    let current_oci_ram: u64 = oci_lanes
        .iter()
        .map(|l| l.committed_limits.memory_mib)
        .fold(0u64, u64::saturating_add);
    let current_oci_cpus: u32 = oci_lanes
        .iter()
        .map(|l| l.committed_limits.cpus)
        .fold(0u32, u32::saturating_add);

    let mut headroom_ram = oci_pool_ram_mib.saturating_sub(current_oci_ram);
    let mut headroom_cpus = oci_pool_cpus.saturating_sub(current_oci_cpus);

    for (lane, target) in oci_lanes.iter_mut().zip(targets.iter()) {
        let desired_ram_grow = target
            .memory_mib
            .saturating_sub(lane.committed_limits.memory_mib);
        let desired_cpu_grow = target.cpus.saturating_sub(lane.committed_limits.cpus);
        let ram_grow = desired_ram_grow.min(headroom_ram);
        let cpu_grow = desired_cpu_grow.min(headroom_cpus);
        if ram_grow == 0 && cpu_grow == 0 {
            continue;
        }

        let backend = match backends.entry(lane.runtime) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                match resolve_backend(lane.runtime) {
                    Ok(b) => slot.insert(b),
                    Err(err) => {
                        log::warn!(
                            target: "isolation",
                            "rebalancer could not resolve backend {:?} for lane '{}': {err}",
                            lane.runtime,
                            lane.lane_id
                        );
                        report.failed += 1;
                        continue;
                    }
                }
            }
        };

        if !backend.supports_live_limit_updates() {
            report.skipped_non_resizable += 1;
            continue;
        }

        let next_limits = ResourceLimits {
            memory_mib: lane.committed_limits.memory_mib.saturating_add(ram_grow),
            cpus: lane.committed_limits.cpus.saturating_add(cpu_grow),
            pids_limit: lane.committed_limits.pids_limit,
        };

        match backend.update_lane_limits(&lane.lane_id, &next_limits) {
            Ok(()) => {
                lane.committed_limits = next_limits.clone();
                headroom_ram = headroom_ram.saturating_sub(ram_grow);
                headroom_cpus = headroom_cpus.saturating_sub(cpu_grow);
                on_commit(&lane.session_id, &next_limits);
                report.updated += 1;
            }
            Err(err) => {
                log::warn!(
                    target: "isolation",
                    "rebalancer grow failed for lane '{}' (retaining prior limits {:?}): {err}",
                    lane.lane_id,
                    lane.committed_limits
                );
                report.failed += 1;
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::backend::{
        BackendProbe, ContainerLaneStats, ContainerLaunchConfig, ManagedContainerInfo,
    };
    use crate::sysload::Tier;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct MockBackendState {
        kind: ContainerRuntimeKind,
        supports_updates: bool,
        used_bytes_by_lane: Arc<Mutex<HashMap<String, Option<u64>>>>,
        fail_lanes: Arc<Mutex<Vec<String>>>,
        updates: Arc<Mutex<Vec<(String, ResourceLimits)>>>,
    }

    impl MockBackendState {
        fn new(kind: ContainerRuntimeKind, supports_updates: bool) -> Self {
            Self {
                kind,
                supports_updates,
                used_bytes_by_lane: Arc::new(Mutex::new(HashMap::new())),
                fail_lanes: Arc::new(Mutex::new(Vec::new())),
                updates: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl ContainerBackend for MockBackendState {
        fn kind(&self) -> ContainerRuntimeKind {
            self.kind
        }
        fn probe(&self) -> BackendProbe {
            BackendProbe {
                kind: self.kind,
                available: true,
                version: Some("mock".into()),
                detail: "mock".into(),
            }
        }
        fn build_run_args(&self, _cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
        fn start_lane(&self, _cfg: &ContainerLaunchConfig) -> Result<String, String> {
            Ok("mock-id".into())
        }
        fn stop_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn pause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn unpause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }
        fn supports_live_limit_updates(&self) -> bool {
            self.supports_updates
        }
        fn update_lane_limits(&self, lane_id: &str, limits: &ResourceLimits) -> Result<(), String> {
            if !self.supports_updates {
                return Err("unsupported".into());
            }
            if self
                .fail_lanes
                .lock()
                .unwrap()
                .iter()
                .any(|id| id == lane_id)
            {
                return Err(format!("mock update failure for {lane_id}"));
            }
            self.updates
                .lock()
                .unwrap()
                .push((lane_id.to_owned(), limits.clone()));
            Ok(())
        }
        fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
            let used = self
                .used_bytes_by_lane
                .lock()
                .unwrap()
                .get(lane_id)
                .copied()
                .flatten();
            Ok(ContainerLaneStats {
                lane_id: lane_id.to_owned(),
                memory_used_bytes: used,
                memory_limit_bytes: None,
                cpu_percent: Some(5.0),
                pids_current: Some(8),
            })
        }
        fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
            Ok(vec![])
        }
        fn remove_container(&self, _id_or_name: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn host_16g_8cpu(tier: Tier) -> HostResourceSnapshot {
        HostResourceSnapshot {
            total_ram_mib: 16384,
            available_ram_mib: Some(15000),
            logical_cpus: 8,
            tier,
            admit: tier != Tier::Severe,
        }
    }

    #[test]
    fn four_sequential_oci_lanes_converge_within_host_pool_caps() {
        let host = host_16g_8cpu(Tier::Clear); // pool cap: 12288 MiB, 6 CPUs
        let requested = ResourceLimits {
            memory_mib: 8192,
            cpus: 4,
            pids_limit: 512,
        };
        let mock = MockBackendState::new(ContainerRuntimeKind::Docker, true);
        let mut lanes: Vec<RebalanceLaneEntry> = Vec::new();

        for i in 1..=4 {
            let lane_id = format!("lane-{i}");
            let session_id = format!("sess-{i}");
            let admitted = plan_lane_admission(&host, &lanes, &requested, true).unwrap();
            mock.used_bytes_by_lane
                .lock()
                .unwrap()
                .insert(lane_id.clone(), Some(256 * 1024 * 1024));
            lanes.push(RebalanceLaneEntry {
                session_id: session_id.clone(),
                lane_id,
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested.clone(),
                committed_limits: admitted,
            });

            let mut committed_updates = HashMap::new();
            let report = rebalance_oci_lanes(
                &host,
                &lanes,
                DEFAULT_SAFETY_HEADROOM_MIB,
                |_| Ok(Box::new(mock.clone())),
                |sid, new_lim| {
                    committed_updates.insert(sid.to_owned(), new_lim.clone());
                },
            );
            assert_eq!(report.failed, 0);
            for lane in &mut lanes {
                if let Some(updated) = committed_updates.get(&lane.session_id) {
                    lane.committed_limits = updated.clone();
                }
            }

            let total_ram: u64 = lanes.iter().map(|l| l.committed_limits.memory_mib).sum();
            let total_cpus: u32 = lanes.iter().map(|l| l.committed_limits.cpus).sum();
            assert!(
                total_ram <= 12288,
                "step {i}: total_ram {total_ram} exceeded 12288 MiB cap"
            );
            assert!(
                total_cpus <= 6,
                "step {i}: total_cpus {total_cpus} exceeded 6 vCPU cap"
            );
        }

        // All 4 lanes converge to equal fair-share limits: 3072 MiB and 1 vCPU each.
        for lane in &lanes {
            assert_eq!(lane.committed_limits.memory_mib, 3072);
            assert_eq!(lane.committed_limits.cpus, 1);
        }
        assert!(!mock.updates.lock().unwrap().is_empty());
    }

    #[test]
    fn rebalancer_clamps_shrink_to_working_set_plus_safety_headroom() {
        let host = host_16g_8cpu(Tier::Elevated); // pool cap: 8192 MiB, 4 CPUs -> 4096 MiB fair share for 2 lanes
        let requested = ResourceLimits {
            memory_mib: 8192,
            cpus: 4,
            pids_limit: 512,
        };
        let mock = MockBackendState::new(ContainerRuntimeKind::Docker, true);
        // Lane 1 is actively using 5500 MiB; with 256 MiB headroom, cannot shrink below 5756 MiB.
        mock.used_bytes_by_lane
            .lock()
            .unwrap()
            .insert("lane-1".into(), Some(5500 * 1024 * 1024));
        // Lane 2 has no stats available -> must refuse memory shrink completely.
        mock.used_bytes_by_lane
            .lock()
            .unwrap()
            .insert("lane-2".into(), None);

        let mut lanes = vec![
            RebalanceLaneEntry {
                session_id: "s1".into(),
                lane_id: "lane-1".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested.clone(),
                committed_limits: ResourceLimits {
                    memory_mib: 6144,
                    cpus: 3,
                    pids_limit: 512,
                },
            },
            RebalanceLaneEntry {
                session_id: "s2".into(),
                lane_id: "lane-2".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested,
                committed_limits: ResourceLimits {
                    memory_mib: 6144,
                    cpus: 3,
                    pids_limit: 512,
                },
            },
        ];

        let mut committed = HashMap::new();
        let report = rebalance_oci_lanes(
            &host,
            &lanes,
            DEFAULT_SAFETY_HEADROOM_MIB,
            |_| Ok(Box::new(mock.clone())),
            |sid, lim| {
                committed.insert(sid.to_owned(), lim.clone());
            },
        );
        for lane in &mut lanes {
            if let Some(lim) = committed.get(&lane.session_id) {
                lane.committed_limits = lim.clone();
            }
        }

        assert_eq!(report.clamped_for_safety, 2);
        assert_eq!(lanes[0].committed_limits.memory_mib, 5500 + 256);
        assert_eq!(lanes[0].committed_limits.cpus, 2);
        // Lane 2 had no memory stats so memory stayed at 6144 MiB while CPU still shrank to 2.
        assert_eq!(lanes[1].committed_limits.memory_mib, 6144);
        assert_eq!(lanes[1].committed_limits.cpus, 2);
    }

    #[test]
    fn failed_update_retains_prior_ledger_value_and_prevents_overcommit() {
        let host = host_16g_8cpu(Tier::Clear); // pool cap: 12288 MiB, 6 CPUs
        let requested = ResourceLimits {
            memory_mib: 8192,
            cpus: 4,
            pids_limit: 512,
        };
        let mock = MockBackendState::new(ContainerRuntimeKind::Docker, true);
        mock.used_bytes_by_lane
            .lock()
            .unwrap()
            .insert("lane-1".into(), Some(1024 * 1024 * 1024));
        // Force update_lane_limits to fail on lane-1.
        mock.fail_lanes.lock().unwrap().push("lane-1".into());

        let mut lanes = vec![
            RebalanceLaneEntry {
                session_id: "s1".into(),
                lane_id: "lane-1".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested.clone(),
                committed_limits: ResourceLimits {
                    memory_mib: 8192,
                    cpus: 4,
                    pids_limit: 512,
                },
            },
            RebalanceLaneEntry {
                session_id: "s2".into(),
                lane_id: "lane-2".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested,
                committed_limits: ResourceLimits {
                    memory_mib: 4096,
                    cpus: 2,
                    pids_limit: 512,
                },
            },
        ];

        let mut committed = HashMap::new();
        let report = rebalance_oci_lanes(
            &host,
            &lanes,
            DEFAULT_SAFETY_HEADROOM_MIB,
            |_| Ok(Box::new(mock.clone())),
            |sid, lim| {
                committed.insert(sid.to_owned(), lim.clone());
            },
        );
        for lane in &mut lanes {
            if let Some(lim) = committed.get(&lane.session_id) {
                lane.committed_limits = lim.clone();
            }
        }

        assert_eq!(report.failed, 1);
        assert_eq!(report.updated, 0);
        // Lane 1 retained its prior 8192 MiB / 4 CPUs; Lane 2 was NOT grown into unfreed headroom.
        assert_eq!(lanes[0].committed_limits.memory_mib, 8192);
        assert_eq!(lanes[0].committed_limits.cpus, 4);
        assert_eq!(lanes[1].committed_limits.memory_mib, 4096);
        assert_eq!(lanes[1].committed_limits.cpus, 2);
    }

    #[test]
    fn apple_microvm_skips_live_rebalancing_and_enforces_zero_overcommit_admission() {
        let host = host_16g_8cpu(Tier::Clear); // pool cap: 12288 MiB, 6 CPUs
        let requested = ResourceLimits {
            memory_mib: 6144,
            cpus: 3,
            pids_limit: 512,
        };
        let mock = MockBackendState::new(ContainerRuntimeKind::AppleContainer, false);
        let mut lanes: Vec<RebalanceLaneEntry> = Vec::new();

        // Launch 1: admitted (6144 MiB, 3 CPUs). Remaining: 6144 MiB, 3 CPUs.
        let l1 = plan_lane_admission(&host, &lanes, &requested, false).unwrap();
        assert_eq!(l1.memory_mib, 6144);
        assert_eq!(l1.cpus, 3);
        lanes.push(RebalanceLaneEntry {
            session_id: "s1".into(),
            lane_id: "vm-1".into(),
            runtime: ContainerRuntimeKind::AppleContainer,
            supports_live_limit_updates: false,
            requested_limits: requested.clone(),
            committed_limits: l1,
        });

        // Launch 2: admitted (6144 MiB, 3 CPUs). Remaining: 0 MiB, 0 CPUs.
        let l2 = plan_lane_admission(&host, &lanes, &requested, false).unwrap();
        assert_eq!(l2.memory_mib, 6144);
        assert_eq!(l2.cpus, 3);
        lanes.push(RebalanceLaneEntry {
            session_id: "s2".into(),
            lane_id: "vm-2".into(),
            runtime: ContainerRuntimeKind::AppleContainer,
            supports_live_limit_updates: false,
            requested_limits: requested.clone(),
            committed_limits: l2,
        });

        // Launch 3: refused because remaining pool is exhausted (zero overcommit).
        let err = plan_lane_admission(&host, &lanes, &requested, false).unwrap_err();
        assert!(err.contains("Insufficient remaining host"));

        // Rebalancer skips all Apple microVM lanes without invoking update_lane_limits.
        let report = rebalance_oci_lanes(
            &host,
            &lanes,
            DEFAULT_SAFETY_HEADROOM_MIB,
            |_| Ok(Box::new(mock.clone())),
            |_, _| panic!("must not commit updates for non-resizable microVM lanes"),
        );
        assert_eq!(report.skipped_non_resizable, 2);
        assert_eq!(report.updated, 0);
        assert!(mock.updates.lock().unwrap().is_empty());

        // Severe pressure refuses new launches even with 0 active lanes.
        let severe = host_16g_8cpu(Tier::Severe);
        assert!(plan_lane_admission(&severe, &[], &requested, false).is_err());
        assert!(plan_lane_admission(&severe, &[], &requested, true).is_err());
    }

    #[test]
    fn background_rebalance_runs_off_caller_thread_and_grows_remaining_lanes_on_exit() {
        let host = host_16g_8cpu(Tier::Clear); // 12288 MiB, 6 CPUs
        let requested = ResourceLimits {
            memory_mib: 8192,
            cpus: 4,
            pids_limit: 512,
        };
        let mock = MockBackendState::new(ContainerRuntimeKind::Docker, true);
        mock.used_bytes_by_lane
            .lock()
            .unwrap()
            .insert("lane-1".into(), Some(512 * 1024 * 1024));
        mock.used_bytes_by_lane
            .lock()
            .unwrap()
            .insert("lane-2".into(), Some(512 * 1024 * 1024));

        // After lanes 3 & 4 exit, lanes 1 & 2 are still at 3072 MiB / 1 CPU and should grow to 6144 MiB / 3 CPUs.
        let lanes = vec![
            RebalanceLaneEntry {
                session_id: "s1".into(),
                lane_id: "lane-1".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested.clone(),
                committed_limits: ResourceLimits {
                    memory_mib: 3072,
                    cpus: 1,
                    pids_limit: 512,
                },
            },
            RebalanceLaneEntry {
                session_id: "s2".into(),
                lane_id: "lane-2".into(),
                runtime: ContainerRuntimeKind::Docker,
                supports_live_limit_updates: true,
                requested_limits: requested,
                committed_limits: ResourceLimits {
                    memory_mib: 3072,
                    cpus: 1,
                    pids_limit: 512,
                },
            },
        ];

        let caller_tid = std::thread::current().id();
        let worker_tid = Arc::new(Mutex::new(None));
        let worker_tid_clone = worker_tid.clone();
        let committed = Arc::new(Mutex::new(HashMap::new()));
        let committed_clone = committed.clone();

        let handle = std::thread::Builder::new()
            .name("test-rebalancer-worker".into())
            .spawn(move || {
                *worker_tid_clone.lock().unwrap() = Some(std::thread::current().id());
                rebalance_oci_lanes(
                    &host,
                    &lanes,
                    DEFAULT_SAFETY_HEADROOM_MIB,
                    |_| Ok(Box::new(mock.clone())),
                    |sid, lim| {
                        committed_clone
                            .lock()
                            .unwrap()
                            .insert(sid.to_owned(), lim.clone());
                    },
                )
            })
            .unwrap();

        let report = handle.join().unwrap();
        assert_eq!(report.updated, 2);
        assert_ne!(*worker_tid.lock().unwrap(), Some(caller_tid));
        let committed_map = committed.lock().unwrap();
        assert_eq!(committed_map["s1"].memory_mib, 6144);
        assert_eq!(committed_map["s1"].cpus, 3);
        assert_eq!(committed_map["s2"].memory_mib, 6144);
        assert_eq!(committed_map["s2"].cpus, 3);
    }
}
