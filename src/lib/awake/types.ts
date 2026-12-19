// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * TypeScript wire contracts and defaults for macOS lid-closed Keep Awake
 * (`src-tauri/src/desktop/awake/model.rs` and `Thermal` in `sysload/sensor.rs`).
 */

/** Mirrors `sysload::Thermal` (`#[serde(rename_all = "snake_case")]`). */
export type Thermal = "nominal" | "fair" | "serious" | "critical";

/** Mirrors `AwakeSessionMode` (`#[serde(tag = "kind", rename_all = "camelCase")]`). */
export type AwakeSessionMode =
  | { kind: "timed" }
  | { kind: "autoAgents"; maxCapSecs: number; idleGraceSecs: number };

/** Mirrors `AwakeTier` (`#[serde(rename_all = "camelCase")]`). */
export type AwakeTier = "lidClosedPmset" | "unprivilegedAssertion";

/** Mirrors `LidReading` (`#[serde(rename_all = "camelCase")]`). */
export type LidReading = "open" | "closedAtDesk" | "closed" | "closedDisplaysUnknown";

/** Mirrors `EndReason` (`#[serde(rename_all = "camelCase")]`). */
export type EndReason =
  | "timer"
  | "user"
  | "quit"
  | "agentsIdle"
  | "batteryFloor"
  | "batteryUnreadable"
  | "thermalCritical"
  | "thermalSeriousSustained"
  | "backstop"
  | "recoveryUnavailable"
  | "startFailed";

/** Mirrors `EndOutcome` (`#[serde(tag = "kind", rename_all = "camelCase")]`). */
export type EndOutcome =
  | { kind: "restored" }
  | { kind: "incomplete"; agentArmed: boolean }
  | { kind: "locked" }
  | { kind: "sessionRetained" }
  | { kind: "journalUnreadable" }
  | { kind: "privilegedCommandRunning"; pid: number };

/** Mirrors `AwakeConfig` (snake_case matching `tool_config.rs`). */
export interface AwakeConfig {
  default_duration_secs: number;
  auto_agents_enabled: boolean;
  auto_agents_max_secs: number;
  auto_agents_grace_secs: number;
  keep_screen_awake: boolean;
  darken_display_on_lid_close: boolean;
  lock_screen_on_lid_close: boolean;
  mute_on_lid_close: boolean;
  low_power_on_lid_close: boolean;
  freeze_list: string[];
  freeze_all_apps: boolean;
  agent_list: string[];
  docker_rule: boolean;
  disable_app_nap_for_agents: boolean;
  battery_low_power_floor: number;
  battery_end_floor: number;
  thermal_rules: boolean;
  thermal_hold_until_nominal: boolean;
  sustained_serious_lid_closed_secs: number;
  hotspot_enabled: boolean;
  hotspot_ssid: string;
  show_countdown_in_tray: boolean;
}

/** Mirrors `WaitingAudioDevice` (`#[serde(rename_all = "camelCase")]`). */
export interface WaitingAudioDevice {
  saveId: number;
  deviceUid: string;
  name: string;
}

/** Mirrors `RunningAppInfo` (`#[serde(rename_all = "camelCase")]`). */
export interface RunningAppInfo {
  bundleId: string;
  name: string;
  pid: number;
  protected: boolean;
  inFreezeList: boolean;
}

/** Mirrors `ThrottledBrowserInfo` (`#[serde(rename_all = "camelCase")]`). */
export interface ThrottledBrowserInfo {
  bundleId: string;
  name: string;
  pid: number;
  flags: string[];
  startedAtUs: number;
}

/** Mirrors `SudoersSetupInfo` (`#[serde(rename_all = "camelCase")]`). */
export interface SudoersSetupInfo {
  supported: boolean;
  installed: boolean;
  username: string;
  sudoersPath: string;
  installCommand: string;
  uninstallCommand: string;
  uninstallBlockedReason: string | null;
  probeError: string | null;
  backstopInstalled: boolean;
  backstopCurrent: boolean;
  foreignSleepDisabled: boolean;
}

/** Mirrors `AwakeSummary` (`#[serde(rename_all = "camelCase")]`). */
export interface AwakeSummary {
  supported: boolean;
  active: boolean;
  tier: AwakeTier;
  mode: AwakeSessionMode | null;
  remainingSecs: number | null;
  expiresAtUnixMs: number | null;
  screenAwake: boolean;
  lidClosedArmed: boolean;
  batteryPct: number | null;
  thermalState: Thermal | null;
  warning: string | null;
  trayCountdown: string | null;
}

/** Mirrors `AwakeSnapshot` (`#[serde(rename_all = "camelCase")]`). */
export interface AwakeSnapshot {
  supported: boolean;
  active: boolean;
  tier: AwakeTier;
  sessionId: string | null;
  mode: AwakeSessionMode | null;
  startedAtUnixMs: number | null;
  expiresAtUnixMs: number | null;
  remainingSecs: number | null;
  screenAwake: boolean;
  lidState: LidReading | null;
  batteryPct: number | null;
  batteryCharging: boolean | null;
  batteryPresent: boolean | null;
  instantWatts: number | null;
  thermalState: Thermal | null;
  lowPowerMode: boolean | null;
  sleepDisabled: boolean | null;
  foreignSleepDisabled: boolean;
  displayDarkened: boolean;
  displayRestoreRefused: boolean;
  keyboardRestoreRefused: boolean;
  frozenCount: number;
  dockerFrozen: boolean;
  waitingAudioDevices: WaitingAudioDevice[];
  throttledBrowsers: ThrottledBrowserInfo[];
  sudoers: SudoersSetupInfo;
  backstopArmed: boolean;
  hotspotActive: boolean;
  hotspotLastError: string | null;
  lastEndReason: EndReason | null;
  lastEndOutcome: EndOutcome | null;
  lastError: string | null;
  warnings: string[];
}

export interface AwakeStartParams {
  durationSecs?: number;
  autoAgents?: boolean;
  screenAwake?: boolean;
}

export const DEFAULT_FREEZE_LIST: readonly string[] = [
  "com.tinyspeck.slackmacgap",
  "net.whatsapp.WhatsApp",
  "com.hnc.Discord",
];

export const AWAKE_LIMITS = {
  minDurationSecs: 60,
  maxDurationSecs: 86_400,
  maxGraceSecs: 3_600,
  minSeriousSecs: 60,
  maxSeriousSecs: 7_200,
  maxAppListLen: 256,
  minBatteryEndFloor: 1,
  maxBatteryEndFloor: 95,
  minBatteryLowPowerFloor: 1,
  maxBatteryLowPowerFloor: 99,
  maxHotspotSsidBytes: 64,
} as const;

export function defaultAwakeConfig(): AwakeConfig {
  return {
    default_duration_secs: 3600,
    auto_agents_enabled: false,
    auto_agents_max_secs: 14400,
    auto_agents_grace_secs: 120,
    keep_screen_awake: false,
    darken_display_on_lid_close: true,
    lock_screen_on_lid_close: false,
    mute_on_lid_close: true,
    low_power_on_lid_close: true,
    freeze_list: [...DEFAULT_FREEZE_LIST],
    freeze_all_apps: false,
    agent_list: [],
    docker_rule: false,
    disable_app_nap_for_agents: false,
    battery_low_power_floor: 40,
    battery_end_floor: 10,
    thermal_rules: true,
    thermal_hold_until_nominal: true,
    sustained_serious_lid_closed_secs: 900,
    hotspot_enabled: false,
    hotspot_ssid: "",
    show_countdown_in_tray: true,
  };
}
