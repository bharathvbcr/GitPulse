//! Domain models, configuration, persisted state, and IPC DTOs for the macOS
//! lid-closed Keep Awake subsystem.

use crate::sysload::Thermal;
use serde::{Deserialize, Serialize};

/// Schema version for persisted `session.json` records.
pub const SESSION_SCHEMA_VERSION: u32 = 1;

/// Default sudoers drop-in path on macOS.
pub const SUDOERS_FILE_PATH: &str = "/etc/sudoers.d/waylode-awake";

/// Default bundle IDs frozen when the lid closes.
pub const DEFAULT_FREEZE_LIST: [&str; 3] = [
    "com.tinyspeck.slackmacgap",
    "net.whatsapp.WhatsApp",
    "com.hnc.Discord",
];

/// How an active Keep Awake session decides when to end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AwakeSessionMode {
    /// Fixed duration ending at `expires_at_unix_ms`.
    #[default]
    Timed,
    /// Stays awake while agents/runs are active, subject to `max_cap_secs`
    /// and ending after `idle_grace_secs` of quiet.
    #[serde(rename_all = "camelCase")]
    AutoAgents {
        max_cap_secs: u64,
        idle_grace_secs: u64,
    },
}

/// Capability tier available or active for the Keep Awake session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AwakeTier {
    /// Privileged `pmset -a disablesleep 1` (supports lid-closed sleep prevention).
    LidClosedPmset,
    /// Unprivileged IOKit `IOPMAssertion` fallback (keeps awake while lid is open or docked).
    #[default]
    UnprivilegedAssertion,
}

impl AwakeTier {
    pub const fn supports_lid_closed(self) -> bool {
        matches!(self, Self::LidClosedPmset)
    }
}

/// Physical lid + external display classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LidReading {
    Open,
    ClosedAtDesk,
    Closed,
    ClosedDisplaysUnknown,
}

impl LidReading {
    pub const fn is_closed(self) -> bool {
        !matches!(self, Self::Open)
    }
}

/// Identity of a process frozen (`SIGSTOP`) by the Keep Awake freezer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrozenProcess {
    pub pid: i32,
    pub started_at_us: u64,
    pub boot_session: String,
    pub bundle_id: Option<String>,
}

impl Default for FrozenProcess {
    fn default() -> Self {
        Self {
            pid: 0,
            started_at_us: 0,
            boot_session: String::new(),
            bundle_id: None,
        }
    }
}

/// Prior volume/mute state of a CoreAudio output device muted on lid close.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedAudioOutput {
    pub device_uid: String,
    pub name: String,
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    pub save_id: u64,
}

impl Default for SavedAudioOutput {
    fn default() -> Self {
        Self {
            device_uid: String::new(),
            name: String::new(),
            volume: None,
            muted: None,
            save_id: 0,
        }
    }
}

/// Prior `NSAppSleepDisabled` CFPreferences state recorded before overriding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppNapOverride {
    pub bundle_id: String,
    pub prior_value: Option<bool>,
}

impl Default for AppNapOverride {
    fn default() -> Self {
        Self {
            bundle_id: String::new(),
            prior_value: None,
        }
    }
}

/// Mutable runtime side-effects currently armed by Waylode's Keep Awake session.
///
/// Persisted atomically in `session.json` BEFORE/AFTER hardware mutations so
/// crash recovery and the LaunchAgent backstop know exactly what must be undone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AwakeRuntimeState {
    pub sleep_disabled_by_us: bool,
    pub low_power_set_by_us: bool,
    pub low_power_boot_session: Option<String>,
    pub frozen_processes: Vec<FrozenProcess>,
    pub docker_frozen: bool,
    pub saved_audio_outputs: Vec<SavedAudioOutput>,
    pub saved_display_brightness: Option<f32>,
    pub display_restore_refused: bool,
    pub display_restored_under_low_power: bool,
    pub kept_display_read_lit: bool,
    pub saved_keyboard_brightness: Option<f32>,
    pub keyboard_restore_refused: bool,
    pub app_nap_overrides: Vec<AppNapOverride>,
}

