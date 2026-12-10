import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { resetTurnCheckpointStoreForTests } from "../stores/turnCheckpointStore";

const MACOS_PROFILE = {
  os: "macos" as const,
  dock_hiding: true,
  browser_sessions: true,
  native_material: true,
  liquid_glass: false,
  high_refresh: false,
};

const LINUX_PROFILE = {
  os: "linux" as const,
  dock_hiding: false,
  browser_sessions: false,
  native_material: false,
  liquid_glass: false,
  high_refresh: false,
};

const WINDOWS_PROFILE = {
  os: "windows" as const,
  dock_hiding: false,
  browser_sessions: false,
  native_material: false,
  liquid_glass: false,
  high_refresh: false,
};

describe("TurnCheckpointsPanel", () => {
  afterEach(() => {
    resetHostPlatformForTests();
    resetTurnCheckpointStoreForTests();
  });

  it("shows the inline activation card on macOS when capture is off without raw ref paths", () => {
    resetHostPlatformForTests(MACOS_PROFILE);
    resetTurnCheckpointStoreForTests({ enabled: false, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });

    expect(body).toContain('data-testid="turn-checkpoints-status-bar"');
    expect(body).toContain("Off (macOS)");
    expect(body).toContain('data-testid="turn-checkpoints-activation-card"');
    expect(body).toContain("Enable turn checkpoints");
    expect(body).not.toContain("refs/gitpulse/turns/");
  });

  it("shows the active waiting state and enabled status bar on macOS when capture is on", () => {
    resetHostPlatformForTests(MACOS_PROFILE);
    resetTurnCheckpointStoreForTests({ enabled: true, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });

    expect(body).toContain("On (macOS)");
    expect(body).toContain('aria-checked="true"');
    expect(body).toContain('aria-label="Open turn checkpoint settings"');
    expect(body).toContain('data-testid="turn-checkpoints-waiting-state"');
    expect(body).toContain("Waiting for agent turns");
    expect(body).not.toContain('data-testid="turn-checkpoints-activation-card"');
  });

  it.each([
    ["linux", LINUX_PROFILE],
    ["windows", WINDOWS_PROFILE],
  ])("discloses macOS-only capture and disables the toggle on %s", (_name, profile) => {
    resetHostPlatformForTests(profile);
    resetTurnCheckpointStoreForTests({ enabled: false, loaded: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });

    expect(body).toContain("macOS only");
    expect(body).toContain('data-testid="turn-checkpoints-macos-notice"');
    expect(body).toContain("Automatic capture is macOS only");
    expect(body).toMatch(/role="switch"[^>]*disabled/);
    expect(body).not.toContain('data-testid="turn-checkpoints-activation-card"');
  });
});

describe("TurnCheckpointsSetting", () => {
  afterEach(() => {
    resetHostPlatformForTests();
    resetTurnCheckpointStoreForTests();
  });

  it("renders an enabled toggle reflecting the shared store on macOS", () => {
    resetHostPlatformForTests(MACOS_PROFILE);
    resetTurnCheckpointStoreForTests({ enabled: true, loaded: true });

    const { body } = render(TurnCheckpointsSetting, { props: { active: true } });

    expect(body).toContain("Turn checkpoints");
    expect(body).toContain('aria-checked="true"');
    expect(body).toContain('data-testid="turn-checkpoints-setting-note"');
    expect(body).not.toContain('data-testid="turn-checkpoints-setting-macos-notice"');
  });

  it("disables the toggle and shows the macOS-only disclosure on non-macOS hosts", () => {
    resetHostPlatformForTests(LINUX_PROFILE);
    resetTurnCheckpointStoreForTests({ enabled: true, loaded: true });

    const { body } = render(TurnCheckpointsSetting, { props: { active: true } });

    expect(body).toContain('data-testid="turn-checkpoints-setting-macos-notice"');
    expect(body).toContain("only on macOS");
    expect(body).toMatch(/role="switch"[^>]*disabled/);
    expect(body).toContain('aria-checked="false"');
  });
});
