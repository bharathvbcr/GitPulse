import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import AwakeSettings from "../components/AwakeSettings.svelte";
import { resetHostPlatformForTests } from "../stores/platformStore";
import {
  VENTILATION_SAFETY_NOTICE,
  awakeDismissAudioDevice,
  awakeEnd,
  awakeExtend,
  awakeHotspotSecretDelete,
  awakeHotspotSecretSave,
  awakeRelaunchBrowser,
  awakeRunningApps,
  awakeSettingsGet,
  awakeSettingsSave,
  awakeSetupCommands,
  awakeStart,
  awakeStatus,
  describeEndOutcome,
  describeEndReason,
  describeLidState,
  describeThermal,
  formatRemainingSecs,
  validateAwakeConfig,
  type InvokeLike,
} from "./client";
import { defaultAwakeConfig } from "./types";

const here = dirname(fileURLToPath(import.meta.url));
const clientSource = readFileSync(join(here, "client.ts"), "utf8");
const settingsSource = readFileSync(join(here, "../components/AwakeSettings.svelte"), "utf8");

const AWAKE_COMMANDS = [
  "cmd_awake_status",
  "cmd_awake_start",
  "cmd_awake_extend",
  "cmd_awake_end",
  "cmd_awake_settings_get",
  "cmd_awake_settings_save",
  "cmd_awake_setup_commands",
  "cmd_awake_relaunch_browser",
  "cmd_awake_dismiss_audio_device",
  "cmd_awake_hotspot_secret_save",
  "cmd_awake_hotspot_secret_delete",
  "cmd_awake_running_apps",
] as const;

