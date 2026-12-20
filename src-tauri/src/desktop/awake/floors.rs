// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pure battery & thermal safety floor evaluator with Low Power Mode priority
//! (`Thermal > Battery > Lid`) and hold-until-Nominal thermal hysteresis.

use super::model::{AwakeConfig, EndReason, LidReading};
use crate::sysload::{Power, Reading, Thermal};
use std::time::{Duration, Instant};

/// Reason Low Power Mode is currently requested by Keep Awake, ordered by priority:
/// `Thermal > Battery > Lid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LpmCause {
    Lid,
    Battery,
    Thermal,
}

/// Snapshot of host readings fed to [`FloorRules::evaluate`].
#[derive(Debug, Clone, Copy)]
pub struct FloorInput {
    pub now: Instant,
    pub lid: LidReading,
    pub power: Reading<Power>,
    pub battery_present: Reading<bool>,
    pub battery_pct: Reading<u8>,
    pub battery_charging: Reading<bool>,
    pub thermal: Reading<Thermal>,
}

/// Decision produced by one evaluation tick of [`FloorRules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloorDecision {
    pub end_reason: Option<EndReason>,
    pub desired_lpm: Option<LpmCause>,
    pub unreadable_battery_streak: u8,
    pub serious_lid_closed_elapsed_secs: u64,
    pub thermal_lpm_held: bool,
}

/// Stateful floor evaluator tracking 2-miss unreadable battery streaks,
/// sustained thermal `Serious` while lid closed, and `Thermal` LPM hysteresis.
#[derive(Debug, Default, Clone)]
pub struct FloorRules {
    unreadable_battery_streak: u8,
    serious_lid_closed_since: Option<Instant>,
    thermal_lpm_held: bool,
}

impl FloorRules {
    pub fn reset(&mut self) {
        self.unreadable_battery_streak = 0;
        self.serious_lid_closed_since = None;
        self.thermal_lpm_held = false;
    }

