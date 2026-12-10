import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  applyAgentConnect,
  buildSetupPrompt,
  CLAUDE_PLUGIN_INSTALL,
  CLAUDE_PLUGIN_MARKETPLACE_ADD,
  canConnect,
  connectConfirmText,
  connectSummary,
  formatHostProtections,
  getAgentConnectPlan,
  guardCoverageSummary,
  guardTierLabel,
  hostMcpLabel,
  type ConnectAction,
  type ConnectPlan,
  type HostGuardCoverage,
} from "./agentConnect";
import { buildDevcouncilInstallCommand } from "./devcouncilInstall";

const MCP = "/Applications/Waylode.app/Contents/MacOS/waylode-mcp";
const HOOK = "/Applications/Waylode.app/Contents/MacOS/waylode-hook";

function action(over: Partial<ConnectAction>): ConnectAction {
  return {
    id: "link:waylode-mcp",
    kind: "link",
    agent: null,
    title: "Link waylode-mcp into ~/.local/bin",
    target: "/Users/me/.local/bin/waylode-mcp",
    state: "todo",
    detail: "",
    commands: [],
    ...over,
  };
}

const DEFAULT_GUARD_MATRIX: HostGuardCoverage[] = [
  {
    host: "claude",
    label: "Claude Code",
    detected: true,
    mcp_status: "connected",
    guard_tier: "full_hook",
    command_gate: true,
    signal_guard: true,
    collision_check: true,
    note: "",
    detected_version: null,
  },
  {
    host: "codex",
    label: "Codex",
    detected: true,
    mcp_status: "connected",
    guard_tier: "full_hook",
    command_gate: true,
    signal_guard: true,
    collision_check: true,
    note: "",
    detected_version: null,
  },
  {
    host: "cursor",
    label: "Cursor",
    detected: true,
    mcp_status: "connected",
    guard_tier: "full_hook",
    command_gate: true,
    signal_guard: true,
    collision_check: true,
    note: "",
    detected_version: null,
  },
  {
    host: "antigravity",
    label: "Antigravity (IDE 2.32.1)",
    detected: true,
    mcp_status: "connected",
    guard_tier: "command_shim",
    command_gate: true,
    signal_guard: true,
    collision_check: false,
    note: "hook unlocks > 2.32.1",
    detected_version: "2.32.1",
  },
  {
    host: "grok",
    label: "Grok CLI",
    detected: true,
    mcp_status: "not_applicable",
    guard_tier: "command_shim",
    command_gate: true,
    signal_guard: true,
    collision_check: false,
    note: "PATH guard-bin",
    detected_version: null,
  },
];

function plan(over: Partial<ConnectPlan> = {}): ConnectPlan {
  return {
    available: true,
    reason: "",
    mcp_path: MCP,
    hook_path: HOOK,
    agents_found: ["claude", "codex", "antigravity", "cursor", "grok"],
    agent_commands: [
      {
        agent: "claude",
        label: "Claude Code",
        add: `claude mcp add --scope user waylode -- ${MCP}`,
        verify: "claude mcp list",
      },
      {
        agent: "codex",
        label: "Codex",
        add: `codex mcp add waylode -- ${MCP}`,
        verify: "codex mcp list",
      },
      {
        agent: "antigravity",
        label: "Antigravity",
        add: `agy mcp add waylode -- ${MCP}`,
        verify: "agy mcp list",
      },
      {
        agent: "cursor",
        label: "Cursor",
        add: "Write ~/.cursor/mcp.json (server: waylode)",
        verify: "Inspect ~/.cursor/mcp.json",
      },
    ],
    actions: [action({})],
    guard_bin_active: true,
    guard_matrix: DEFAULT_GUARD_MATRIX,
    ...over,
  };
}

beforeEach(() => invoke.mockReset());

describe("connect client", () => {
  it("plans and applies through the two backend commands", async () => {
    invoke.mockResolvedValueOnce(plan()).mockResolvedValueOnce({ results: [], plan: plan() });
    await getAgentConnectPlan();
    await applyAgentConnect();
    expect(invoke.mock.calls.map((c) => c[0])).toEqual([
      "cmd_agent_connect_plan",
      "cmd_agent_connect_apply",
    ]);
  });
});