describe("awake IPC client", () => {
  it("declares static string literals for all 12 cmd_awake_* commands", () => {
    for (const cmd of AWAKE_COMMANDS) {
      expect(clientSource).toContain(`"${cmd}"`);
    }
  });

  it("imports and calls all 12 client functions from AwakeSettings.svelte", () => {
    for (const fnName of [
      "awakeStatus",
      "awakeStart",
      "awakeExtend",
      "awakeEnd",
      "awakeSettingsGet",
      "awakeSettingsSave",
      "awakeSetupCommands",
      "awakeRelaunchBrowser",
      "awakeDismissAudioDevice",
      "awakeHotspotSecretSave",
      "awakeHotspotSecretDelete",
      "awakeRunningApps",
    ]) {
      expect(settingsSource).toContain(fnName);
    }
  });

  it("invokes each of the 12 commands with the expected payload", async () => {
    const rawSpy = vi.fn(async (_cmd: string, _args?: Record<string, unknown>) => ({}));
    const invokeSpy: InvokeLike = async <T>(cmd: string, args?: Record<string, unknown>) =>
      (await (args === undefined ? rawSpy(cmd) : rawSpy(cmd, args))) as T;
    const cfg = defaultAwakeConfig();

    await awakeStatus(invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_status");

    await awakeStart({ durationSecs: 3600, autoAgents: false, screenAwake: true }, invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_start", {
      durationSecs: 3600,
      autoAgents: false,
      screenAwake: true,
    });

    await awakeExtend(1800, invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_extend", { addSecs: 1800 });

    await awakeEnd(invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_end");

    await awakeSettingsGet(invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_settings_get");

    await awakeSettingsSave(cfg, invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_settings_save", { config: cfg });

    await awakeSetupCommands(invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_setup_commands");

    await awakeRelaunchBrowser(1234, "com.google.Chrome", invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_relaunch_browser", {
      pid: 1234,
      bundleId: "com.google.Chrome",
    });

    await awakeDismissAudioDevice(9, invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_dismiss_audio_device", { saveId: 9 });

    await awakeHotspotSecretSave("My iPhone", "s3cr3t", invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_hotspot_secret_save", {
      ssid: "My iPhone",
      password: "s3cr3t",
    });

    await awakeHotspotSecretDelete("My iPhone", invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_hotspot_secret_delete", {
      ssid: "My iPhone",
    });

    await awakeRunningApps(invokeSpy);
    expect(rawSpy).toHaveBeenLastCalledWith("cmd_awake_running_apps");
  });
});

describe("validateAwakeConfig", () => {
  it("accepts defaultAwakeConfig()", () => {
    expect(validateAwakeConfig(defaultAwakeConfig())).toBeNull();
  });

  it("rejects out-of-range durations, inverted battery floors, and unsafe SSIDs", () => {
    expect(validateAwakeConfig({ ...defaultAwakeConfig(), default_duration_secs: 30 })).not.toBeNull();
    expect(
      validateAwakeConfig({
        ...defaultAwakeConfig(),
        auto_agents_grace_secs: 7200,
        auto_agents_max_secs: 3600,
      }),
    ).not.toBeNull();
    expect(
      validateAwakeConfig({
        ...defaultAwakeConfig(),
        battery_low_power_floor: 5,
        battery_end_floor: 10,
      }),
    ).not.toBeNull();
    expect(
      validateAwakeConfig({
        ...defaultAwakeConfig(),
        sustained_serious_lid_closed_secs: 15,
      }),
    ).not.toBeNull();
    expect(
      validateAwakeConfig({
        ...defaultAwakeConfig(),
        hotspot_ssid: "bad\nssid",
      }),
    ).not.toBeNull();
    expect(
      validateAwakeConfig({
        ...defaultAwakeConfig(),
        hotspot_ssid: "x".repeat(65),
      }),
    ).not.toBeNull();
  });
});

describe("formatting and status descriptions", () => {
  it("formats remaining durations cleanly", () => {
    expect(formatRemainingSecs(null)).toBe("—");
    expect(formatRemainingSecs(45)).toBe("45s");
    expect(formatRemainingSecs(1800)).toBe("30m");
    expect(formatRemainingSecs(5400)).toBe("1h 30m");
    expect(formatRemainingSecs(7200)).toBe("2h");
  });

  it("describes lid readings, thermal states, end reasons, and outcomes", () => {
    expect(describeLidState("closedAtDesk")).toContain("external display");
    expect(describeThermal("serious")).toBe("Serious");
    expect(describeEndReason("thermalSeriousSustained")).toContain("Serious");
    expect(describeEndOutcome({ kind: "incomplete", agentArmed: true })).toContain("backstop");
    expect(describeEndOutcome({ kind: "privilegedCommandRunning", pid: 77 })).toContain("77");
  });
});

describe("AwakeSettings.svelte rendering", () => {
  it("renders ventilation notice and all sections on macOS", () => {
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: false,
      high_refresh: false,
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });
    const { body } = render(AwakeSettings, {
      props: { shown: () => true, filtering: false, active: true },
    });
    expect(body).toContain(VENTILATION_SAFETY_NOTICE);
    expect(body).toContain("/etc/sudoers.d/waylode-awake");
    expect(body).toContain("Battery &amp; Thermal Safety Floors");
    expect(body).toContain("Browser Occlusion Throttling");
    expect(body).toContain("iPhone Hotspot Failover");
    expect(body).toContain("Location Services");
    expect(body).toContain('placeholder="e.g. My iPhone"');
    expect(body).not.toContain("Bharath");
  });

  it.each(["windows", "linux"] as const)(
    "renders only the unavailable notice and hides all seven macOS cards on %s",
    (os) => {
      resetHostPlatformForTests({
        os,
        dock_hiding: false,
        browser_sessions: false,
        native_material: false,
        liquid_glass: false,
        high_refresh: false,
        keep_awake: false,
        macos_bundle_trust: false,
        pty_host_daemon: os === "linux",
        agent_op_hooks: false,
      });
      const { body } = render(AwakeSettings, {
        props: { shown: () => true, filtering: false, active: true },
      });
      expect(body).toContain("Keep Awake is only available on macOS.");
      expect(body).not.toContain('data-testid="awake-ventilation-notice"');
      expect(body).not.toContain("<section");
      expect(body).not.toContain("/etc/sudoers.d/waylode-awake");
      expect(body).not.toContain("Battery &amp; Thermal Safety Floors");
      expect(body).not.toContain("iPhone Hotspot Failover");
    },
  );
});
