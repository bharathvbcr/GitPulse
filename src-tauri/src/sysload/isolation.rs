//! Container lane memory and CPU admission budgeting under live host load.

use super::governor::{Binding, Reason, Tier};
use super::sampler::HostLoadStatus;
use crate::isolation::policy::{
    recommend_container_limits, CommittedContainerResources, ContainerCapacityError,
    ContainerPoolCapacity, ResourceLimits,
};

const BYTES_PER_MIB: u64 = 1024 * 1024;
const FALLBACK_RAM_MIB: u64 = 8192;
const FALLBACK_LOGICAL_CORES: u32 = 4;

/// Result of admitting a container lane against live host pool headroom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerBudgetDecision {
    /// Final enforced limits to pass to `ContainerLaunchConfig` and report in `EffectiveIsolation`.
    pub limits: ResourceLimits,
    /// Host container pool cap evaluated at admission time.
    pub pool: ContainerPoolCapacity,
    /// Load governor tier observed at admission time.
    pub tier: Tier,
    /// Present when host headroom or pressure clamped `limits` below the requested policy limits.
    pub clamped_reason: Option<String>,
}

/// Reason a container lane launch was refused by admission budgeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerAdmissionError {
    /// Host load governor is in `Tier::Severe` or actively refusing launches.
    SeverePressure {
        binding: Option<Binding>,
        detail: String,
        active_lanes: Vec<String>,
    },
    /// Remaining host pool memory or CPUs fell below the safe per-lane floor.
    CapacityExhausted {
        cause: ContainerCapacityError,
        tier: Tier,
        active_lanes: Vec<String>,
    },
}

impl std::fmt::Display for ContainerAdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SeverePressure {
                binding,
                detail,
                active_lanes,
            } => {
                let cause = binding.map_or_else(
                    || "host load is severe".to_owned(),
                    |b| b.cause_phrase().to_owned(),
                );
                write!(
                    f,
                    "Refusing container launch under severe host pressure ({cause}: {detail})."
                )?;
                write_active_lane_guidance(f, active_lanes)
            }
            Self::CapacityExhausted {
                cause,
                tier,
                active_lanes,
            } => {
                if *tier == Tier::Elevated {
                    write!(
                        f,
                        "Refusing container launch under elevated host memory pressure: {cause}."
                    )?;
                } else {
                    write!(f, "Refusing container launch: {cause}.")?;
                }
                write_active_lane_guidance(f, active_lanes)
            }
        }
    }
}

impl std::error::Error for ContainerAdmissionError {}

fn write_active_lane_guidance(
    f: &mut std::fmt::Formatter<'_>,
    active_lanes: &[String],
) -> std::fmt::Result {
    if active_lanes.is_empty() {
        write!(
            f,
            " Free host memory or CPU headroom before launching a new container lane."
        )
    } else {
        write!(
            f,
            " Active container lanes: {}. Close an idle lane to free capacity.",
            active_lanes.join(", ")
        )
    }
}

/// Effective governor verdict extracted from either the in-process governor
/// (app process / unit tests) or the published `host-load.v1` snapshot
/// (`waylode-ptyd`).
struct EffectivePressure {
    tier: Tier,
    admit: bool,
    binding: Option<Binding>,
    detail: String,
}

fn effective_pressure(status: &HostLoadStatus) -> EffectivePressure {
    let verdict = &status.governor.verdict;
    if verdict.reason != Reason::NotGoverned {
        return EffectivePressure {
            tier: verdict.tier,
            admit: verdict.admit,
            binding: verdict.binding,
            detail: verdict.message.clone(),
        };
    }

    if status.sensor.state.governs() {
        if let Some(published) = status
            .snapshot
            .as_ref()
            .and_then(|snap| snap.verdict.value())
        {
            return EffectivePressure {
                tier: published.tier,
                admit: published.admit,
                binding: published.binding,
                detail: format!("published host-load verdict tier={:?}", published.tier),
            };
        }
    }

    EffectivePressure {
        tier: Tier::Clear,
        admit: true,
        binding: None,
        detail: "ungoverned".to_owned(),
    }
}

