//! Visibility-aware, push-on-change IPC gate for host-load telemetry.
//!
//! The sampler ticks on a fixed 2-second cadence for internal governor
//! hysteresis and steward notifications, but the WebView should not be woken
//! every 2 seconds when nothing displayed has changed or the window is hidden.
//!
//! * While a detail consumer (the host-load popover or Health view) is
//!   subscribed and the WebView is visible, full [`HostLoadPulse`] payloads
//!   stream on every tick so live 2-second charts animate smoothly.
//! * Otherwise, while the WebView is visible, a compact summary payload is
//!   emitted on `host-load-summary` only when status-bar fields or governor
//!   state change.
//! * While the WebView is hidden or hibernated, unchanged emissions are
//!   suppressed completely — except that a governor refusal or notice change
//!   is pushed immediately so refusal alerts and forced status-bar overrides
//!   appear without delay.

use super::governor::GovernorPulse;
use super::sampler::{HostLoadPulse, PressureInput, Role};
use super::sensor::{Level, Power, Thermal};
use super::SensorState;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Event emitted when status-bar summary or governor state changes while no
/// detail subscriber is streaming full pulses.
pub const HOST_LOAD_SUMMARY_EVENT: &str = "host-load-summary";
/// Event emitted on every tick while a detail consumer is subscribed.
pub const HOST_LOAD_PULSE_EVENT: &str = "host-load-pulse";
/// Event emitted whenever pressure-relief status changes.
pub const HOST_RELIEF_CHANGED_EVENT: &str = "host-relief-changed";

/// Decision produced by [`HostLoadIpcGate::decide`] for one sampler tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EmitAction {
    /// Suppress IPC emission for this tick.
    Suppress,
    /// Emit a push-on-change summary payload on [`HOST_LOAD_SUMMARY_EVENT`].
    Summary(HostLoadPulse),
    /// Stream a full pulse payload on [`HOST_LOAD_PULSE_EVENT`] for active
    /// detail subscribers.
    FullPulse(HostLoadPulse),
}

/// Fields whose change indicates a governor refusal or alert transition that
/// must be pushed immediately even while the WebView is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GovernorAlertKey {
    enabled: bool,
    state: SensorState,
    role: Role,
    admit: bool,
    shed_background: bool,
    shed_reactive: bool,
    binding: Option<super::Binding>,
    notice: bool,
    overridden: bool,
}

impl GovernorAlertKey {
    fn of(pulse: &HostLoadPulse) -> Self {
        let g: GovernorPulse = pulse.governor;
        Self {
            enabled: pulse.enabled,
            state: pulse.state,
            role: pulse.role,
            admit: g.admit,
            shed_background: g.shed_background,
            shed_reactive: g.shed_reactive,
            binding: g.binding,
            notice: g.notice,
            overridden: g.overridden,
        }
    }
}

/// Quantised status-bar and wallpaper-room key used to suppress unchanged
/// summary emissions when no displayed metric moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SummaryKey {
    alert: GovernorAlertKey,
    pressure: PressureInput,
    level: Option<Level>,
    compressor_thrash: bool,
    power: Option<Power>,
    thermal: Option<Thermal>,
    /// Rounded to 0.05 load/core buckets.
    load_bucket: Option<i64>,
    /// Rounded to whole percentage points (matching status bar display).
    cpu_pct_round: Option<i64>,
    gpu_pct_round: Option<i64>,
    /// Rounded to 64 MiB steps so minor page churn does not spam the status bar.
    mem_used_64m: Option<u64>,
    mem_total_bytes: Option<u64>,
    /// Rounded to whole degrees Celsius.
    thermal_temp_round: Option<i64>,
    /// Rounded to 128 MiB steps (matching status bar GB readout).
    disk_free_128m: Option<u64>,
    disk_total_bytes: Option<u64>,
}

fn round_opt_f64(value: Option<f64>, scale: f64) -> Option<i64> {
    value
        .filter(|v| v.is_finite())
        .map(|v| (v * scale).round() as i64)
}