describe("setup prompt", () => {
  it("names the absolute bundled paths, what to register and how to verify across hosts", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain(MCP);
    expect(text).toContain(HOOK);
    expect(text).toContain(`claude mcp add --scope user waylode -- ${MCP}`);
    expect(text).toContain(`codex mcp add waylode -- ${MCP}`);
    expect(text).toContain(`agy mcp add waylode -- ${MCP}`);
    expect(text).toContain("claude mcp list");
    expect(text).toContain("codex mcp list");
    expect(text).toContain("agy mcp list");
    expect(text).toContain("~/.cursor/mcp.json");
    expect(text).toContain("never overwrite");
  });

  it("uses the install command the app already builds, and never the checkout-only script", () => {
    const devmap = buildDevcouncilInstallCommand({ preset: "devmap", sourceCheckout: null });
    const text = buildSetupPrompt(plan());
    expect(text).toContain(devmap.command);
    expect(text).not.toContain("mcp:install");
    expect(text).not.toContain("bun run");
  });

  it("tells a machine without the bundled binary to reinstall, not to build from source", () => {
    const text = buildSetupPrompt(
      plan({ available: false, mcp_path: "", hook_path: "", agent_commands: [], actions: [] }),
    );
    expect(text).not.toContain("mcp:install");
    expect(text).not.toContain("cargo build");
    expect(text).toContain("reinstall Waylode");
  });

  it("always offers Manvi through the button that exists, even when no DevMap command is runnable", () => {
    for (const windows of [false, true]) {
      const text = buildSetupPrompt(plan(), windows);
      expect(text).toContain("Settings > Agents > Manvi policy > Set up Manvi");
      expect(text).not.toContain("Run setup");
    }
  });

  it("offers the Claude Code plugin for hooks through Claude's own plugin commands", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain(CLAUDE_PLUGIN_MARKETPLACE_ADD);
    expect(text).toContain(CLAUDE_PLUGIN_INSTALL);
    expect(CLAUDE_PLUGIN_INSTALL).toBe("claude plugin install waylode@waylode");
  });

  it("asks the agent to check ~/.local/bin is on PATH without editing the profile", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain("~/.local/bin is on my shell's PATH");
    expect(text).toContain("do not edit my profile yourself");
  });

  it("has the agent use the plugin or a registration, never both", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain("claude plugin list --json");
    expect(text).toContain("skip Claude Code");
    expect(text).toContain("claude mcp remove waylode -s user");
    expect(text).toContain("one server, not two");
  });

  it("asks before replacing an existing registration and names the remove commands", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain("stop and ask me before replacing it");
    expect(text).toContain("codex mcp remove waylode");
    expect(text).toContain("claude mcp remove waylode -s <the scope it shows>");
  });

  it("points out older cargo copies that can shadow the links, and asks before removing them", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain("~/.cargo/bin/waylode-hook");
    expect(text).toContain("cargo uninstall waylode");
    expect(text).toContain("ask me first");
  });

  it("says the code map needs Rust", () => {
    expect(buildSetupPrompt(plan())).toContain("Rust toolchain (cargo)");
  });

  it("quotes a path with a quote or space in the link command", () => {
    const text = buildSetupPrompt(plan({ mcp_path: "/My Apps/it's/waylode-mcp" }));
    expect(text).toContain("ln -s '/My Apps/it'\\''s/waylode-mcp'");
  });
});

