import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  buildAgentSelection,
  buildGroupedConfirmText,
  buildHostMcpConfig,
  buildHubSetupPrompt,
  buildSyncAllSelections,
  canSyncAll,
  ORCHESTRATOR_SCHEMA_VERSION,
  reconcileAgentHub,
  scanAgentHub,
  type AgentHubRow,
  type AgentHubScan,
} from "./agentHub";

function makeRow(over: Partial<AgentHubRow> & { id: AgentHubRow["id"]; label: string }): AgentHubRow {
  return {
    cli_program: over.id,
    detected: true,
    status: "ready",
    plugin: { status: "none", label: "None", toggleable: false, enabled: null, actionable: false, applicable: false },
    mcp: { status: "ready", label: "Connected", toggleable: false, enabled: null, actionable: false, applicable: true },
    hooks: { status: "none", label: "None", toggleable: false, enabled: null, actionable: false, applicable: false },
    repo: { status: "ready", label: "Synced", toggleable: false, enabled: null, actionable: false, applicable: true },
    global_changes: [],
    repo_changes: [],
    protected_files: [],
    notes: [],
    can_sync: false,
    ...over,
  };
}

function makeScan(over: Partial<AgentHubScan> = {}): AgentHubScan {
  return {
    schema_version: ORCHESTRATOR_SCHEMA_VERSION,
    available: true,
    reason: "",
    mcp_path: "/Applications/Waylode.app/Contents/MacOS/waylode-mcp",
    hook_path: "/Applications/Waylode.app/Contents/MacOS/waylode-hook",
    repo_path: "/tmp/GitPulse",
    shell_path: {
      ok: false,
      shell_name: "zsh",
      local_bin_dir: "/Users/me/.local/bin",
      summary: "~/.local/bin missing in zsh",
      export_command: 'export PATH="$HOME/.local/bin:$PATH"',
      shadowed_by_cargo: false,
    },
    agents: [
      makeRow({
        id: "claude",
        label: "Claude Code",
        status: "conflicted",
        plugin: { status: "needs_sync", label: "Install waylode@waylode", toggleable: false, enabled: false, actionable: true, applicable: true },
        mcp: { status: "conflicted", label: "Remove duplicate", toggleable: false, enabled: null, actionable: true, applicable: true },
        global_changes: [
          {
            id: "plugin:claude:install",
            layer: "plugin",
            scope: "global",
            target: "claude plugin install waylode@waylode",
            badge: "+ plugin",
            detail: "Install plugin",
            blocked: false,
            commands: [],
          },
          {
            id: "mcp:claude:remove-duplicate",
            layer: "mcp",
            scope: "global",
            target: "claude mcp remove waylode -s user",
            badge: "- remove duplicate",
            detail: "Remove duplicate",
            blocked: false,
            commands: [],
          },
        ],
        can_sync: true,
      }),
      makeRow({
        id: "antigravity",
        label: "Antigravity",
        status: "needs_sync",
        plugin: { status: "ready", label: "Synced", toggleable: true, enabled: true, actionable: false, applicable: true },
        mcp: { status: "ready", label: "Plugin-managed", toggleable: false, enabled: null, actionable: false, applicable: true },
        hooks: { status: "ready", label: "PostToolUse", toggleable: false, enabled: null, actionable: false, applicable: true },
        repo_changes: [
          {
            id: "repo:antigravity:0",
            layer: "repo",
            scope: "repo",
            target: "AGENTS.md",
            badge: "~ updated",
            detail: "Update AGENTS.md",
            blocked: false,
            commands: [],
          },
        ],
        can_sync: true,
      }),
      makeRow({ id: "cursor", label: "Cursor" }),
      makeRow({ id: "codex", label: "Codex" }),
      makeRow({ id: "opencode", label: "OpenCode" }),
      makeRow({
        id: "grok",
        label: "Grok",
        status: "cli_only",
        mcp: { status: "none", label: "CLI only", toggleable: false, enabled: null, actionable: false, applicable: false },
        repo: { status: "not_applicable", label: "Not applicable", toggleable: false, enabled: null, actionable: false, applicable: false },
      }),
    ],
    agent_commands: [],
    total_global_changes: 2,
    total_repo_changes: 1,
    has_conflicts: true,
    ...over,
  };
}

