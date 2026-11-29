import { invoke } from "../ipc/invoke";
import {
  AWAKE_LIMITS,
  type AwakeConfig,
  type AwakeSnapshot,
  type AwakeStartParams,
  type EndOutcome,
  type EndReason,
  type LidReading,
  type RunningAppInfo,
  type SudoersSetupInfo,
  type Thermal,
} from "./types";

export type InvokeLike = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

export const VENTILATION_SAFETY_NOTICE =
  "Use on a stable, well-ventilated surface — not in a closed bag";

export async function awakeStatus(invokeFn: InvokeLike = invoke): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_status");
}

export async function awakeStart(
  params: AwakeStartParams = {},
  invokeFn: InvokeLike = invoke,
): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_start", { ...params });
}

export async function awakeExtend(
  addSecs: number,
  invokeFn: InvokeLike = invoke,
): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_extend", { addSecs });
}

export async function awakeEnd(invokeFn: InvokeLike = invoke): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_end");
}

export async function awakeSettingsGet(invokeFn: InvokeLike = invoke): Promise<AwakeConfig> {
  return await invokeFn<AwakeConfig>("cmd_awake_settings_get");
}

export async function awakeSettingsSave(
  config: AwakeConfig,
  invokeFn: InvokeLike = invoke,
): Promise<AwakeConfig> {
  return await invokeFn<AwakeConfig>("cmd_awake_settings_save", { config });
}

export async function awakeSetupCommands(
  invokeFn: InvokeLike = invoke,
): Promise<SudoersSetupInfo> {
  return await invokeFn<SudoersSetupInfo>("cmd_awake_setup_commands");
}

export async function awakeRelaunchBrowser(
  pid: number,
  bundleId: string,
  invokeFn: InvokeLike = invoke,
): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_relaunch_browser", { pid, bundleId });
}

export async function awakeDismissAudioDevice(
  saveId: number,
  invokeFn: InvokeLike = invoke,
): Promise<AwakeSnapshot> {
  return await invokeFn<AwakeSnapshot>("cmd_awake_dismiss_audio_device", { saveId });
}

export async function awakeHotspotSecretSave(
  ssid: string,
  password: string,
  invokeFn: InvokeLike = invoke,
): Promise<void> {
  await invokeFn<void>("cmd_awake_hotspot_secret_save", { ssid, password });
}

export async function awakeHotspotSecretDelete(
  ssid: string,
  invokeFn: InvokeLike = invoke,
): Promise<void> {
  await invokeFn<void>("cmd_awake_hotspot_secret_delete", { ssid });
}

export async function awakeRunningApps(
  invokeFn: InvokeLike = invoke,
): Promise<RunningAppInfo[]> {
  return await invokeFn<RunningAppInfo[]>("cmd_awake_running_apps");
}

const ENCODER = new TextEncoder();