impl SummaryKey {
    fn of(pulse: &HostLoadPulse) -> Self {
        const MIB_64: u64 = 64 * 1024 * 1024;
        const MIB_128: u64 = 128 * 1024 * 1024;
        Self {
            alert: GovernorAlertKey::of(pulse),
            pressure: pulse.pressure,
            level: pulse.level,
            compressor_thrash: pulse.compressor_thrash,
            power: pulse.power,
            thermal: pulse.thermal,
            load_bucket: round_opt_f64(pulse.load_per_core, 20.0),
            cpu_pct_round: round_opt_f64(pulse.cpu_pct, 1.0),
            gpu_pct_round: round_opt_f64(pulse.gpu_pct, 1.0),
            mem_used_64m: pulse.mem_used_bytes.map(|b| b / MIB_64),
            mem_total_bytes: pulse.mem_total_bytes,
            thermal_temp_round: round_opt_f64(pulse.thermal_temp_c, 1.0),
            disk_free_128m: pulse.disk_free_bytes.map(|b| b / MIB_128),
            disk_total_bytes: pulse.disk_total_bytes,
        }
    }
}

/// Gate deciding whether a sampler tick should emit an IPC event to the
/// WebView, and which event shape to send.
pub struct HostLoadIpcGate {
    visible: AtomicBool,
    detail_subscribers: AtomicUsize,
    last_summary: Mutex<Option<SummaryKey>>,
}

impl Default for HostLoadIpcGate {
    fn default() -> Self {
        Self::new(true)
    }
}

impl HostLoadIpcGate {
    pub fn new(initially_visible: bool) -> Self {
        Self {
            visible: AtomicBool::new(initially_visible),
            detail_subscribers: AtomicUsize::new(0),
            last_summary: Mutex::new(None),
        }
    }

