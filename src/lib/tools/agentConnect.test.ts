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
  getAgentCliAvailability,
  getAgentConnectPlan,
  hasVerifiedAgentConnection,
  resolveDockAgentLaunchers,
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
    expect(lib).toContain("cmd_agent_cli_availability,");
  });

  it("offers a direct jump to connect in SetupWizard and renders live verification in AgentConnectPanel", () => {
    const wizard = read("components/onboarding/SetupWizard.svelte");
    expect(wizard).toContain('data-testid="setup-jump-connect"');
    expect(wizard).toContain('setWizardStep("connect")');

    const panel = read("components/AgentConnectPanel.svelte");
    expect(panel).toContain('data-testid="connect-verification"');
    expect(panel).toContain('data-testid="connect-path-probe"');
    expect(panel).toContain('data-testid="connect-mcp-health"');
    expect(panel).toContain('data-testid="connect-repo-integration-link"');
  });
});

describe("verification and launcher availability helpers", () => {
  it("queries cmd_agent_cli_availability with refresh flag", async () => {
    invoke.mockResolvedValueOnce({ launchers: [], timed_out: false });
    await getAgentCliAvailability(true);
    expect(invoke).toHaveBeenCalledWith("cmd_agent_cli_availability", { refresh: true });
  });

  it("marks verified connection only when an agent is registered and waylode-mcp health is ok", () => {
    const verifiedPlan = plan({
      actions: [action({ id: "register:claude", kind: "register", agent: "claude", state: "done" })],
      verification: {
        path_probe: {
          status: "ok",
          shell: "/bin/zsh",
          local_bin_dir: "/Users/me/.local/bin",
          local_bin_on_path: true,
          cargo_bin_shadows: false,
          shadowed_binaries: [],
          detail: "ok",
          remediation_commands: [],
        },
        mcp_health: {
          status: "ok",
          binary_path: MCP,
          protocol_version: "2024-11-05",
          server_name: "waylode",
          server_version: "0.2.0",
          latency_ms: 4,
          detail: "ok",
        },
      },
    });
    expect(hasVerifiedAgentConnection(verifiedPlan)).toBe(true);
    expect(
      hasVerifiedAgentConnection({
        ...verifiedPlan,
        verification: {
          ...verifiedPlan.verification!,
          mcp_health: { ...verifiedPlan.verification!.mcp_health, status: "failed" },
        },
      }),
    ).toBe(false);
    expect(
      hasVerifiedAgentConnection({
        ...verifiedPlan,
        actions: [action({ id: "register:claude", kind: "register", agent: "claude", state: "todo" })],
      }),
    ).toBe(false);
  });

  it("disables and labels missing CLIs in dock agent launchers", () => {
    const resolved = resolveDockAgentLaunchers(
      [
        { kind: "claude", label: "Claude" },
        { kind: "codex", label: "Codex" },
      ],
      {
        timed_out: false,
        launchers: [
          { kind: "claude", label: "Claude", program: "claude", installed: true, path: "/usr/local/bin/claude" },
          { kind: "codex", label: "Codex", program: "codex", installed: false, path: null },
        ],
      },
      "/repo/app",
      () => true,
      (kind) => `Start ${kind}`,
    );

    expect(resolved[0]).toMatchObject({ kind: "claude", disabled: false, installed: true, title: "Start claude" });
    expect(resolved[1]).toMatchObject({ kind: "codex", disabled: true, installed: false });
    expect(resolved[1].title).toContain("not installed");
    expect(resolved[1].title).toContain("Settings → Agents");
  });
});
