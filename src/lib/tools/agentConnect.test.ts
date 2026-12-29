// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  applyAgentConnect,
  applyPluginBundle,
  buildSetupPrompt,
  canApplyPluginBundle,
  canConnect,
  connectConfirmText,
  connectSummary,
  cursorPluginNeedsUpdate,
  getAgentConnectPlan,
  getPluginBundlePlan,
  hasInstalledPlugins,
  hostGuardWord,
  pluginBundleConfirmText,
  pluginBundleSummary,
  type ConnectAction,
  type ConnectPlan,
  type HostGuard,
  type PluginPlan,
  type PluginStep,
} from "./agentConnect";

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

function plan(over: Partial<ConnectPlan> = {}): ConnectPlan {
  return {
    available: true,
    reason: "",
    mcp_path: MCP,
    hook_path: HOOK,
    agents_found: ["claude", "codex", "antigravity", "cursor"],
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
    setup_prompt: `Help me connect Waylode's MCP server.\n- waylode-mcp: ${MCP}\n- waylode-hook: ${HOOK}\n${HOOK} plugin install`,
    ...over,
  };
}

function pluginStep(over: Partial<PluginStep> = {}): PluginStep {
  return {
    id: "plugin:cursor",
    agent: "cursor",
    title: "Install Cursor plugin bundle",
    target: "/Users/me/.cursor/plugins/local/waylode",
    state: "todo",
    detail: "Ready to install offline Cursor plugin bundle.",
    commands: [],
    ...over,
  };
}

function pluginPlan(over: Partial<PluginPlan> = {}): PluginPlan {
  return {
    operation: "install",
    dry_run: true,
    path_status: { status: "ok" },
    claude_profiles: [],
    steps: [pluginStep()],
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

  it("plans and applies offline plugin bundles through dedicated backend commands", async () => {
    invoke
      .mockResolvedValueOnce(pluginPlan())
      .mockResolvedValueOnce(pluginPlan({ operation: "uninstall" }))
      .mockResolvedValueOnce({ results: [], plan: pluginPlan() });
    await getPluginBundlePlan();
    await getPluginBundlePlan({ operation: "uninstall", agents: ["claude", "cursor"] });
    await applyPluginBundle({ operation: "install" });
    expect(invoke.mock.calls).toEqual([
      ["cmd_plugin_bundle_plan"],
      ["cmd_plugin_bundle_plan", { options: { operation: "uninstall", agents: ["claude", "cursor"] } }],
      ["cmd_plugin_bundle_apply", { options: { operation: "install" } }],
    ]);
  });

  it("forwards include_plugins and plugin_operation options to plan and apply", async () => {
    invoke.mockResolvedValueOnce(plan()).mockResolvedValueOnce({ results: [], plan: plan() });
    await getAgentConnectPlan({ include_plugins: true, plugin_operation: "install" });
    await applyAgentConnect({ include_plugins: true });
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_agent_connect_plan",
        { options: { include_plugins: true, plugin_operation: "install" } },
      ],
      ["cmd_agent_connect_apply", { options: { include_plugins: true } }],
    ]);
  });
});

describe("setup prompt", () => {
  it("delegates directly to backend-computed plan.setup_prompt when available", () => {
    const backendPrompt = "PowerShell setup prompt from Rust\n& 'C:\\Waylode\\waylode-hook.exe' plugin install";
    const text = buildSetupPrompt(plan({ setup_prompt: backendPrompt }));
    expect(text).toBe(backendPrompt);
  });

  it("tells a machine without the bundled binary to reinstall, not to build from source", () => {
    const text = buildSetupPrompt(
      plan({
        available: false,
        mcp_path: "",
        hook_path: "",
        agent_commands: [],
        actions: [],
        setup_prompt: "",
      }),
    );
    expect(text).not.toContain("mcp:install");
    expect(text).not.toContain("cargo build");
    expect(text).toContain("reinstall Waylode");
  });

  it("prefers backend setup_prompt even when unavailable if provided", () => {
    const text = buildSetupPrompt(
      plan({
        available: false,
        setup_prompt: "Custom backend unavailable prompt",
      }),
    );
    expect(text).toBe("Custom backend unavailable prompt");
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
          action({ id: "plugin:cursor", kind: "plugin", agent: "cursor", title: "Install Cursor local plugin bundle", target: "/Users/me/.cursor/plugins/local/waylode" }),
          action({ id: "link:waylode-hook", title: "Link hook", target: "/h", state: "blocked" }),
        ],
      }),
    );
    expect(text).toContain("/Users/me/.local/bin/waylode-mcp");
    expect(text).toContain("claude mcp add x");
    expect(text).toContain("/Users/me/.cursor/plugins/local/waylode");
    expect(text).toContain("offline plugin bundles");
    expect(text).not.toContain("Link hook");
  });

  it("summarizes and confirms offline plugin bundles cleanly", () => {
    expect(canApplyPluginBundle(pluginPlan())).toBe(true);
    expect(canApplyPluginBundle(pluginPlan({ steps: [pluginStep({ state: "done" })] }))).toBe(false);
    expect(canApplyPluginBundle(pluginPlan({ steps: [pluginStep({ state: "blocked" })] }))).toBe(false);
    expect(hasInstalledPlugins(pluginPlan({ steps: [pluginStep({ state: "done" })] }))).toBe(true);
    expect(hasInstalledPlugins(pluginPlan({ steps: [pluginStep({ state: "todo" })] }))).toBe(false);
    expect(pluginBundleSummary(pluginPlan({ steps: [pluginStep({ state: "blocked" })] }))).toContain("blocked");
    expect(pluginBundleSummary(pluginPlan({ steps: [pluginStep({ state: "done" })] }))).toContain("installed");

    const confirm = pluginBundleConfirmText(
      pluginPlan({
        steps: [
          pluginStep({ id: "plugin:cursor", title: "Install Cursor plugin bundle", target: "/u/.cursor/plugins/local/waylode", state: "todo" }),
          pluginStep({ id: "plugin:claude", title: "Install Claude plugin bundle", target: "/u/.claude/waylode-marketplace", state: "blocked" }),
        ],
      }),
    );
    expect(confirm).toContain("/u/.cursor/plugins/local/waylode");
    expect(confirm).not.toContain("/u/.claude/waylode-marketplace");
  });
});

