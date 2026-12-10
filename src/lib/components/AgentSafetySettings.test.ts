import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AgentSafetySettings from "./AgentSafetySettings.svelte";
import { hostPlatformNow, resetHostPlatformForTests } from "../stores/platformStore";
import { resetAgentSafetyForTests } from "../stores/agentSafetyStore";

afterEach(() => {
  resetHostPlatformForTests();
  resetAgentSafetyForTests();
});

describe("AgentSafetySettings", () => {
  it("renders all three controls on macOS with safe defaults and 24-hour wake warning", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "macos" });
    resetAgentSafetyForTests({
      turn_checkpoints_enabled: false,
      shared_checkout_guard: "ask",
      mcp_awake: false,
    });

    const { body } = render(AgentSafetySettings);
    expect(body).toContain("Agent safety &amp; recovery");
    expect(body).toContain("Turn checkpoints");
    expect(body).toContain("Shared worktree guard");
    expect(body).toContain("MCP Keep Awake access");
    expect(body).toContain("Opt-in only. An active MCP session can keep this Mac awake for up to 24 hours.");
    expect(body).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*>\s*Ask/);
    expect(body).not.toContain('data-testid="turn-checkpoints-platform-notice"');
    expect(body).not.toContain('data-testid="mcp-awake-platform-notice"');
  });

  it("disables macOS-only toggles and shows platform notices on non-macOS hosts", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "linux" });
    resetAgentSafetyForTests({
      turn_checkpoints_enabled: false,
      shared_checkout_guard: "enforce",
      mcp_awake: false,
    });

    const { body } = render(AgentSafetySettings);
    expect(body).toContain('data-testid="turn-checkpoints-platform-notice"');
    expect(body).toContain("Turn checkpoints are available on macOS only");
    expect(body).toContain('data-testid="mcp-awake-platform-notice"');
    expect(body).toContain("MCP Keep Awake access is available on macOS only");
    // Shared checkout guard stays enabled and reflects stored mode
    expect(body).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*>\s*Enforce/);
    // Both macOS-only switches are disabled
    const disabledSwitches = body.match(/role="switch"[^>]*disabled/g) ?? [];
    expect(disabledSwitches).toHaveLength(2);
  });

  it("supports rendering individual parts inside SettingsModal without duplicating headings", () => {
    resetHostPlatformForTests({ ...hostPlatformNow(), os: "macos" });
    const { body } = render(AgentSafetySettings, { props: { part: "shared-checkout-guard" } });
    expect(body).toContain("Shared worktree guard");
    expect(body).not.toContain("Agent safety &amp; recovery");
    expect(body).not.toContain("MCP Keep Awake access");
  });
});