    /// Updates whether the main WebView is currently visible.
    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Release);
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    /// Registers a detail consumer (host-load popover or Health view).
    pub fn subscribe_detail(&self) -> usize {
        self.detail_subscribers.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Unregisters a detail consumer, saturating at zero.
    pub fn unsubscribe_detail(&self) -> usize {
        loop {
            let current = self.detail_subscribers.load(Ordering::Acquire);
            if current == 0 {
                return 0;
            }
            if self
                .detail_subscribers
                .compare_exchange(current, current - 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return current - 1;
            }
        }
    }

    /// Clears detail subscriber count (e.g. when the WebView reloads).
    pub fn reset_detail_subscribers(&self) {
        self.detail_subscribers.store(0, Ordering::Release);
        *self
            .last_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub fn detail_subscriber_count(&self) -> usize {
        self.detail_subscribers.load(Ordering::Acquire)
    }

    /// Decides what IPC event (if any) to emit for `pulse`.
    pub fn decide(&self, pulse: HostLoadPulse) -> EmitAction {
        let visible = self.visible.load(Ordering::Acquire);
        let detail_count = self.detail_subscribers.load(Ordering::Acquire);
        let key = SummaryKey::of(&pulse);

        let mut last = self
            .last_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if visible && detail_count > 0 {
            *last = Some(key);
            return EmitAction::FullPulse(pulse);
        }

        let alert_changed = last.is_none_or(|prev| prev.alert != key.alert);
        let is_refusal_alert = !key.alert.admit || key.alert.notice;

        let compact = HostLoadPulse {
            swap_used_bytes: None,
            disk_write_rate: None,
            disk_fill_rate: None,
            ..pulse
        };

        if !visible {
            // While hidden, suppress all unchanged or routine metric ticks;
            // only push immediately when governor refusal / notice state changes.
            if alert_changed
                && (is_refusal_alert || last.is_some_and(|p| !p.alert.admit || p.alert.notice))
            {
                *last = Some(key);
                return EmitAction::Summary(compact);
            }
            return EmitAction::Suppress;
        }

        if *last == Some(key) {
            return EmitAction::Suppress;
        }
        *last = Some(key);
        EmitAction::Summary(compact)
    }
}

static APP_IPC_GATE: OnceLock<HostLoadIpcGate> = OnceLock::new();

/// Process-wide IPC gate for the main app's host-load telemetry stream.
pub fn app_gate() -> &'static HostLoadIpcGate {
    APP_IPC_GATE.get_or_init(HostLoadIpcGate::default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysload::governor::GovernorPulse;
    use crate::sysload::Binding;

    fn calm_pulse() -> HostLoadPulse {
        HostLoadPulse {
            state: SensorState::Fresh,
            pressure: PressureInput::Normal,
            level: Some(Level::Normal),
            age_ms: Some(100),
            enabled: true,
            compressor_thrash: false,
            role: Role::Writer,
            governor: GovernorPulse {
                admit: true,
                shed_background: false,
                shed_reactive: false,
                binding: None,
                refusing_for_s: None,
                notice: false,
                overridden: false,
                largest_foreign: None,
            },
            power: Some(Power::Ac),
            thermal: Some(Thermal::Nominal),
            load_per_core: Some(0.25),
            cpu_pct: Some(25.1),
            gpu_pct: Some(12.2),
            mem_used_bytes: Some(18 << 30),
            mem_total_bytes: Some(36 << 30),
            swap_used_bytes: Some(0),
            thermal_temp_c: Some(54.2),
            disk_free_bytes: Some(180 << 30),
            disk_total_bytes: Some(500 << 30),
            disk_write_rate: Some(0),
            disk_fill_rate: Some(0),
            snapshot_seq: Some(2),
        }
    }

    #[test]
    fn suppresses_unchanged_ticks_when_visible_and_no_detail_subscriber() {
        let gate = HostLoadIpcGate::new(true);
        let p1 = calm_pulse();
        assert!(matches!(gate.decide(p1), EmitAction::Summary(_)));

        // Minor sub-display jitter and advancing snapshot_seq/age_ms stay suppressed.
        let p2 = HostLoadPulse {
            age_ms: Some(2100),
            snapshot_seq: Some(4),
            cpu_pct: Some(25.3),
            swap_used_bytes: Some(512 << 20),
            ..p1
        };
        assert_eq!(gate.decide(p2), EmitAction::Suppress);

        // A displayed CPU% change emits a summary.
        let p3 = HostLoadPulse {
            cpu_pct: Some(28.0),
            ..p2
        };
        assert!(matches!(gate.decide(p3), EmitAction::Summary(_)));
    }

    #[test]
    fn suppresses_routine_ticks_when_hidden_but_pushes_governor_refusal_immediately() {
        let gate = HostLoadIpcGate::new(false);
        let calm = calm_pulse();
        assert_eq!(gate.decide(calm), EmitAction::Suppress);

        let busy_but_admitted = HostLoadPulse {
            cpu_pct: Some(85.0),
            ..calm
        };
        assert_eq!(gate.decide(busy_but_admitted), EmitAction::Suppress);

        // Governor refusal pushes immediately even while hidden.
        let refused = HostLoadPulse {
            pressure: PressureInput::Critical,
            level: Some(Level::Critical),
            governor: GovernorPulse {
                admit: false,
                binding: Some(Binding::MemoryPressure),
                notice: true,
                ..calm.governor
            },
            ..busy_but_admitted
        };
        assert!(matches!(gate.decide(refused), EmitAction::Summary(_)));

        // Repeated identical refusal while hidden stays suppressed.
        let refused_again = HostLoadPulse {
            governor: GovernorPulse {
                refusing_for_s: Some(120),
                ..refused.governor
            },
            ..refused
        };
        assert_eq!(gate.decide(refused_again), EmitAction::Suppress);

        // Recovery back to admitted pushes immediately so hidden bar can clear.
        assert!(matches!(gate.decide(calm), EmitAction::Summary(_)));
    }

    #[test]
    fn streams_full_pulse_only_while_visible_and_detail_subscribed() {
        let gate = HostLoadIpcGate::new(true);
        let p1 = calm_pulse();
        assert!(matches!(gate.decide(p1), EmitAction::Summary(_)));

        assert_eq!(gate.subscribe_detail(), 1);
        assert!(matches!(gate.decide(p1), EmitAction::FullPulse(_)));
        assert!(matches!(gate.decide(p1), EmitAction::FullPulse(_)));

        // Hidden suppresses even with a detail subscriber.
        gate.set_visible(false);
        assert_eq!(gate.decide(p1), EmitAction::Suppress);

        // Unsubscribing returns to push-on-change summary mode when visible.
        gate.set_visible(true);
        assert_eq!(gate.unsubscribe_detail(), 0);
        assert_eq!(gate.decide(p1), EmitAction::Suppress);
    }
}
