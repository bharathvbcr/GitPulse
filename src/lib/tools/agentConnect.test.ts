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
  pendingChangeCount,
  resolveAgentConnectConflict,
  resolveConflictConfirmText,
  type ConnectAction,
  type ConnectPlan,
  type PathStatus,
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
    host_guards: [
      {
        agent: "claude",
        label: "Claude Code",
        status: "hook_gated",
        badge: "Hook-gated",
        gating_label: "hook_gated",
        gated: true,
        reason: "Command gate, Signal Guard, and edit collision hooks active.",
      },
      {
        agent: "codex",
        label: "Codex",
        status: "hook_gated",
        badge: "Hook-gated",
        gating_label: "hook_gated",
        gated: true,
        reason: "PreToolUse guard hooks injected on launch.",
      },
      {
        agent: "cursor",
        label: "Cursor",
        status: "hook_gated",
        badge: "Hook-gated",
        gating_label: "hook_gated",
        gated: true,
        reason: "PreToolUse guard hooks wired in cursor-hooks.json.",
      },
      {
        agent: "antigravity",
        label: "Antigravity",
        status: "canary_gated",
        badge: "Canary-gated (Ungated)",
        gating_label: "ungated",
        gated: false,
        reason: "IDE 2.32.1 detected. PreToolUse unlocks automatically above 2.32.1 after passthrough check.",
      },
      {
        agent: "grok",
        label: "Grok",
        status: "ungated",
        badge: "Ungated",
        gating_label: "ungated",
        gated: false,
        reason: "Terminal launcher only. No native PreToolUse hook API supported.",
      },
    ],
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

  it("emits Windows-native PowerShell copy steps and PATH checks without Unix shell commands", () => {
    const winPlan = plan({
      mcp_path: "C:\\Users\\alex\\AppData\\Local\\Programs\\Waylode\\waylode-mcp.exe",
      hook_path: "C:\\Users\\alex\\AppData\\Local\\Programs\\Waylode\\waylode-hook.exe",
    });
    const text = buildSetupPrompt(winPlan, true);
    expect(text).toContain("New-Item -ItemType Directory -Force");
    expect(text).toContain("Copy-Item -LiteralPath");
    expect(text).toContain("$env:USERPROFILE\\.local\\bin\\waylode-mcp.exe");
    expect(text).toContain("$env:USERPROFILE\\.local\\bin\\waylode-hook.exe");
    expect(text).toContain("$env:PATH -split ';'");
    expect(text).toContain("$env:USERPROFILE\\.cargo\\bin\\waylode-mcp.exe");
    expect(text).not.toContain("mkdir -p ~/.local/bin");
    expect(text).not.toContain("ln -s");
    expect(text).not.toContain("echo $PATH");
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
    expect(text).toContain("~/.local/bin");

    const winText = connectConfirmText(
      plan({
        actions: [
          action({
            title: "Install waylode-mcp into %USERPROFILE%\\.local\\bin",
            target: "C:\\Users\\me\\.local\\bin\\waylode-mcp.exe",
          }),
        ],
      }),
      true,
    );
    expect(winText).toContain("%USERPROFILE%\\.local\\bin");
    expect(winText).not.toContain("~/.local/bin");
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
    // The panel copies the prompt for the plan it is showing (the effective
    // plan, which may be a refreshed one), built for the host platform.
    expect(panel).toContain("buildSetupPrompt(activePlan, isWindows)");
    expect(panel).toContain('data-testid="host-guard-badge"');
    expect(panel).toContain('data-testid="host-guard-row"');
  });

  it("is reachable from Settings, the Agents empty state, the contextual agent setup banner, the Getting started checklist and the streamlined setup wizard without a floating first-run card", () => {
    expect(read("components/SettingsModal.svelte")).toContain("<AgentConnectPanel");
    expect(read("components/AgentsView.svelte")).toContain('openSetupWizard("devmap", "connect")');
    expect(read("../App.svelte")).not.toContain("showFirstRunCard");
    expect(read("components/onboarding/GettingStartedChecklist.svelte")).toContain('openSetupWizard("devmap", "explain")');
    expect(read("components/onboarding/OptionalToolsSetupBanner.svelte")).toContain(
      'openSetupWizard("devmap", "connect")',
    );
    expect(read("components/AgentsView.svelte")).toContain("<OptionalToolsSetupBanner");
    const wizard = read("components/onboarding/SetupWizard.svelte");
    expect(wizard).toContain("<AgentConnectPanel");
    expect(wizard).toMatch(/Connect agent[\s\S]*Done/);
  });

  it("is registered on both sides of the IPC seam", () => {
    const lib = readFileSync(join(here, "../../../src-tauri/src/lib.rs"), "utf8");
    expect(lib).toContain("cmd_agent_connect_plan,");
    expect(lib).toContain("cmd_agent_connect_apply,");
    expect(lib).toContain("cmd_agent_connect_resolve_conflict,");
  });
});

describe("plugin-first, conflict resolution, and live PATH status", () => {
  it("invokes cmd_agent_connect_resolve_conflict with the agent key", async () => {
    invoke.mockResolvedValueOnce({ results: [{ id: "resolve-conflict:claude", ok: true, message: "Removed." }], plan: plan() });
    await resolveAgentConnectConflict("claude");
    expect(invoke).toHaveBeenCalledWith("cmd_agent_connect_resolve_conflict", { agent: "claude" });
  });

  it("passes claudeMcpOnly when requested", async () => {
    invoke.mockResolvedValueOnce(plan()).mockResolvedValueOnce({ results: [], plan: plan() });
    await getAgentConnectPlan(true);
    await applyAgentConnect(true);
    expect(invoke).toHaveBeenNthCalledWith(1, "cmd_agent_connect_plan", { claudeMcpOnly: true });
    expect(invoke).toHaveBeenNthCalledWith(2, "cmd_agent_connect_apply", { claudeMcpOnly: true });
  });

  it("formats conflict confirmation text with the exact removal command", () => {
    const text = resolveConflictConfirmText(
      action({
        id: "register:claude",
        kind: "resolve_conflict",
        agent: "claude",
        title: "Register with Claude Code",
        state: "blocked",
        commands: ["claude mcp remove waylode -s user"],
      }),
    );
    expect(text).toContain("claude mcp remove waylode -s user");
    expect(text).toContain("plugin registration stays intact");
  });

  it("includes live PathStatus export line and cargo shadow warning in setup prompt", () => {
    const pathStatus: PathStatus = {
      local_bin_on_path: false,
      probed: true,
      shell: "zsh",
      profile_path: "~/.zshrc",
      export_line: 'export PATH="$HOME/.local/bin:$PATH"',
      cargo_bin_shadows: true,
      cargo_shadow_warning: "~/.cargo/bin shadows ~/.local/bin",
      summary: "~/.local/bin is not on your zsh PATH.",
    };
    const text = buildSetupPrompt(plan({ path_status: pathStatus }));
    expect(text).toContain('export PATH="$HOME/.local/bin:$PATH"');
    expect(text).toContain("~/.zshrc");
    expect(text).toContain("~/.cargo/bin shadows ~/.local/bin");
  });

  it("counts pending todo actions accurately", () => {
    expect(
      pendingChangeCount(
        plan({
          actions: [
            action({ id: "a", state: "todo" }),
            action({ id: "b", state: "done" }),
            action({ id: "c", state: "blocked" }),
            action({ id: "d", state: "todo" }),
          ],
        }),
      ),
    ).toBe(2);
  });
});