impl AwakeRuntimeState {
    /// True if any OS mutation is still recorded as active and needs cleanup.
    pub fn has_dirty_mutations(&self) -> bool {
        self.sleep_disabled_by_us
            || self.low_power_set_by_us
            || !self.frozen_processes.is_empty()
            || self.docker_frozen
            || !self.saved_audio_outputs.is_empty()
            || self.saved_display_brightness.is_some()
            || self.saved_keyboard_brightness.is_some()
            || !self.app_nap_overrides.is_empty()
    }
}

/// Record of an in-flight or timed-out privileged command (`sudo -n pmset`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnfinishedCommandRecord {
    pub action: String,
    pub command: String,
    pub args: Vec<String>,
    pub pid: u32,
    pub started_at_unix_ms: u64,
    pub boot_session: String,
}

impl Default for UnfinishedCommandRecord {
    fn default() -> Self {
        Self {
            action: String::new(),
            command: String::new(),
            args: Vec::new(),
            pid: 0,
            started_at_unix_ms: 0,
            boot_session: String::new(),
        }
    }
}

/// Persisted Keep Awake session journal (`session.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AwakeSession {
    pub version: u32,
    pub session_id: String,
    pub mode: AwakeSessionMode,
    pub tier: AwakeTier,
    pub started_at_unix_ms: u64,
    pub expires_at_unix_ms: Option<u64>,
    pub boot_session: String,
    pub owner_pid: u32,
    pub owner_started_at_us: u64,
    pub screen_awake: bool,
    pub runtime: AwakeRuntimeState,
    pub unfinished_command: Option<UnfinishedCommandRecord>,
    pub last_updated_unix_ms: u64,
}

impl Default for AwakeSession {
    fn default() -> Self {
        Self {
            version: SESSION_SCHEMA_VERSION,
            session_id: String::new(),
            mode: AwakeSessionMode::Timed,
            tier: AwakeTier::UnprivilegedAssertion,
            started_at_unix_ms: 0,
            expires_at_unix_ms: None,
            boot_session: String::new(),
            owner_pid: 0,
            owner_started_at_us: 0,
            screen_awake: false,
            runtime: AwakeRuntimeState::default(),
            unfinished_command: None,
            last_updated_unix_ms: 0,
        }
    }
}

impl AwakeSession {
    /// Whether this journal carries armed state or an unfinished privileged command
    /// that must be restored before clearing or uninstalling sudoers.
    pub fn is_dirty(&self) -> bool {
        self.runtime.has_dirty_mutations() || self.unfinished_command.is_some()
    }
}

/// Why a Keep Awake session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    Timer,
    User,
    Quit,
    AgentsIdle,
    BatteryFloor,
    BatteryUnreadable,
    ThermalCritical,
    ThermalSeriousSustained,
    Backstop,
    RecoveryUnavailable,
    StartFailed,
}

impl EndReason {
    /// Whether ending for this reason while the lid is closed (`LidReading::Closed`)
    /// should explicitly trigger closed-lid system sleep (`IOPMSleepSystem`) after
    /// restoring `disablesleep 0`.
    pub const fn sleeps_closed_lid(self) -> bool {
        matches!(
            self,
            Self::Timer
                | Self::AgentsIdle
                | Self::BatteryFloor
                | Self::BatteryUnreadable
                | Self::ThermalCritical
                | Self::ThermalSeriousSustained
                | Self::Backstop
        )
    }
}

/// Outcome of ending or recovering a Keep Awake session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EndOutcome {
    Restored,
    #[serde(rename_all = "camelCase")]
    Incomplete {
        agent_armed: bool,
    },
    Locked,
    SessionRetained,
    JournalUnreadable,
    #[serde(rename_all = "camelCase")]
    PrivilegedCommandRunning {
        pid: u32,
    },
}

impl EndOutcome {
    /// Whether app quit may proceed without leaving the machine with unguarded
    /// `disablesleep 1` or unresolved privileged commands.
    pub const fn lets_quit_go(self) -> bool {
        match self {
            Self::Restored => true,
            Self::Incomplete { agent_armed } => agent_armed,
            Self::Locked
            | Self::SessionRetained
            | Self::JournalUnreadable
            | Self::PrivilegedCommandRunning { .. } => false,
        }
    }
}