    pub fn evaluate(&mut self, input: FloorInput, config: &AwakeConfig) -> FloorDecision {
        // 1. Battery end floor & 2-miss unreadable fail-closed (skipped on desktops
        //    where `battery_present == Reading::Value(false)`).
        let on_battery_power = !matches!(input.power, Reading::Value(Power::Ac))
            && !matches!(input.battery_charging, Reading::Value(true));

        let mut battery_end = None;
        let mut battery_wants_lpm = false;

        if input.battery_present == Reading::Value(false) {
            self.unreadable_battery_streak = 0;
        } else {
            match input.battery_pct {
                Reading::Value(pct) => {
                    self.unreadable_battery_streak = 0;
                    if on_battery_power {
                        if pct <= config.battery_end_floor {
                            battery_end = Some(EndReason::BatteryFloor);
                        }
                        if pct <= config.battery_low_power_floor {
                            battery_wants_lpm = true;
                        }
                    }
                }
                Reading::Unavailable(_) => {
                    self.unreadable_battery_streak =
                        self.unreadable_battery_streak.saturating_add(1);
                    if self.unreadable_battery_streak >= 2 {
                        battery_end = Some(EndReason::BatteryUnreadable);
                    }
                }
            }
        }

        // 2. Thermal rules & hold-until-Nominal hysteresis.
        let mut thermal_end = None;
        let mut thermal_wants_lpm = false;
        let mut serious_elapsed_secs = 0u64;

        if config.thermal_rules {
            match input.thermal {
                Reading::Value(Thermal::Critical) => {
                    self.thermal_lpm_held = true;
                    thermal_wants_lpm = true;
                    thermal_end = Some(EndReason::ThermalCritical);
                }
                Reading::Value(Thermal::Serious) => {
                    self.thermal_lpm_held = true;
                    thermal_wants_lpm = true;
                    if input.lid.is_closed() {
                        let since = *self.serious_lid_closed_since.get_or_insert(input.now);
                        let elapsed = input.now.saturating_duration_since(since);
                        serious_elapsed_secs = elapsed.as_secs();
                        if elapsed >= Duration::from_secs(config.sustained_serious_lid_closed_secs)
                        {
                            thermal_end = Some(EndReason::ThermalSeriousSustained);
                        }
                    } else {
                        self.serious_lid_closed_since = None;
                    }
                }
                Reading::Value(Thermal::Fair) => {
                    self.serious_lid_closed_since = None;
                    if config.thermal_hold_until_nominal && self.thermal_lpm_held {
                        thermal_wants_lpm = true;
                    } else {
                        self.thermal_lpm_held = false;
                    }
                }
                Reading::Value(Thermal::Nominal) => {
                    self.serious_lid_closed_since = None;
                    self.thermal_lpm_held = false;
                }
                Reading::Unavailable(_) => {
                    // Preserve any active hold rather than silently clearing on a miss.
                    if config.thermal_hold_until_nominal && self.thermal_lpm_held {
                        thermal_wants_lpm = true;
                    }
                }
            }
        } else {
            self.serious_lid_closed_since = None;
            self.thermal_lpm_held = false;
        }

        // 3. LPM priority: Thermal > Battery > Lid.
        let lid_wants_lpm = config.low_power_on_lid_close && input.lid.is_closed();
        let desired_lpm = if thermal_wants_lpm {
            Some(LpmCause::Thermal)
        } else if battery_wants_lpm {
            Some(LpmCause::Battery)
        } else if lid_wants_lpm {
            Some(LpmCause::Lid)
        } else {
            None
        };

        // End priority: thermal critical/sustained or battery floor/unreadable.
        let end_reason = thermal_end.or(battery_end);

        FloorDecision {
            end_reason,
            desired_lpm,
            unreadable_battery_streak: self.unreadable_battery_streak,
            serious_lid_closed_elapsed_secs: serious_elapsed_secs,
            thermal_lpm_held: self.thermal_lpm_held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysload::Why;

    fn base_input(now: Instant) -> FloorInput {
        FloorInput {
            now,
            lid: LidReading::Open,
            power: Reading::Value(Power::Battery),
            battery_present: Reading::Value(true),
            battery_pct: Reading::Value(80),
            battery_charging: Reading::Value(false),
            thermal: Reading::Value(Thermal::Nominal),
        }
    }

    #[test]
    fn battery_end_floor_and_two_miss_unreadable_fail_closed() {
        let t0 = Instant::now();
        let cfg = AwakeConfig::default();
        let mut rules = FloorRules::default();

        // Single unreadable sample does not end yet.
        let miss1 = FloorInput {
            battery_pct: Reading::Unavailable(Why::Unreadable),
            ..base_input(t0)
        };
        let d1 = rules.evaluate(miss1, &cfg);
        assert_eq!(d1.end_reason, None);
        assert_eq!(d1.unreadable_battery_streak, 1);

        // Recovery resets streak.
        let ok = rules.evaluate(base_input(t0 + Duration::from_secs(2)), &cfg);
        assert_eq!(ok.end_reason, None);
        assert_eq!(ok.unreadable_battery_streak, 0);

        // Two consecutive misses -> BatteryUnreadable.
        rules.evaluate(
            FloorInput {
                battery_pct: Reading::Unavailable(Why::Failed),
                ..base_input(t0 + Duration::from_secs(4))
            },
            &cfg,
        );
        let d2 = rules.evaluate(
            FloorInput {
                battery_pct: Reading::Unavailable(Why::Failed),
                ..base_input(t0 + Duration::from_secs(6))
            },
            &cfg,
        );
        assert_eq!(d2.end_reason, Some(EndReason::BatteryUnreadable));

        // Desktop with no battery never triggers BatteryUnreadable.
        let mut desktop_rules = FloorRules::default();
        for i in 0..4 {
            let d = desktop_rules.evaluate(
                FloorInput {
                    battery_present: Reading::Value(false),
                    battery_pct: Reading::Unavailable(Why::Unsupported),
                    ..base_input(t0 + Duration::from_secs(i * 2))
                },
                &cfg,
            );
            assert_eq!(d.end_reason, None);
        }

        // Battery at or below end floor on battery -> BatteryFloor.
        let mut bat_rules = FloorRules::default();
        let low = bat_rules.evaluate(
            FloorInput {
                battery_pct: Reading::Value(10),
                ..base_input(t0)
            },
            &cfg,
        );
        assert_eq!(low.end_reason, Some(EndReason::BatteryFloor));

        // Same 10% while plugged in / charging -> does NOT end.
        let on_ac = bat_rules.evaluate(
            FloorInput {
                power: Reading::Value(Power::Ac),
                battery_charging: Reading::Value(true),
                battery_pct: Reading::Value(10),
                ..base_input(t0 + Duration::from_secs(2))
            },
            &cfg,
        );
        assert_eq!(on_ac.end_reason, None);
    }

    #[test]
    fn thermal_critical_and_sustained_serious_lid_closed_escalate() {
        let t0 = Instant::now();
        let cfg = AwakeConfig::default(); // sustained_serious_lid_closed_secs = 900
        let mut rules = FloorRules::default();

        // Critical ends immediately.
        let crit = rules.evaluate(
            FloorInput {
                thermal: Reading::Value(Thermal::Critical),
                ..base_input(t0)
            },
            &cfg,
        );
        assert_eq!(crit.end_reason, Some(EndReason::ThermalCritical));
        assert_eq!(crit.desired_lpm, Some(LpmCause::Thermal));

        // Serious while lid is open does NOT trigger sustained lid-closed end.
        let mut rules2 = FloorRules::default();
        let open_s = rules2.evaluate(
            FloorInput {
                lid: LidReading::Open,
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0)
            },
            &cfg,
        );
        assert_eq!(open_s.end_reason, None);
        let open_later = rules2.evaluate(
            FloorInput {
                lid: LidReading::Open,
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0 + Duration::from_secs(1200))
            },
            &cfg,
        );
        assert_eq!(open_later.end_reason, None);

        // Serious while lid is closed escalates after >= 900s.
        let d_start = rules2.evaluate(
            FloorInput {
                lid: LidReading::Closed,
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0 + Duration::from_secs(1202))
            },
            &cfg,
        );
        assert_eq!(d_start.end_reason, None);
        let d_before = rules2.evaluate(
            FloorInput {
                lid: LidReading::Closed,
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0 + Duration::from_secs(1202 + 899))
            },
            &cfg,
        );
        assert_eq!(d_before.end_reason, None);
        let d_hit = rules2.evaluate(
            FloorInput {
                lid: LidReading::Closed,
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0 + Duration::from_secs(1202 + 900))
            },
            &cfg,
        );
        assert_eq!(d_hit.end_reason, Some(EndReason::ThermalSeriousSustained));
    }

    #[test]
    fn lpm_priority_is_thermal_over_battery_over_lid_with_hold_until_nominal() {
        let t0 = Instant::now();
        let cfg = AwakeConfig::default();
        let mut rules = FloorRules::default();

        // All 3 triggers active -> Thermal wins.
        let d1 = rules.evaluate(
            FloorInput {
                lid: LidReading::Closed,
                battery_pct: Reading::Value(30),
                thermal: Reading::Value(Thermal::Serious),
                ..base_input(t0)
            },
            &cfg,
        );
        assert_eq!(d1.desired_lpm, Some(LpmCause::Thermal));
        assert!(d1.thermal_lpm_held);

        // Lid opens & thermal drops to Fair -> Thermal STILL holds until Nominal!
        let d2 = rules.evaluate(
            FloorInput {
                lid: LidReading::Open,
                battery_pct: Reading::Value(30),
                thermal: Reading::Value(Thermal::Fair),
                ..base_input(t0 + Duration::from_secs(5))
            },
            &cfg,
        );
        assert_eq!(d2.desired_lpm, Some(LpmCause::Thermal));
        assert!(d2.thermal_lpm_held);

        // Thermal reaches Nominal -> Battery (30% <= 40%) takes over.
        let d3 = rules.evaluate(
            FloorInput {
                lid: LidReading::Open,
                battery_pct: Reading::Value(30),
                thermal: Reading::Value(Thermal::Nominal),
                ..base_input(t0 + Duration::from_secs(10))
            },
            &cfg,
        );
        assert_eq!(d3.desired_lpm, Some(LpmCause::Battery));
        assert!(!d3.thermal_lpm_held);

        // Plugged in (Battery no longer wants LPM), lid closed -> Lid takes over.
        let d4 = rules.evaluate(
            FloorInput {
                lid: LidReading::ClosedAtDesk,
                power: Reading::Value(Power::Ac),
                battery_charging: Reading::Value(true),
                battery_pct: Reading::Value(30),
                thermal: Reading::Value(Thermal::Nominal),
                ..base_input(t0 + Duration::from_secs(15))
            },
            &cfg,
        );
        assert_eq!(d4.desired_lpm, Some(LpmCause::Lid));

        // Lid opens -> LPM clears.
        let d5 = rules.evaluate(
            FloorInput {
                lid: LidReading::Open,
                power: Reading::Value(Power::Ac),
                battery_charging: Reading::Value(true),
                battery_pct: Reading::Value(30),
                thermal: Reading::Value(Thermal::Nominal),
                ..base_input(t0 + Duration::from_secs(20))
            },
            &cfg,
        );
        assert_eq!(d5.desired_lpm, None);
    }
}
