import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";
import { hostPlatformNow, resetHostPlatformForTests } from "../stores/platformStore";
import { resetAgentSafetyForTests } from "../stores/agentSafetyStore";

afterEach(() => {
  resetHostPlatformForTests();
  resetAgentSafetyForTests();
});

describe("TurnCheckpointsPanel", () => {
  it("offers inline activation and Settings shortcut on macOS when checkpoints are off", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "macos" });
    resetAgentSafetyForTests({ turn_checkpoints_enabled: false });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Turn checkpoints are off");
    expect(body).toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(body).toContain("Enable turn checkpoints");
    expect(body).toContain('data-testid="open-agent-safety-settings-btn"');
    expect(body).toContain("Agent safety settings");
    expect(body).not.toContain('data-testid="turn-checkpoints-macos-notice"');
  });

  it("shows waiting empty state without enable button on macOS once checkpoints are enabled", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "macos" });
    resetAgentSafetyForTests({ turn_checkpoints_enabled: true });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("No turn checkpoints recorded yet.");
    expect(body).not.toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(body).toContain('data-testid="open-agent-safety-settings-btn"');
  });

  it("shows macOS-only disclosure and omits enable button on non-macOS hosts", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "windows" });
    resetAgentSafetyForTests({ turn_checkpoints_enabled: false });

    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/repo" } });
    expect(body).toContain("Turn checkpoints require macOS");
    expect(body).toContain('data-testid="turn-checkpoints-macos-notice"');
    expect(body).toContain("available on macOS only");
    expect(body).not.toContain('data-testid="enable-turn-checkpoints-btn"');
  });
});