fn default_duration_secs() -> u64 {
    3600
}
fn default_auto_agents_max_secs() -> u64 {
    14400
}
fn default_auto_agents_grace_secs() -> u64 {
    120
}
fn default_true() -> bool {
    true
}
fn default_freeze_list() -> Vec<String> {
    DEFAULT_FREEZE_LIST
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}
fn default_battery_low_power_floor() -> u8 {
    40
}
fn default_battery_end_floor() -> u8 {
    10
}
fn default_sustained_serious_lid_closed_secs() -> u64 {
    900
}

/// User configuration for Keep Awake (persisted in `tools.json` or `awake/config.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AwakeConfig {
    #[serde(default = "default_duration_secs")]
    pub default_duration_secs: u64,
    #[serde(default)]
    pub auto_agents_enabled: bool,
    #[serde(default = "default_auto_agents_max_secs")]
    pub auto_agents_max_secs: u64,
    #[serde(default = "default_auto_agents_grace_secs")]
    pub auto_agents_grace_secs: u64,
    #[serde(default)]
    pub keep_screen_awake: bool,
    #[serde(default = "default_true")]
    pub darken_display_on_lid_close: bool,
    #[serde(default)]
    pub lock_screen_on_lid_close: bool,
    #[serde(default = "default_true")]
    pub mute_on_lid_close: bool,
    #[serde(default = "default_true")]
    pub low_power_on_lid_close: bool,
    #[serde(default = "default_freeze_list")]
    pub freeze_list: Vec<String>,
    #[serde(default)]
    pub freeze_all_apps: bool,
    #[serde(default)]
    pub agent_list: Vec<String>,
    #[serde(default)]
    pub docker_rule: bool,
    #[serde(default)]
    pub disable_app_nap_for_agents: bool,
    #[serde(default = "default_battery_low_power_floor")]
    pub battery_low_power_floor: u8,
    #[serde(default = "default_battery_end_floor")]
    pub battery_end_floor: u8,
    #[serde(default = "default_true")]
    pub thermal_rules: bool,
    #[serde(default = "default_true")]
    pub thermal_hold_until_nominal: bool,
    #[serde(default = "default_sustained_serious_lid_closed_secs")]
    pub sustained_serious_lid_closed_secs: u64,
    #[serde(default)]
    pub hotspot_enabled: bool,
    #[serde(default)]
    pub hotspot_ssid: String,
    #[serde(default = "default_true")]
    pub show_countdown_in_tray: bool,
}

impl Default for AwakeConfig {
    fn default() -> Self {
        Self {
            default_duration_secs: default_duration_secs(),
            auto_agents_enabled: false,
            auto_agents_max_secs: default_auto_agents_max_secs(),
            auto_agents_grace_secs: default_auto_agents_grace_secs(),
            keep_screen_awake: false,
            darken_display_on_lid_close: true,
            lock_screen_on_lid_close: false,
            mute_on_lid_close: true,
            low_power_on_lid_close: true,
            freeze_list: default_freeze_list(),
            freeze_all_apps: false,
            agent_list: Vec::new(),
            docker_rule: false,
            disable_app_nap_for_agents: false,
            battery_low_power_floor: default_battery_low_power_floor(),
            battery_end_floor: default_battery_end_floor(),
            thermal_rules: true,
            thermal_hold_until_nominal: true,
            sustained_serious_lid_closed_secs: default_sustained_serious_lid_closed_secs(),
            hotspot_enabled: false,
            hotspot_ssid: String::new(),
            show_countdown_in_tray: true,
        }
    }
}

pub const MIN_DURATION_SECS: u64 = 60;
pub const MAX_DURATION_SECS: u64 = 86_400;
pub const MAX_GRACE_SECS: u64 = 3_600;
pub const MIN_SERIOUS_SECS: u64 = 60;
pub const MAX_SERIOUS_SECS: u64 = 7_200;
pub const MAX_APP_LIST_LEN: usize = 256;

