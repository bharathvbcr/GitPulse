import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import AgentGuardsSettings from "./AgentGuardsSettings.svelte";
import {
  saveAgentGuardRules,
  validateGuardPattern,
  type AgentGuardsStatusView,
} from "../desktop/agentGuards";

const source = readFileSync(new URL("./AgentGuardsSettings.svelte", import.meta.url), "utf8");

const SAMPLE_STATUS: AgentGuardsStatusView = {
  guard_bin_ready: true,
  antigravity_canary: {
    detected_version: "2.32.1",
    version_surface: "ide",
    passthrough_probe_passed: false,
    enabled: false,
    unlock_gate:
      "Disabled on Antigravity IDE <= 2.32.1 and agy CLI 1.x (every non-allow PreToolUse response, including {}, denies the tool call). Unlocks ONLY when installed Antigravity IDE version > 2.32.1 AND a live passthrough canary confirms {} does not deny.",
  },
  vendors: [
    {
      vendor: "claude",
      display_name: "Claude Code",
      tier: "native_hook",
      tier_label: "Native Hook",
      command_gate: true,
      collision_guard: true,
      signal_guard: true,
      approval_bridge: true,
      detail: "PreToolUse hooks injected on every Waylode launch and plugin session.",
    },
    {
      vendor: "codex",
      display_name: "Codex",
      tier: "native_hook",
      tier_label: "Native Hook",
      command_gate: true,
      collision_guard: true,
      signal_guard: true,
      approval_bridge: true,
      detail: "Native PreToolUse command-gate & collision-guard via Waylode plugin hooks.json.",
    },
    {
      vendor: "cursor",
      display_name: "Cursor",
      tier: "native_hook",
      tier_label: "Native Hook",
      command_gate: true,
      collision_guard: true,
      signal_guard: true,
      approval_bridge: true,
      detail: "Native preToolUse command-gate & collision-guard via cursor-hooks.json.",
    },
    {
      vendor: "antigravity",
      display_name: "Antigravity",
      tier: "path_shim",
      tier_label: "PATH Shim (IDE <= 2.32.1)",
      command_gate: true,
      collision_guard: false,
      signal_guard: true,
      approval_bridge: false,
      detail: "PreToolUse locked off on IDE <= 2.32.1 / agy CLI 1.x; protected by guard-bin PATH shim.",
    },
    {
      vendor: "grok",
      display_name: "Grok",
      tier: "path_shim",
      tier_label: "PATH Shim",
      command_gate: true,
      collision_guard: false,
      signal_guard: true,
      approval_bridge: false,
      detail: "Waylode-launched Grok PTY sessions route high-risk commands through guard-bin PATH shim.",
    },
  ],
  rules: {
    always_deny: [{ pattern: "rm\\s+-rf\\s+/", scope: "command", note: "Block root wipe" }],
    always_ask: [{ pattern: "terraform\\s+apply", scope: "command", note: "Confirm infra apply" }],
    always_allow: [{ pattern: "^cargo\\s+test", scope: "command" }],
  },
};

describe("AgentGuardsSettings", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "AgentGuardsSettings.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders all five vendors, enforcement tiers, Antigravity canary diagnostics, and rules", () => {
    const { body } = render(AgentGuardsSettings, {
      props: { active: true, initialStatus: SAMPLE_STATUS },
    });

    for (const vendor of ["Claude Code", "Codex", "Cursor", "Antigravity", "Grok"]) {
      expect(body).toContain(vendor);
    }
    expect(body).toContain("Native Hook");
    expect(body).toContain("PATH Shim (IDE &lt;= 2.32.1)");
    expect(body).toContain("Antigravity PreToolUse Canary Diagnostics");
    expect(body).toContain("2.32.1");
    expect(body).toContain("Locked Off (PATH Shim Fallback)");

    expect(body).toContain("Always Deny");
    expect(body).toContain("Always Ask");
    expect(body).toContain("Always Allow");
    expect(body).toContain("rm\\s+-rf\\s+/");
    expect(body).toContain("terraform\\s+apply");
    expect(body).toContain("^cargo\\s+test");
  });

  it("validates regex patterns inline before save", () => {
    expect(validateGuardPattern("")).toBe("Pattern cannot be empty.");
    expect(validateGuardPattern("   ")).toBe("Pattern cannot be empty.");
    expect(validateGuardPattern("[unclosed")).toContain("Invalid regex");
    expect(validateGuardPattern("(?=foo)bar")).toContain("Lookarounds");
    expect(validateGuardPattern("(foo)\\1")).toContain("backreferences");
    expect(validateGuardPattern("a".repeat(513))).toContain("exceeds 512 bytes");

    expect(validateGuardPattern("rm\\s+-rf\\s+/")).toBeNull();
    expect(validateGuardPattern("^git\\s+push\\s+--force")).toBeNull();
  });

  it("exposes saveAgentGuardRules IPC helper", () => {
    expect(typeof saveAgentGuardRules).toBe("function");
    expect(source).toContain("cmd_agent_guards_status" in {} ? "" : "readAgentGuardsStatus");
    expect(source).toContain("saveAgentGuardRules");
    expect(source).toContain('role="alert"');
    vi.restoreAllMocks();
  });
});
