//! macOS `IOPMAssertion` idle-sleep guard for the fleet Cooldown Queue.
//!
//! Acquires an unprivileged `PreventUserIdleSystemSleep` assertion only while:
//! 1. The user has enabled sleep guard (`policy.sleep_guard_enabled == true`),
//! 2. At least one cooldown timer is actively queued (`active_timers > 0`), and
//! 3. The host is not running on battery below [`BATTERY_FLOOR_PCT`] (20%).
//!
//! Releases immediately when any of those conditions ceases to hold or on `Drop`.

use serde::{Deserialize, Serialize};

/// Battery percentage below which the sleep guard automatically releases its
/// assertion while on battery power.
pub const BATTERY_FLOOR_PCT: u8 = 20;

/// Default assertion timeout in seconds (refreshed while timers remain active).
const ASSERTION_TIMEOUT_SECS: u64 = 3600;

/// Human-readable assertion reason reported to macOS `pmset -g assertions`.
const ASSERTION_REASON: &str = "Waylode Cooldown Queue waiting for rate-limit reset";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PowerReading {
    pub on_battery: bool,
    pub battery_pct: Option<u8>,
}

/// Snapshot of the cooldown sleep guard exposed to the frontend drawer and status bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepGuardStatus {
    pub enabled: bool,
    pub active: bool,
    pub supported: bool,
    pub battery_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<u8>,
    pub reason: String,
}

impl Default for SleepGuardStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            active: false,
            supported: cfg!(target_os = "macos"),
            battery_paused: false,
            battery_pct: None,
            reason: "System sleep allowed".to_owned(),
        }
    }
}

/// Low-level OS power-assertion seam (injectable in unit tests).
pub trait SleepAssertionBackend: Send {
    fn supported(&self) -> bool;
    fn acquire(&mut self, reason: &str) -> Result<u32, String>;
    fn release(&mut self, assertion_id: u32) -> Result<(), String>;
}

/// Battery probe seam (injectable in unit tests).
pub trait BatteryProbe: Send {
    fn sample(&self) -> PowerReading;
}

/// Production battery probe backed by `crate::sysload` when available.
#[derive(Debug, Default)]
pub struct SystemBatteryProbe;

impl BatteryProbe for SystemBatteryProbe {
    fn sample(&self) -> PowerReading {
        #[cfg(target_os = "macos")]
        {
            let sample = crate::sysload::probe::sample();
            let on_battery = matches!(
                sample.power,
                crate::sysload::Reading::Value(crate::sysload::Power::Battery)
            ) && !matches!(
                sample.battery_charging,
                crate::sysload::Reading::Value(true)
            );
            let battery_pct = match sample.battery_pct {
                crate::sysload::Reading::Value(pct) => Some(pct),
                crate::sysload::Reading::Unavailable(_) => None,
            };
            PowerReading {
                on_battery,
                battery_pct,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            PowerReading::default()
        }
    }
}

/// Live macOS `IOPMAssertion` backend reusing `desktop::awake::sleep_guard::MacAssertionBackend`.
#[cfg(all(target_os = "macos", feature = "gui"))]
#[derive(Debug, Default)]
pub struct PlatformSleepBackend {
    inner: crate::desktop::awake::sleep_guard::MacAssertionBackend,
}

#[cfg(all(target_os = "macos", feature = "gui"))]
impl PlatformSleepBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(all(target_os = "macos", feature = "gui"))]
impl SleepAssertionBackend for PlatformSleepBackend {
    fn supported(&self) -> bool {
        true
    }

    fn acquire(&mut self, reason: &str) -> Result<u32, String> {
        use crate::desktop::awake::sleep_guard::{AssertionBackend, ScreenAssertionKind};
        self.inner.create(
            ScreenAssertionKind::SystemSleep,
            reason,
            ASSERTION_TIMEOUT_SECS,
        )
    }

    fn release(&mut self, assertion_id: u32) -> Result<(), String> {
        use crate::desktop::awake::sleep_guard::AssertionBackend;
        self.inner.release(assertion_id)
    }
}

/// No-op backend for non-macOS targets and headless builds.
#[cfg(not(all(target_os = "macos", feature = "gui")))]
#[derive(Debug, Default)]
pub struct PlatformSleepBackend;