describe("plan wording", () => {
  it("offers Connect only when something would change", () => {
    expect(canConnect(plan())).toBe(true);
    expect(canConnect(plan({ actions: [action({ state: "done" })] }))).toBe(false);
    expect(canConnect(plan({ actions: [action({ state: "blocked" })] }))).toBe(false);
    expect(canConnect(plan({ available: false }))).toBe(false);
  });

  it("does not call a blocked plan connected", () => {
    expect(connectSummary(plan({ actions: [action({ state: "blocked" })] }))).toContain("left alone");
    expect(connectSummary(plan({ actions: [action({ state: "done" })] }))).toBe("Connected. Nothing to change.");
    expect(connectSummary(plan({ available: false, reason: "no binary" }))).toBe("no binary");
  });

  it("confirms with every pending action and its path, and skips the ones left alone", () => {
    const text = connectConfirmText(
      plan({
        actions: [
          action({}),
          action({ id: "register:claude", title: "Register with Claude Code", target: "claude mcp add x" }),
          action({ id: "link:waylode-hook", title: "Link hook", target: "/h", state: "blocked" }),
        ],
      }),
    );
    expect(text).toContain("/Users/me/.local/bin/waylode-mcp");
    expect(text).toContain("claude mcp add x");
    expect(text).not.toContain("Link hook");
  });
});

describe("connect UI wiring", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const read = (rel: string) => readFileSync(join(here, "..", rel), "utf8");

  it("asks through the in-app dialog before applying, and offers the prompt", () => {
    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain("await askConfirm(");
    expect(panel).not.toContain("window.confirm");
    expect(panel).toContain("Copy setup prompt");
    expect(panel).toContain("buildSetupPrompt(plan");
  });

  it("is reachable from Settings, the first-run card and the wizard's done step", () => {
    expect(read("components/SettingsModal.svelte")).toContain("<AgentConnectPanel");
    expect(read("../App.svelte")).toContain('openSetupWizard("devmap", "connect")');
    const wizard = read("components/onboarding/SetupWizard.svelte");
    expect(wizard).toContain("<AgentConnectPanel");
    expect(wizard).toMatch(/Connect your agent[\s\S]*Done/);
  });

  it("is registered on both sides of the IPC seam", () => {
    const lib = readFileSync(join(here, "../../../src-tauri/src/lib.rs"), "utf8");
    expect(lib).toContain("cmd_agent_connect_plan,");
    expect(lib).toContain("cmd_agent_connect_apply,");
  });

  it("renders the 5-host Guard Coverage Matrix and Setup & Binary Links in AgentConnectPanel", () => {
    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain("Guard Coverage Matrix");
    expect(panel).toContain("Setup &amp; Binary Links");
    expect(panel).toContain("guard-bin PATH shim active for non-hooked PTYs");
    expect(panel).toContain("guardCoverageSummary(plan)");
  });
});

describe("guard coverage matrix helpers", () => {
  it("summarizes full-hook, command-shim, and ungated host counts accurately", () => {
    expect(guardCoverageSummary(plan())).toBe(
      "All 5 agent hosts protected (3 Full hook, 2 Command shim fallback).",
    );
    const degraded = plan({
      guard_bin_active: false,
      guard_matrix: DEFAULT_GUARD_MATRIX.map((row) =>
        row.host === "grok" ? { ...row, guard_tier: "ungated", command_gate: false, signal_guard: false } : row,
      ),
    });
    expect(guardCoverageSummary(degraded)).toBe(
      "4 of 5 agent hosts protected (3 Full hook, 1 Command shim, 1 Ungated).",
    );
  });

  it("formats guard tiers, MCP statuses, and active protections copy", () => {
    expect(guardTierLabel("full_hook")).toBe("Full hook");
    expect(guardTierLabel("command_shim")).toBe("Command shim");
    expect(guardTierLabel("ungated")).toBe("Ungated");
    expect(hostMcpLabel("connected")).toBe("Connected");
    expect(hostMcpLabel("not_applicable")).toBe("Not applicable");
    expect(formatHostProtections(DEFAULT_GUARD_MATRIX[0])).toBe(
      "Command gate · Signal Guard · Collision check",
    );
    expect(formatHostProtections(DEFAULT_GUARD_MATRIX[3])).toBe(
      "Command gate · Signal Guard (hook unlocks > 2.32.1)",
    );
    expect(formatHostProtections(DEFAULT_GUARD_MATRIX[4])).toBe(
      "Command gate · Signal Guard (PATH guard-bin)",
    );
  });
});