beforeEach(() => invoke.mockReset());

describe("agentHub IPC client", () => {
  it("invokes versioned cmd_agent_hub_scan and cmd_agent_hub_reconcile", async () => {
    const s = makeScan();
    invoke.mockResolvedValueOnce(s).mockResolvedValueOnce({
      schema_version: ORCHESTRATOR_SCHEMA_VERSION,
      results: [],
      scan: s,
    });
    await scanAgentHub("/tmp/GitPulse");
    await reconcileAgentHub({
      schema_version: ORCHESTRATOR_SCHEMA_VERSION,
      repo_path: "/tmp/GitPulse",
      selections: [{ agent: "claude", layers: ["plugin", "mcp"] }],
    });
    expect(invoke.mock.calls.map((c) => c[0])).toEqual([
      "cmd_agent_hub_scan",
      "cmd_agent_hub_reconcile",
    ]);
  });
});

describe("agentHub selection and grouped confirmation", () => {
  it("separates Global machine changes from Repository changes in confirmation text", () => {
    const s = makeScan();
    const selections = buildSyncAllSelections(s);
    const text = buildGroupedConfirmText(s, selections);
    expect(text).toContain("Global machine changes (2):");
    expect(text).toContain("claude plugin install waylode@waylode");
    expect(text).toContain("claude mcp remove waylode -s user");
    expect(text).toContain("Repository changes — visible in git status (1):");
    expect(text).toContain("AGENTS.md");
    expect(text).toContain("Shell rc files are never edited.");
  });

  it("allows toggling repository integration off before applying", () => {
    const s = makeScan();
    const agy = s.agents.find((a) => a.id === "antigravity")!;
    expect(buildAgentSelection(agy, true, false)).toBeNull();
    expect(buildAgentSelection(agy, true, true)?.layers).toEqual(["repo"]);
    expect(canSyncAll(s)).toBe(true);
    expect(canSyncAll(makeScan({ available: false }))).toBe(false);
  });

  it("builds host MCP manifests and setup prompt", () => {
    expect(buildHostMcpConfig("opencode", "/bin/waylode-mcp")).toContain('"type": "local"');
    expect(buildHostMcpConfig("cursor", "/bin/waylode-mcp")).toContain('"type": "stdio"');
    expect(buildHubSetupPrompt(makeScan())).toContain("/Applications/Waylode.app/Contents/MacOS/waylode-mcp");
  });
});

describe("AgentSetupHub component contract", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const read = (rel: string) => readFileSync(join(here, "..", rel), "utf8");

  it("compiles cleanly with Svelte 5", () => {
    const src = read("components/AgentSetupHub.svelte");
    const result = compile(src, { filename: "AgentSetupHub.svelte", generate: "server" });
    expect(result.js.code.length).toBeGreaterThan(0);
  });

  it("uses askConfirm rather than window.confirm and is registered on both sides of IPC", () => {
    const hub = read("components/AgentSetupHub.svelte");
    expect(hub).toContain("await askConfirm(");
    expect(hub).not.toContain("window.confirm");
    expect(hub).toContain("Copy setup prompt &amp; manifests");
    expect(read("components/SettingsModal.svelte")).toContain("<AgentSetupHub");
    expect(read("components/onboarding/SetupWizard.svelte")).toContain("<AgentSetupHub");

    const lib = readFileSync(join(here, "../../../src-tauri/src/lib.rs"), "utf8");
    expect(lib).toContain("cmd_agent_hub_scan,");
    expect(lib).toContain("cmd_agent_hub_reconcile,");
  });
});