impl AwakeConfig {
    /// Validates user-supplied configuration bounds before saving or applying.
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&self.default_duration_secs) {
            return Err(format!(
                "Default duration must be between {MIN_DURATION_SECS} and {MAX_DURATION_SECS} seconds."
            ));
        }
        if !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&self.auto_agents_max_secs) {
            return Err(format!(
                "Auto-agents max duration must be between {MIN_DURATION_SECS} and {MAX_DURATION_SECS} seconds."
            ));
        }
        if self.auto_agents_grace_secs > MAX_GRACE_SECS {
            return Err(format!(
                "Auto-agents idle grace must be at most {MAX_GRACE_SECS} seconds."
            ));
        }
        if self.auto_agents_grace_secs > self.auto_agents_max_secs {
            return Err(
                "Auto-agents idle grace cannot exceed the auto-agents max duration.".into(),
            );
        }
        if !(1..=95).contains(&self.battery_end_floor) {
            return Err("Battery end floor must be between 1% and 95%.".into());
        }
        if !(1..=99).contains(&self.battery_low_power_floor) {
            return Err("Battery Low Power Mode floor must be between 1% and 99%.".into());
        }
        if self.battery_low_power_floor < self.battery_end_floor {
            return Err(
                "Battery Low Power Mode floor must be at least the battery end floor.".into(),
            );
        }
        if !(MIN_SERIOUS_SECS..=MAX_SERIOUS_SECS)
            .contains(&self.sustained_serious_lid_closed_secs)
        {
            return Err(format!(
                "Sustained serious thermal timeout must be between {MIN_SERIOUS_SECS} and {MAX_SERIOUS_SECS} seconds."
            ));
        }
        validate_bundle_list("freeze_list", &self.freeze_list)?;
        validate_bundle_list("agent_list", &self.agent_list)?;
        if self.hotspot_ssid.len() > 64 || self.hotspot_ssid.chars().any(char::is_control) {
            return Err("Hotspot SSID must be at most 64 bytes with no control characters.".into());
        }
        Ok(())
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn validate_bundle_list(field: &str, items: &[String]) -> Result<(), String> {
    if items.len() > MAX_APP_LIST_LEN {
        return Err(format!(
            "{field} may contain at most {MAX_APP_LIST_LEN} entries."
        ));
    }
    for entry in items {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || entry.chars().any(char::is_control) {
            return Err(format!(
                "{field} contains an invalid bundle identifier or process entry."
            ));
        }
    }
    Ok(())
}

// ============================================================================
// IPC DTOs (camelCase JSON contract with TypeScript frontend)
// ============================================================================

/// Audio output device muted by Waylode that is waiting to be reconnected to restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingAudioDevice {
    pub save_id: u64,
    pub device_uid: String,
    pub name: String,
}

/// Information about a running app eligible for the Freeze Apps picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningAppInfo {
    pub bundle_id: String,
    pub name: String,
    pub pid: i32,
    pub protected: bool,
    pub in_freeze_list: bool,
}

/// Information about a running Chromium-based browser with occlusion throttling disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThrottledBrowserInfo {
    pub bundle_id: String,
    pub name: String,
    pub pid: i32,
    pub flags: Vec<String>,
    pub started_at_us: u64,
}

/// Sudoers and LaunchAgent backstop setup state + auditable shell commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SudoersSetupInfo {
    pub supported: bool,
    pub installed: bool,
    pub username: String,
    pub sudoers_path: String,
    pub install_command: String,
    pub uninstall_command: String,
    pub uninstall_blocked_reason: Option<String>,
    pub probe_error: Option<String>,
    pub backstop_installed: bool,
    pub backstop_current: bool,
    pub foreign_sleep_disabled: bool,
}

impl Default for SudoersSetupInfo {
    fn default() -> Self {
        Self {
            supported: cfg!(target_os = "macos"),
            installed: false,
            username: String::new(),
            sudoers_path: SUDOERS_FILE_PATH.to_string(),
            install_command: String::new(),
            uninstall_command: String::new(),
            uninstall_blocked_reason: None,
            probe_error: None,
            backstop_installed: false,
            backstop_current: false,
            foreign_sleep_disabled: false,
        }
    }
}