describe("connect UI wiring", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const read = (rel: string) => readFileSync(join(here, "..", rel), "utf8");

  it("asks through the in-app dialog before applying, offers the backend prompt, and wires offline plugins", () => {
    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain("await askConfirm(");
    expect(panel).not.toContain("window.confirm");
    expect(panel).not.toContain("navigator.platform");
    expect(panel).toContain("Copy setup prompt");
    expect(panel).toContain("buildSetupPrompt(plan)");
    expect(panel).toContain("include_plugins");
    expect(panel).toContain("include-plugins-toggle");
    expect(panel).toContain("Offline plugin bundles");
    expect(panel).toContain("getPluginBundlePlan");
    expect(panel).toContain("applyPluginBundle");
  });

  it("is reachable from Settings, the first-run card and the wizard's done step", () => {
    expect(read("components/SettingsModal.svelte")).toContain("<AgentConnectPanel");
    expect(read("../App.svelte")).toContain('openSetupWizard("devmap", "connect")');
    const wizard = read("components/onboarding/SetupWizard.svelte");
    expect(wizard).toContain("<AgentConnectPanel");
    expect(wizard).toMatch(/Connect your agent[\s\S]*Done/);
  });

  it("words each command-check state, and a state it doesn't know as unknown", () => {
    expect(["set_up", "off", "not_set_up", "not_supported", "unknown", "constructor"].map(hostGuardWord)).toEqual([
      "Set up",
      "Off",
      "Not set up",
      "Not supported",
      "Unknown",
      "Unknown",
    ]);
  });

  it("offers the Cursor plugin update only when it is behind the setting and can be written", () => {
    const guard = (plugin_behind: boolean): HostGuard => ({
      agent: "cursor",
      label: "Cursor",
      state: "not_set_up",
      reason: "",
      plugin_behind,
    });
    const plugins = (state: ConnectAction["state"]): PluginPlan => ({
      operation: "install",
      dry_run: true,
      path_status: { status: "ok" },
      claude_profiles: [],
      steps: [{ id: "plugin:cursor", agent: "cursor", title: "", target: "", state, detail: "", commands: [] }],
    });
    expect(cursorPluginNeedsUpdate(plan({ host_guards: [guard(true)] }), plugins("todo"))).toBe(true);
    expect(cursorPluginNeedsUpdate(plan({ host_guards: [guard(true)] }), plugins("blocked"))).toBe(false);
    expect(cursorPluginNeedsUpdate(plan({ host_guards: [guard(true)] }), null)).toBe(false);
    expect(cursorPluginNeedsUpdate(plan({ host_guards: [guard(false)] }), plugins("todo"))).toBe(false);
    expect(cursorPluginNeedsUpdate(plan(), plugins("todo"))).toBe(false);
  });

  it("lists the command check per agent and rereads the plan when the setting changes", () => {
    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain("{#each plan.host_guards as guard (guard.agent)}");
    expect(panel).toContain("{hostGuardWord(guard.state)}");
    expect(panel).toContain('applyPluginBundle({ operation: "install", agents: ["cursor"] })');
    expect(panel).toContain("if (revision === seenRevision) return;");
    expect(read("components/SettingsModal.svelte")).toContain("revision={cursorGateSaves}");
  });

  it("is registered on both sides of the IPC seam", () => {
    const lib = readFileSync(join(here, "../../../src-tauri/src/lib.rs"), "utf8");
    expect(lib).toContain("cmd_agent_connect_plan,");
    expect(lib).toContain("cmd_agent_connect_apply,");
    expect(lib).toContain("cmd_plugin_bundle_plan,");
    expect(lib).toContain("cmd_plugin_bundle_apply,");
  });
});