/** Mirrors `AwakeConfig::validate` in `model.rs` so form errors show immediately. */
export function validateAwakeConfig(config: AwakeConfig): string | null {
  if (
    !Number.isInteger(config.default_duration_secs) ||
    config.default_duration_secs < AWAKE_LIMITS.minDurationSecs ||
    config.default_duration_secs > AWAKE_LIMITS.maxDurationSecs
  ) {
    return `Default duration must be between ${AWAKE_LIMITS.minDurationSecs} and ${AWAKE_LIMITS.maxDurationSecs} seconds.`;
  }
  if (
    !Number.isInteger(config.auto_agents_max_secs) ||
    config.auto_agents_max_secs < AWAKE_LIMITS.minDurationSecs ||
    config.auto_agents_max_secs > AWAKE_LIMITS.maxDurationSecs
  ) {
    return `Auto-agents max duration must be between ${AWAKE_LIMITS.minDurationSecs} and ${AWAKE_LIMITS.maxDurationSecs} seconds.`;
  }
  if (
    !Number.isInteger(config.auto_agents_grace_secs) ||
    config.auto_agents_grace_secs < 0 ||
    config.auto_agents_grace_secs > AWAKE_LIMITS.maxGraceSecs
  ) {
    return `Auto-agents idle grace must be at most ${AWAKE_LIMITS.maxGraceSecs} seconds.`;
  }
  if (config.auto_agents_grace_secs > config.auto_agents_max_secs) {
    return "Auto-agents idle grace cannot exceed the auto-agents max duration.";
  }
  if (
    !Number.isInteger(config.battery_end_floor) ||
    config.battery_end_floor < AWAKE_LIMITS.minBatteryEndFloor ||
    config.battery_end_floor > AWAKE_LIMITS.maxBatteryEndFloor
  ) {
    return "Battery end floor must be between 1% and 95%.";
  }
  if (
    !Number.isInteger(config.battery_low_power_floor) ||
    config.battery_low_power_floor < AWAKE_LIMITS.minBatteryLowPowerFloor ||
    config.battery_low_power_floor > AWAKE_LIMITS.maxBatteryLowPowerFloor
  ) {
    return "Battery Low Power Mode floor must be between 1% and 99%.";
  }
  if (config.battery_low_power_floor < config.battery_end_floor) {
    return "Battery Low Power Mode floor must be at least the battery end floor.";
  }
  if (
    !Number.isInteger(config.sustained_serious_lid_closed_secs) ||
    config.sustained_serious_lid_closed_secs < AWAKE_LIMITS.minSeriousSecs ||
    config.sustained_serious_lid_closed_secs > AWAKE_LIMITS.maxSeriousSecs
  ) {
    return `Sustained serious thermal timeout must be between ${AWAKE_LIMITS.minSeriousSecs} and ${AWAKE_LIMITS.maxSeriousSecs} seconds.`;
  }
  for (const [field, items] of [
    ["freeze_list", config.freeze_list],
    ["agent_list", config.agent_list],
  ] as const) {
    if (items.length > AWAKE_LIMITS.maxAppListLen) {
      return `${field} may contain at most ${AWAKE_LIMITS.maxAppListLen} entries.`;
    }
    for (const entry of items) {
      const trimmed = entry.trim();
      if (!trimmed || trimmed.length > 256 || /[\u0000-\u001f\u007f]/.test(entry)) {
        return `${field} contains an invalid bundle identifier or process entry.`;
      }
    }
  }
  if (
    ENCODER.encode(config.hotspot_ssid).length > AWAKE_LIMITS.maxHotspotSsidBytes ||
    /[\u0000-\u001f\u007f]/.test(config.hotspot_ssid)
  ) {
    return "Hotspot SSID must be at most 64 bytes with no control characters.";
  }
  return null;
}

export function formatRemainingSecs(secs: number | null): string {
  if (secs === null || !Number.isFinite(secs) || secs < 0) return "—";
  const total = Math.floor(secs);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (hours > 0) {
    return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  }
  if (minutes > 0) return `${minutes}m`;
  return `${seconds}s`;
}

export function describeLidState(lid: LidReading | null): string {
  switch (lid) {
    case "open":
      return "Lid open";
    case "closedAtDesk":
      return "Lid closed (external display attached)";
    case "closed":
      return "Lid closed (clamshell)";
    case "closedDisplaysUnknown":
      return "Lid closed (displays unknown)";
    default:
      return "Lid state unknown";
  }
}

export function describeThermal(thermal: Thermal | null): string {
  switch (thermal) {
    case "nominal":
      return "Nominal";
    case "fair":
      return "Fair";
    case "serious":
      return "Serious";
    case "critical":
      return "Critical";
    default:
      return "Unknown";
  }
}

export function describeEndReason(reason: EndReason | null): string {
  switch (reason) {
    case "timer":
      return "Timer expired";
    case "user":
      return "Ended by user";
    case "quit":
      return "Waylode quit";
    case "agentsIdle":
      return "Agents became idle";
    case "batteryFloor":
      return "Battery end floor reached";
    case "batteryUnreadable":
      return "Battery reading unavailable";
    case "thermalCritical":
      return "Thermal state reached Critical";
    case "thermalSeriousSustained":
      return "Sustained Serious thermal state with lid closed";
    case "backstop":
      return "Restored by LaunchAgent backstop";
    case "recoveryUnavailable":
      return "Recovery state unavailable";
    case "startFailed":
      return "Start failed";
    default:
      return "None";
  }
}

export function describeEndOutcome(outcome: EndOutcome | null): string {
  if (!outcome) return "";
  switch (outcome.kind) {
    case "restored":
      return "All power and device state restored.";
    case "incomplete":
      return outcome.agentArmed
        ? "Incomplete restore; LaunchAgent backstop remains armed."
        : "Incomplete restore.";
    case "locked":
      return "Recovery lock held by another process.";
    case "sessionRetained":
      return "Session retained on disk pending cleanup.";
    case "journalUnreadable":
      return "Session journal unreadable; quarantined for safety.";
    case "privilegedCommandRunning":
      return `Privileged pmset command still running (PID ${outcome.pid}).`;
  }
}