/// Compact Keep Awake status carried inside `MenuState` for the tray/status popover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwakeSummary {
    pub supported: bool,
    pub active: bool,
    pub tier: AwakeTier,
    pub mode: Option<AwakeSessionMode>,
    pub remaining_secs: Option<u64>,
    pub expires_at_unix_ms: Option<u64>,
    pub screen_awake: bool,
    pub lid_closed_armed: bool,
    pub battery_pct: Option<u8>,
    pub thermal_state: Option<Thermal>,
    pub warning: Option<String>,
    pub tray_countdown: Option<String>,
}

impl Default for AwakeSummary {
    fn default() -> Self {
        Self {
            supported: cfg!(target_os = "macos"),
            active: false,
            tier: AwakeTier::UnprivilegedAssertion,
            mode: None,
            remaining_secs: None,
            expires_at_unix_ms: None,
            screen_awake: false,
            lid_closed_armed: false,
            battery_pct: None,
            thermal_state: None,
            warning: None,
            tray_countdown: None,
        }
    }
}

/// Full Keep Awake state returned by `cmd_awake_status` and emitted to Settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwakeSnapshot {
    pub supported: bool,
    pub active: bool,
    pub tier: AwakeTier,
    pub session_id: Option<String>,
    pub mode: Option<AwakeSessionMode>,
    pub started_at_unix_ms: Option<u64>,
    pub expires_at_unix_ms: Option<u64>,
    pub remaining_secs: Option<u64>,
    pub screen_awake: bool,
    pub lid_state: Option<LidReading>,
    pub battery_pct: Option<u8>,
    pub battery_charging: Option<bool>,
    pub battery_present: Option<bool>,
    pub instant_watts: Option<f64>,
    pub thermal_state: Option<Thermal>,
    pub low_power_mode: Option<bool>,
    pub sleep_disabled: Option<bool>,
    pub foreign_sleep_disabled: bool,
    pub display_darkened: bool,
    pub display_restore_refused: bool,
    pub keyboard_restore_refused: bool,
    pub frozen_count: usize,
    pub docker_frozen: bool,
    pub waiting_audio_devices: Vec<WaitingAudioDevice>,
    pub throttled_browsers: Vec<ThrottledBrowserInfo>,
    pub sudoers: SudoersSetupInfo,
    pub backstop_armed: bool,
    pub hotspot_active: bool,
    pub hotspot_last_error: Option<String>,
    pub last_end_reason: Option<EndReason>,
    pub last_end_outcome: Option<EndOutcome>,
    pub last_error: Option<String>,
    pub warnings: Vec<String>,
}