#[cfg(not(all(target_os = "macos", feature = "gui")))]
impl PlatformSleepBackend {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(all(target_os = "macos", feature = "gui")))]
impl SleepAssertionBackend for PlatformSleepBackend {
    fn supported(&self) -> bool {
        false
    }

    fn acquire(&mut self, _reason: &str) -> Result<u32, String> {
        let _ = ASSERTION_TIMEOUT_SECS;
        Err("macOS IOPMAssertion sleep guard is unavailable on this platform".to_owned())
    }

    fn release(&mut self, _assertion_id: u32) -> Result<(), String> {
        Ok(())
    }
}

/// Stateful controller that reconciles the OS idle-sleep assertion against
/// user preference, active timer count, and battery floor.
pub struct CooldownSleepGuard<
    B: SleepAssertionBackend = PlatformSleepBackend,
    P: BatteryProbe = SystemBatteryProbe,
> {
    backend: B,
    battery: P,
    assertion_id: Option<u32>,
    status: SleepGuardStatus,
}

impl CooldownSleepGuard<PlatformSleepBackend, SystemBatteryProbe> {
    pub fn live() -> Self {
        Self::new(PlatformSleepBackend::new(), SystemBatteryProbe)
    }
}

impl<B: SleepAssertionBackend, P: BatteryProbe> CooldownSleepGuard<B, P> {
    pub fn new(backend: B, battery: P) -> Self {
        let supported = backend.supported();
        Self {
            backend,
            battery,
            assertion_id: None,
            status: SleepGuardStatus {
                enabled: true,
                active: false,
                supported,
                battery_paused: false,
                battery_pct: None,
                reason: "System sleep allowed".to_owned(),
            },
        }
    }

    pub fn status(&self) -> SleepGuardStatus {
        self.status.clone()
    }

    fn release_if_held(&mut self) {
        if let Some(id) = self.assertion_id.take() {
            let _ = self.backend.release(id);
        }
    }

    /// Reconciles the OS idle-sleep assertion with current policy and queue state.
    pub fn reconcile(&mut self, enabled: bool, active_timers: usize) -> SleepGuardStatus {
        let supported = self.backend.supported();
        let power = self.battery.sample();

        if !enabled {
            self.release_if_held();
            self.status = SleepGuardStatus {
                enabled: false,
                active: false,
                supported,
                battery_paused: false,
                battery_pct: power.battery_pct,
                reason: "System sleep allowed".to_owned(),
            };
            return self.status.clone();
        }

        if active_timers == 0 {
            self.release_if_held();
            self.status = SleepGuardStatus {
                enabled: true,
                active: false,
                supported,
                battery_paused: false,
                battery_pct: power.battery_pct,
                reason: "System sleep allowed (queue empty)".to_owned(),
            };
            return self.status.clone();
        }

        if power.on_battery {
            if let Some(pct) = power.battery_pct {
                if pct < BATTERY_FLOOR_PCT {
                    self.release_if_held();
                    self.status = SleepGuardStatus {
                        enabled: true,
                        active: false,
                        supported,
                        battery_paused: true,
                        battery_pct: Some(pct),
                        reason: format!(
                            "Sleep guard paused: battery at {pct}% (< {BATTERY_FLOOR_PCT}%)"
                        ),
                    };
                    return self.status.clone();
                }
            }
        }

        if !supported {
            self.release_if_held();
            self.status = SleepGuardStatus {
                enabled: true,
                active: false,
                supported: false,
                battery_paused: false,
                battery_pct: power.battery_pct,
                reason: "Idle sleep guard requires macOS".to_owned(),
            };
            return self.status.clone();
        }

        if self.assertion_id.is_none() {
            match self.backend.acquire(ASSERTION_REASON) {
                Ok(id) => {
                    self.assertion_id = Some(id);
                }
                Err(err) => {
                    self.status = SleepGuardStatus {
                        enabled: true,
                        active: false,
                        supported: true,
                        battery_paused: false,
                        battery_pct: power.battery_pct,
                        reason: format!("Could not acquire sleep assertion: {err}"),
                    };
                    return self.status.clone();
                }
            }
        }

        self.status = SleepGuardStatus {
            enabled: true,
            active: true,
            supported: true,
            battery_paused: false,
            battery_pct: power.battery_pct,
            reason: "Idle sleep prevented".to_owned(),
        };
        self.status.clone()
    }
}

