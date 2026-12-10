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
  getAgentConnectPlan,
  type ConnectAction,
  type ConnectPlan,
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

function plan(over: Partial<ConnectPlan> = {}): ConnectPlan {
  return {
    available: true,
    reason: "",
    mcp_path: MCP,
    hook_path: HOOK,
    claude_hooks_active: false,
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

  it("puts Claude Code plugin install in the primary Claude step before verification", () => {
    const text = buildSetupPrompt(plan());
    expect(text).toContain(CLAUDE_PLUGIN_MARKETPLACE_ADD);
    expect(text).toContain(CLAUDE_PLUGIN_INSTALL);
    expect(CLAUDE_PLUGIN_INSTALL).toBe("claude plugin install waylode@waylode");
    const step2 = text.indexOf("2. Connect each agent host");
    const step3 = text.indexOf("3. Verify it is registered:");
    const marketplaceIdx = text.indexOf(CLAUDE_PLUGIN_MARKETPLACE_ADD);
    const installIdx = text.indexOf(CLAUDE_PLUGIN_INSTALL);
    expect(step2).toBeGreaterThan(-1);
    expect(marketplaceIdx).toBeGreaterThan(step2);
    expect(installIdx).toBeGreaterThan(marketplaceIdx);
    expect(installIdx).toBeLessThan(step3);
    expect(text).not.toContain("Optional, only if I say yes: Waylode's Claude Code plugin");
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

  it("reports active Claude hooks, warns on MCP-only Claude, and does not call a blocked plan connected", () => {
    expect(connectSummary(plan({ actions: [action({ state: "blocked" })] }))).toContain("left alone");
    expect(
      connectSummary(plan({ claude_hooks_active: true, actions: [action({ state: "done" })] })),
    ).toBe("Connected. Claude Code plugin hooks are active.");
    expect(
      connectSummary(plan({ claude_hooks_active: false, actions: [action({ state: "done" })] })),
    ).toBe("Connected via MCP only; Claude Code plugin hooks are not active.");
    expect(
      connectSummary(
        plan({ agents_found: ["codex"], claude_hooks_active: false, actions: [action({ state: "done" })] }),
      ),
    ).toBe("Connected. Nothing to change.");
    expect(connectSummary(plan({ available: false, reason: "no binary" }))).toBe("no binary");
  });

  it("confirms with every pending action including plugin install and dedup, and skips blocked ones", () => {
    const text = connectConfirmText(
      plan({
        actions: [
          action({}),
          action({
            id: "plugin:claude",
            kind: "plugin",
            agent: "claude",
            title: "Install Waylode plugin for Claude Code",
            target: `${CLAUDE_PLUGIN_MARKETPLACE_ADD} && ${CLAUDE_PLUGIN_INSTALL}`,
          }),
          action({
            id: "cleanup-duplicate:claude",
            kind: "register",
            agent: "claude",
            title: "Remove duplicate 'waylode' MCP entry from Claude Code",
            target: "claude mcp remove waylode -s user",
          }),
          action({ id: "link:waylode-hook", title: "Link hook", target: "/h", state: "blocked" }),
        ],
      }),
    );
    expect(text).toContain("/Users/me/.local/bin/waylode-mcp");
    expect(text).toContain(CLAUDE_PLUGIN_INSTALL);
    expect(text).toContain("claude mcp remove waylode -s user");
    expect(text).not.toContain("Link hook");
  });
});

describe("connect UI wiring", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const read = (rel: string) => readFileSync(join(here, "..", rel), "utf8");

  it("asks through the in-app dialog before applying, renders Claude plugin hook status, and offers the prompt", () => {
    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain("await askConfirm(");
    expect(panel).not.toContain("window.confirm");
    expect(panel).toContain("Copy setup prompt");
    expect(panel).toContain("buildSetupPrompt(plan");
    expect(panel).toContain('data-testid="claude-plugin-status"');
    expect(panel).toContain("plan.claude_hooks_active");
    expect(panel).toContain("waylode-hook");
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
});