fn derive_host_pool(
    status: &HostLoadStatus,
    tier: Tier,
    fallback_physical_ram_mib: Option<u64>,
    fallback_logical_cores: Option<u32>,
) -> ContainerPoolCapacity {
    let governing_host = status
        .sensor
        .state
        .governs()
        .then(|| status.snapshot.as_ref().map(|snap| snap.host))
        .flatten();

    let total_ram_mib = governing_host
        .and_then(|host| host.memsize.value())
        .map(|bytes| bytes / BYTES_PER_MIB)
        .filter(|mib| *mib > 0)
        .or_else(|| fallback_physical_ram_mib.filter(|mib| *mib > 0))
        .unwrap_or(FALLBACK_RAM_MIB);

    // 75% of total physical RAM is always the hard upper bound for all container lanes combined.
    let hard_ram_ceiling_mib = total_ram_mib.saturating_mul(3) / 4;

    let live_headroom_mib = governing_host
        .and_then(|host| host.memory.value())
        .map(|mem| {
            let used_mib = mem.used_bytes / BYTES_PER_MIB;
            let swap_used_mib = governing_host
                .and_then(|host| host.swap_used.value())
                .unwrap_or(0)
                / BYTES_PER_MIB;
            total_ram_mib
                .saturating_sub(used_mib)
                .saturating_sub(swap_used_mib)
        });

    let base_memory_pool_mib = match live_headroom_mib {
        Some(headroom) => hard_ram_ceiling_mib.min(headroom),
        None => hard_ram_ceiling_mib,
    };

    let logical_cores = governing_host
        .and_then(|host| host.cores.value())
        .map(|cores| u32::from(cores.logical))
        .filter(|cores| *cores > 0)
        .or_else(|| fallback_logical_cores.filter(|cores| *cores > 0))
        .unwrap_or(FALLBACK_LOGICAL_CORES);

    let (memory_mib, cpus) = match tier {
        Tier::Clear => (
            base_memory_pool_mib,
            (logical_cores.saturating_mul(3) / 4).max(1),
        ),
        // Tightly reduce container pool under elevated host memory/load pressure.
        Tier::Elevated => (base_memory_pool_mib / 2, (logical_cores / 2).max(1)),
        Tier::Severe => (0, 0),
    };

    ContainerPoolCapacity { memory_mib, cpus }
}

/// Pure admission evaluator over a [`HostLoadStatus`] snapshot and committed lane usage.
///
/// Separated from [`container_lane_memory_budget`] so unit tests can exercise live memory,
/// swap, core count, and governor tier transitions deterministically without touching host
/// global state.
pub fn container_lane_budget_from_status(
    status: &HostLoadStatus,
    fallback_physical_ram_mib: Option<u64>,
    fallback_logical_cores: Option<u32>,
    requested: &ResourceLimits,
    committed: &CommittedContainerResources,
    active_lane_ids: &[String],
) -> Result<ContainerBudgetDecision, ContainerAdmissionError> {
    let mut sorted_lanes = active_lane_ids.to_vec();
    sorted_lanes.sort();
    sorted_lanes.dedup();

    let pressure = effective_pressure(status);
    if pressure.tier == Tier::Severe || !pressure.admit {
        return Err(ContainerAdmissionError::SeverePressure {
            binding: pressure.binding,
            detail: pressure.detail,
            active_lanes: sorted_lanes,
        });
    }

    let pool = derive_host_pool(
        status,
        pressure.tier,
        fallback_physical_ram_mib,
        fallback_logical_cores,
    );
    let sanitized = requested.sanitized();
    let limits = recommend_container_limits(pool, *committed, &sanitized).map_err(|cause| {
        ContainerAdmissionError::CapacityExhausted {
            cause,
            tier: pressure.tier,
            active_lanes: sorted_lanes,
        }
    })?;

    let clamped_reason = if limits.memory_mib < sanitized.memory_mib || limits.cpus < sanitized.cpus
    {
        let pressure_note = if pressure.tier == Tier::Elevated {
            " under elevated host memory pressure"
        } else {
            ""
        };
        Some(format!(
                "Container limits clamped by host headroom{pressure_note} (requested {} MiB / {} CPU(s), admitted {} MiB / {} CPU(s); host pool {} MiB / {} CPU(s), {} active lane(s)).",
                sanitized.memory_mib,
                sanitized.cpus,
                limits.memory_mib,
                limits.cpus,
                pool.memory_mib,
                pool.cpus,
                committed.active_lanes,
            ))
    } else {
        None
    };

    Ok(ContainerBudgetDecision {
        limits,
        pool,
        tier: pressure.tier,
        clamped_reason,
    })
}