impl<B: SleepAssertionBackend, P: BatteryProbe> Drop for CooldownSleepGuard<B, P> {
    fn drop(&mut self) {
        self.release_if_held();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct FakeBackend {
        supported: bool,
        next_id: u32,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBackend {
        fn new(supported: bool) -> Self {
            Self {
                supported,
                next_id: 1,
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl SleepAssertionBackend for FakeBackend {
        fn supported(&self) -> bool {
            self.supported
        }

        fn acquire(&mut self, _reason: &str) -> Result<u32, String> {
            let id = self.next_id;
            self.next_id += 1;
            self.events.lock().unwrap().push(format!("acquire:{id}"));
            Ok(id)
        }

        fn release(&mut self, assertion_id: u32) -> Result<(), String> {
            self.events
                .lock()
                .unwrap()
                .push(format!("release:{assertion_id}"));
            Ok(())
        }
    }

    #[derive(Clone)]
    struct FakeBattery(Arc<Mutex<PowerReading>>);

    impl FakeBattery {
        fn new(on_battery: bool, battery_pct: Option<u8>) -> Self {
            Self(Arc::new(Mutex::new(PowerReading {
                on_battery,
                battery_pct,
            })))
        }

        fn set(&self, on_battery: bool, battery_pct: Option<u8>) {
            *self.0.lock().unwrap() = PowerReading {
                on_battery,
                battery_pct,
            };
        }
    }

    impl BatteryProbe for FakeBattery {
        fn sample(&self) -> PowerReading {
            *self.0.lock().unwrap()
        }
    }

    #[test]
    fn acquires_when_enabled_with_timers_and_releases_on_empty_battery_or_disable() {
        let backend = FakeBackend::new(true);
        let events = Arc::clone(&backend.events);
        let battery = FakeBattery::new(false, Some(85));
        let mut guard = CooldownSleepGuard::new(backend, battery.clone());

        // Queue empty -> no assertion acquired.
        let s0 = guard.reconcile(true, 0);
        assert!(!s0.active);
        assert!(events.lock().unwrap().is_empty());

        // Active timer -> acquires assertion #1.
        let s1 = guard.reconcile(true, 2);
        assert!(s1.active);
        assert_eq!(s1.reason, "Idle sleep prevented");
        assert_eq!(*events.lock().unwrap(), vec!["acquire:1"]);

        // Reconciling again while active does not double-acquire.
        let s2 = guard.reconcile(true, 3);
        assert!(s2.active);
        assert_eq!(*events.lock().unwrap(), vec!["acquire:1"]);

        // Battery drops below 20% on battery power -> releases immediately.
        battery.set(true, Some(19));
        let s3 = guard.reconcile(true, 3);
        assert!(!s3.active);
        assert!(s3.battery_paused);
        assert_eq!(*events.lock().unwrap(), vec!["acquire:1", "release:1"]);

        // Plugging back in re-acquires assertion #2.
        battery.set(false, Some(19));
        let s4 = guard.reconcile(true, 1);
        assert!(s4.active);
        assert!(!s4.battery_paused);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["acquire:1", "release:1", "acquire:2"]
        );

        // User disables sleep guard -> releases immediately.
        let s5 = guard.reconcile(false, 1);
        assert!(!s5.active);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["acquire:1", "release:1", "acquire:2", "release:2"]
        );

        // Re-enable then drain queue -> acquires #3 and releases #3 when empty.
        let s6 = guard.reconcile(true, 1);
        assert!(s6.active);
        let s7 = guard.reconcile(true, 0);
        assert!(!s7.active);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "acquire:1",
                "release:1",
                "acquire:2",
                "release:2",
                "acquire:3",
                "release:3"
            ]
        );
    }

    #[test]
    fn drop_releases_held_assertion() {
        let backend = FakeBackend::new(true);
        let events = Arc::clone(&backend.events);
        {
            let mut guard = CooldownSleepGuard::new(backend, FakeBattery::new(false, None));
            assert!(guard.reconcile(true, 1).active);
        }
        assert_eq!(*events.lock().unwrap(), vec!["acquire:1", "release:1"]);
    }
}