impl Default for AwakeSnapshot {
    fn default() -> Self {
        Self {
            supported: cfg!(target_os = "macos"),
            active: false,
            tier: AwakeTier::UnprivilegedAssertion,
            session_id: None,
            mode: None,
            started_at_unix_ms: None,
            expires_at_unix_ms: None,
            remaining_secs: None,
            screen_awake: false,
            lid_state: None,
            battery_pct: None,
            battery_charging: None,
            battery_present: None,
            instant_watts: None,
            thermal_state: None,
            low_power_mode: None,
            sleep_disabled: None,
            foreign_sleep_disabled: false,
            display_darkened: false,
            display_restore_refused: false,
            keyboard_restore_refused: false,
            frozen_count: 0,
            docker_frozen: false,
            waiting_audio_devices: Vec::new(),
            throttled_browsers: Vec::new(),
            sudoers: SudoersSetupInfo::default(),
            backstop_armed: false,
            hotspot_active: false,
            hotspot_last_error: None,
            last_end_reason: None,
            last_end_outcome: None,
            last_error: None,
            warnings: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_spec_and_validates() {
        let cfg = AwakeConfig::default();
        assert_eq!(cfg.default_duration_secs, 3600);
        assert!(!cfg.auto_agents_enabled);
        assert_eq!(cfg.auto_agents_max_secs, 14400);
        assert_eq!(cfg.auto_agents_grace_secs, 120);
        assert!(!cfg.keep_screen_awake);
        assert!(cfg.darken_display_on_lid_close);
        assert!(!cfg.lock_screen_on_lid_close);
        assert!(cfg.mute_on_lid_close);
        assert!(cfg.low_power_on_lid_close);
        assert_eq!(
            cfg.freeze_list,
            vec![
                "com.tinyspeck.slackmacgap",
                "net.whatsapp.WhatsApp",
                "com.hnc.Discord"
            ]
        );
        assert!(!cfg.freeze_all_apps);
        assert!(cfg.agent_list.is_empty());
        assert!(!cfg.docker_rule);
        assert!(!cfg.disable_app_nap_for_agents);
        assert_eq!(cfg.battery_low_power_floor, 40);
        assert_eq!(cfg.battery_end_floor, 10);
        assert!(cfg.thermal_rules);
        assert!(cfg.thermal_hold_until_nominal);
        assert_eq!(cfg.sustained_serious_lid_closed_secs, 900);
        assert!(!cfg.hotspot_enabled);
        assert!(cfg.hotspot_ssid.is_empty());
        assert!(cfg.show_countdown_in_tray);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn config_partial_json_uses_defaults_and_validates_bounds() {
        let parsed: AwakeConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, AwakeConfig::default());

        let mut bad = AwakeConfig::default();
        bad.battery_low_power_floor = 5;
        bad.battery_end_floor = 10;
        assert!(bad.validate().is_err());

        let mut bad_duration = AwakeConfig::default();
        bad_duration.default_duration_secs = 10;
        assert!(bad_duration.validate().is_err());

        let mut bad_ssid = AwakeConfig::default();
        bad_ssid.hotspot_ssid = "bad\nssid".to_string();
        assert!(bad_ssid.validate().is_err());
    }

    #[test]
    fn end_reason_and_outcome_predicates_match_safety_contract() {
        assert!(EndReason::Timer.sleeps_closed_lid());
        assert!(EndReason::AgentsIdle.sleeps_closed_lid());
        assert!(EndReason::BatteryFloor.sleeps_closed_lid());
        assert!(EndReason::BatteryUnreadable.sleeps_closed_lid());
        assert!(EndReason::ThermalCritical.sleeps_closed_lid());
        assert!(EndReason::ThermalSeriousSustained.sleeps_closed_lid());
        assert!(EndReason::Backstop.sleeps_closed_lid());

        assert!(!EndReason::User.sleeps_closed_lid());
        assert!(!EndReason::Quit.sleeps_closed_lid());
        assert!(!EndReason::RecoveryUnavailable.sleeps_closed_lid());
        assert!(!EndReason::StartFailed.sleeps_closed_lid());

        assert!(EndOutcome::Restored.lets_quit_go());
        assert!(EndOutcome::Incomplete { agent_armed: true }.lets_quit_go());
        assert!(!EndOutcome::Incomplete { agent_armed: false }.lets_quit_go());
        assert!(!EndOutcome::Locked.lets_quit_go());
        assert!(!EndOutcome::SessionRetained.lets_quit_go());
        assert!(!EndOutcome::JournalUnreadable.lets_quit_go());
        assert!(!EndOutcome::PrivilegedCommandRunning { pid: 42 }.lets_quit_go());
    }

    #[test]
    fn ipc_dtos_serialize_with_camel_case_keys() {
        let snap = AwakeSnapshot {
            supported: true,
            active: true,
            tier: AwakeTier::LidClosedPmset,
            mode: Some(AwakeSessionMode::AutoAgents {
                max_cap_secs: 14400,
                idle_grace_secs: 120,
            }),
            lid_state: Some(LidReading::ClosedAtDesk),
            waiting_audio_devices: vec![WaitingAudioDevice {
                save_id: 7,
                device_uid: "BuiltInSpeakerDevice".into(),
                name: "MacBook Pro Speakers".into(),
            }],
            ..AwakeSnapshot::default()
        };
        let v = serde_json::to_value(&snap).unwrap();
        assert!(v.get("sessionId").is_some());
        assert!(v.get("waitingAudioDevices").is_some());
        assert_eq!(v["tier"], "lidClosedPmset");
        assert_eq!(v["lidState"], "closedAtDesk");
        assert_eq!(v["mode"]["kind"], "autoAgents");
        assert_eq!(v["mode"]["maxCapSecs"], 14400);
        assert_eq!(v["waitingAudioDevices"][0]["saveId"], 7);
    }
}