/// Computes the cgroup/microVM memory and CPU budget for a new container lane from live
/// host load state and already committed active/in-flight lanes.
///
/// Reads only the in-process sampler state or the bounded `host-load.v1` snapshot via
/// [`super::sampler::status`], falling back to cached physical RAM and logical core count
/// when no fresh snapshot is available.
pub fn container_lane_memory_budget(
    requested: &ResourceLimits,
    committed: &CommittedContainerResources,
    active_lane_ids: &[String],
) -> Result<ContainerBudgetDecision, ContainerAdmissionError> {
    let status = super::sampler::status();
    let fallback_ram_mib = super::disk::physical_memory()
        .map(|bytes| bytes / BYTES_PER_MIB)
        .filter(|mib| *mib > 0);
    let fallback_cores = std::thread::available_parallelism()
        .ok()
        .and_then(|n| u32::try_from(n.get()).ok())
        .filter(|cores| *cores > 0);
    container_lane_budget_from_status(
        &status,
        fallback_ram_mib,
        fallback_cores,
        requested,
        committed,
        active_lane_ids,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysload::governor::{GovernorReport, GovernorVerdict, Shed};
    use crate::sysload::profile::{current as current_profile, ProfileChoice};
    use crate::sysload::sampler::{PressureInput, Role};
    use crate::sysload::sensor::{Cores, HostSample, Level, MemorySample, Reading};
    use crate::sysload::snapshot::{PublishedVerdict, Snapshot, TickStats, WriterIdentity};
    use crate::sysload::{Clock, Platform, SensorReport, SensorState};

    fn test_status(
        sensor_state: SensorState,
        governor_tier: Tier,
        governor_admit: bool,
        governor_reason: Reason,
        snapshot: Option<Snapshot>,
    ) -> HostLoadStatus {
        HostLoadStatus {
            platform: Platform::Governed,
            role: Role::Writer,
            sensor: SensorReport {
                state: sensor_state,
                age_ms: Some(100),
                level: Some(Level::Normal),
                enabled: Some(true),
                reason: None,
            },
            pressure: PressureInput::Unavailable,
            governor: GovernorReport {
                verdict: GovernorVerdict {
                    admit: governor_admit,
                    shed: Shed::default(),
                    reason: governor_reason,
                    tier: governor_tier,
                    binding: (governor_tier == Tier::Severe).then_some(Binding::MemoryPressure),
                    sensor: sensor_state,
                    age_ms: Some(100),
                    message: format!("test tier {:?}", governor_tier),
                    warnings: Vec::new(),
                },
                exec_latency: None,
                disk_fill: None,
                refusing_for_s: None,
                notice: false,
                largest_foreign: None,
                override_remaining_s: None,
                advisory: None,
            },
            profile: current_profile(ProfileChoice::Auto),
            snapshot_path: None,
            writer: None,
            writer_is_self: true,
            snapshot,
            procs: None,
            tick: TickStats::default(),
            problems: Vec::new(),
            previous_boot: None,
            launch_queue: Vec::new(),
        }
    }

    fn test_snapshot(
        memsize_gib: u64,
        used_gib: u64,
        swap_used_gib: u64,
        logical_cores: u16,
        published_verdict: Option<PublishedVerdict>,
    ) -> Snapshot {
        let mut snap = Snapshot::empty(
            Clock::now(),
            WriterIdentity {
                pid: 1,
                start_us: 0,
                version: "test".into(),
                path: "test".into(),
            },
            true,
        );
        let gib = 1024 * 1024 * 1024;
        snap.host = HostSample {
            memsize: Reading::Value(memsize_gib * gib),
            memory: Reading::Value(MemorySample {
                used_bytes: used_gib * gib,
                ..Default::default()
            }),
            swap_used: Reading::Value(swap_used_gib * gib),
            cores: Reading::Value(Cores {
                logical: logical_cores,
                levels: 0,
                perf0: 0,
                perf1: 0,
            }),
            ..HostSample::default()
        };
        if let Some(verdict) = published_verdict {
            snap.verdict = Reading::Value(verdict);
        }
        snap
    }

    #[test]
    fn container_lane_budget_scales_and_keeps_safe_floor() {
        let requested = ResourceLimits {
            memory_mib: 65536,
            cpus: 4,
            pids_limit: 512,
        };
        let status = test_status(
            SensorState::Dead,
            Tier::Clear,
            true,
            Reason::NotGoverned,
            None,
        );
        let first = container_lane_budget_from_status(
            &status,
            Some(16 * 1024),
            Some(8),
            &requested,
            &CommittedContainerResources::default(),
            &[],
        )
        .unwrap();
        assert_eq!(first.pool.memory_mib, 12 * 1024);
        assert_eq!(first.pool.cpus, 6);
        assert!(first.limits.memory_mib >= 256);
        assert!(first.limits.memory_mib <= first.pool.memory_mib);
        assert!(first.clamped_reason.is_some());

        let second = container_lane_budget_from_status(
            &status,
            Some(16 * 1024),
            Some(8),
            &requested,
            &CommittedContainerResources {
                memory_mib: 4096,
                cpus: 2,
                active_lanes: 1,
            },
            &["lane-1".into()],
        )
        .unwrap();
        assert!(second.limits.memory_mib >= 256);
        assert!(second.limits.memory_mib <= first.limits.memory_mib);
        assert!(4096 + second.limits.memory_mib <= second.pool.memory_mib);
        assert!(2 + second.limits.cpus <= second.pool.cpus);
    }

    #[test]
    fn elevated_pressure_tightens_pool_and_severe_refuses_launch() {
        let snap = test_snapshot(16, 4, 0, 8, None);
        let requested = ResourceLimits {
            memory_mib: 16384,
            cpus: 8,
            pids_limit: 512,
        };

        let clear_status = test_status(
            SensorState::Fresh,
            Tier::Clear,
            true,
            Reason::Healthy,
            Some(snap.clone()),
        );
        let clear = container_lane_budget_from_status(
            &clear_status,
            None,
            None,
            &requested,
            &CommittedContainerResources::default(),
            &[],
        )
        .unwrap();

        let elevated_status = test_status(
            SensorState::Fresh,
            Tier::Elevated,
            true,
            Reason::Elevated,
            Some(snap.clone()),
        );
        let elevated = container_lane_budget_from_status(
            &elevated_status,
            None,
            None,
            &requested,
            &CommittedContainerResources::default(),
            &[],
        )
        .unwrap();
        assert!(elevated.pool.memory_mib < clear.pool.memory_mib);
        assert!(elevated.pool.cpus < clear.pool.cpus);
        assert!(elevated.limits.memory_mib < clear.limits.memory_mib);
        assert!(elevated
            .clamped_reason
            .as_deref()
            .is_some_and(|r| r.contains("elevated")));

        let severe_status = test_status(
            SensorState::Fresh,
            Tier::Severe,
            false,
            Reason::Pressure,
            Some(snap),
        );
        let err = container_lane_budget_from_status(
            &severe_status,
            None,
            None,
            &requested,
            &CommittedContainerResources {
                memory_mib: 2048,
                cpus: 2,
                active_lanes: 1,
            },
            &["lane-alpha".into()],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("severe"), "{msg}");
        assert!(msg.contains("lane-alpha"), "{msg}");
        assert!(msg.contains("Close an idle lane"), "{msg}");
    }

    #[test]
    fn published_snapshot_verdict_governs_when_process_is_not_governed() {
        let snap = test_snapshot(
            16,
            6,
            1,
            8,
            Some(PublishedVerdict {
                tier: Tier::Severe,
                binding: Some(Binding::MemoryPressure),
                admit: false,
                shed_background: true,
                shed_reactive: true,
            }),
        );
        // Simulates waylode-ptyd where in-process governor is NotGoverned but host-load.v1 is Fresh.
        let status = test_status(
            SensorState::Fresh,
            Tier::Clear,
            true,
            Reason::NotGoverned,
            Some(snap),
        );
        let err = container_lane_budget_from_status(
            &status,
            None,
            None,
            &ResourceLimits::default(),
            &CommittedContainerResources::default(),
            &["lane-busy".into()],
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ContainerAdmissionError::SeverePressure { .. }
        ));
        assert!(err.to_string().contains("lane-busy"));
    }

    #[test]
    fn live_memory_and_swap_headroom_bounds_pool_and_refuses_when_exhausted() {
        // 16 GiB total, 13 GiB used, 2 GiB swap -> 1 GiB (1024 MiB) live headroom.
        let snap = test_snapshot(16, 13, 2, 8, None);
        let status = test_status(
            SensorState::Fresh,
            Tier::Clear,
            true,
            Reason::Healthy,
            Some(snap),
        );
        let decision = container_lane_budget_from_status(
            &status,
            None,
            None,
            &ResourceLimits {
                memory_mib: 4096,
                cpus: 4,
                pids_limit: 512,
            },
            &CommittedContainerResources::default(),
            &[],
        )
        .unwrap();
        assert_eq!(decision.pool.memory_mib, 1024);
        assert_eq!(decision.limits.memory_mib, 1024);

        // With 900 MiB already committed, only 124 MiB remains (< 256 MiB floor) -> refused.
        let err = container_lane_budget_from_status(
            &status,
            None,
            None,
            &ResourceLimits::default(),
            &CommittedContainerResources {
                memory_mib: 900,
                cpus: 2,
                active_lanes: 1,
            },
            &["lane-1".into()],
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ContainerAdmissionError::CapacityExhausted { .. }
        ));
        let msg = err.to_string();
        assert!(msg.contains("lane-1"), "{msg}");
        assert!(msg.contains("256 MiB"), "{msg}");
    }
}
