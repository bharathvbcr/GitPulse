import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AgentConnectPanel from "./AgentConnectPanel.svelte";
import type { ConnectPlan } from "../tools/agentConnect";

function samplePlan(): ConnectPlan {
  return {
    available: true,
    reason: "",
    mcp_path: "/Applications/Waylode.app/Contents/MacOS/waylode-mcp",
    hook_path: "/Applications/Waylode.app/Contents/MacOS/waylode-hook",
    path_status: {
      local_bin_on_path: false,
      probed: true,
      shell: "zsh",
      profile_path: "~/.zshrc",
      export_line: 'export PATH="$HOME/.local/bin:$PATH"',
      cargo_bin_shadows: false,
      cargo_shadow_warning: null,
      summary: "~/.local/bin is not on your zsh PATH.",
    },
    agents_found: ["claude", "antigravity", "cursor", "codex", "opencode", "grok"],
    agent_commands: [],
    host_guards: [],
    actions: [
      {
        id: "link:waylode-mcp",
        kind: "link",
        agent: null,
        title: "Link waylode-mcp into ~/.local/bin",
        target: "/Users/me/.local/bin/waylode-mcp",
        state: "done",
        detail: "Already linked to this app.",
        commands: [],
      },
      {
        id: "link:waylode-hook",
        kind: "link",
        agent: null,
        title: "Link waylode-hook into ~/.local/bin",
        target: "/Users/me/.local/bin/waylode-hook",
        state: "done",
        detail: "Already linked to this app.",
        commands: [],
      },
      {
        id: "register:claude",
        kind: "resolve_conflict",
        agent: "claude",
        title: "Register with Claude Code",
        target: "claude mcp add --scope user waylode -- /Applications/Waylode.app/Contents/MacOS/waylode-mcp",
        state: "blocked",
        detail: "Claude Code has two waylode servers: the waylode@waylode plugin's and a `waylode` registration.",
        commands: ["claude mcp remove waylode -s user"],
      },
      {
        id: "register:antigravity",
        kind: "register",
        agent: "antigravity",
        title: "Register with Antigravity",
        target: "agy mcp add waylode",
        state: "done",
        detail: "Plugin synced at ~/.gemini/config/plugins/waylode",
        commands: [],
      },
      {
        id: "register:cursor",
        kind: "register",
        agent: "cursor",
        title: "Register with Cursor",
        target: "~/.cursor/mcp.json",
        state: "done",
        detail: "Connected via ~/.cursor/mcp.json",
        commands: [],
      },
      {
        id: "register:codex",
        kind: "register",
        agent: "codex",
        title: "Register with Codex",
        target: "codex mcp add waylode",
        state: "todo",
        detail: "Ready to register via codex mcp add",
        commands: [],
      },
      {
        id: "register:opencode",
        kind: "register",
        agent: "opencode",
        title: "Register with OpenCode",
        target: "devmap integrate opencode",
        state: "todo",
        detail: "Detected — ready via devmap integrate opencode",
        commands: [],
      },
      {
        id: "detect:grok",
        kind: "register",
        agent: "grok",
        title: "Grok",
        target: "/usr/local/bin/grok",
        state: "done",
        detail: "CLI detected — terminal launcher ready.",
        commands: [],
      },
    ],
  };
}

describe("AgentConnectPanel rendering", () => {
  it("renders the Shell PATH banner, all six agent rows, Fix conflict button, Antigravity Sync plugin toggle, and Connect count", () => {
    const { body } = render(AgentConnectPanel, { props: { active: false, initialPlan: samplePlan() } });

    expect(body).toContain("Connect your agent");
    expect(body).toContain("Rescan");
    expect(body).toContain('data-testid="connect-path-banner"');
    expect(body).toContain("Shell PATH &amp; binaries");
    expect(body).toContain("Copy export line");

    expect(body).toContain('data-agent="claude"');
    expect(body).toContain("Duplicate server conflict");
    expect(body).toContain('data-testid="fix-conflict-btn"');
    expect(body).toContain("Fix conflict");
    expect(body).toContain("claude mcp remove waylode -s user");

    expect(body).toContain('data-agent="antigravity"');
    expect(body).toContain("Sync plugin");
    expect(body).toContain('id="antigravity-sync-toggle"');

    expect(body).toContain('data-agent="cursor"');
    expect(body).toContain('data-agent="codex"');
    expect(body).toContain('data-agent="opencode"');
    expect(body).toContain('data-agent="grok"');
    expect(body).toContain("CLI detected — terminal launcher ready.");

    expect(body).toContain("Copy setup prompt");
    expect(body).toContain("Connect (2 changes)");
  });
});
