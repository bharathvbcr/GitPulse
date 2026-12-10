import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import {
  DEFAULT_MCP_FAMILY_SETTINGS,
  MCP_FAMILIES,
  computeLineDiff,
  formatEnvLines,
  mergeImportedMcpServer,
  parseEnvLines,
  validateRuleRelPath,
  validateUserPrompt,
} from "./agentHub";
import TurnCheckpointsSetting from "../components/settings/TurnCheckpointsSetting.svelte";
import AgentRulesTab from "../components/settings/AgentRulesTab.svelte";
import McpFamiliesSetting from "../components/settings/McpFamiliesSetting.svelte";
import McpServersEditor from "../components/settings/McpServersEditor.svelte";
import McpPromptsTab from "../components/settings/McpPromptsTab.svelte";
import SettingsModal from "../components/SettingsModal.svelte";
import { matchSettings } from "../ui/settingsCatalog";
import { SETTINGS_GROUPS } from "../ui/settingsGroups";

describe("agentHub pure helpers", () => {
  it("computes line diffs accurately for unchanged, added, and removed lines", () => {
    expect(computeLineDiff("a\nb", "a\nb")).toEqual([]);
    expect(computeLineDiff("a\nb", "a\nc\nb")).toEqual([
      { kind: "context", text: "a" },
      { kind: "add", text: "c" },
      { kind: "context", text: "b" },
    ]);
    expect(computeLineDiff("old\nkeep", "keep\nnew")).toEqual([
      { kind: "remove", text: "old" },
      { kind: "context", text: "keep" },
      { kind: "add", text: "new" },
    ]);
  });

  it("validates only CLAUDE.md, AGENTS.md, and .cursor/rules/*.mdc", () => {
    expect(validateRuleRelPath("CLAUDE.md")).toBeNull();
    expect(validateRuleRelPath("AGENTS.md")).toBeNull();
    expect(validateRuleRelPath(".cursor/rules/devmap.mdc")).toBeNull();
    expect(validateRuleRelPath("../CLAUDE.md")).not.toBeNull();
    expect(validateRuleRelPath(".cursor/rules/../evil.mdc")).not.toBeNull();
    expect(validateRuleRelPath(".cursor/rules/sub/a.mdc")).not.toBeNull();
    expect(validateRuleRelPath("README.md")).not.toBeNull();
  });

  it("merges imported MCP servers without clobbering existing env vars", () => {
    const existing = [
      { name: "fs", command: "old-cmd", args: ["--old"], env: { API_KEY: "keep" } },
    ];
    const updated = mergeImportedMcpServer(existing, {
      name: "fs",
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-filesystem"],
      source: "cursor",
    });
    expect(updated).toEqual([
      {
        name: "fs",
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-filesystem"],
        env: { API_KEY: "keep" },
      },
    ]);
    const appended = mergeImportedMcpServer(updated, {
      name: "browser",
      command: "node",
      args: ["server.js"],
      source: "claude",
    });
    expect(appended.map((s) => s.name)).toEqual(["browser", "fs"]);
  });

  it("validates custom MCP prompts and blocks built-in collisions", () => {
    const builtins = [
      "waylode_preflight",
      "waylode_collision_triage",
      "waylode_handoff",
      "waylode_session_brief",
    ];
    expect(
      validateUserPrompt(
        {
          name: "team_handoff",
          title: "Team Handoff",
          description: "Shift handoff",
          template: "Summarize {{branch}}",
          arguments: [{ name: "branch", description: "Branch", required: true }],
        },
        [],
        builtins,
      ),
    ).toBeNull();

    expect(
      validateUserPrompt(
        { name: "waylode_preflight", title: "", description: "", template: "x", arguments: [] },
        [],
        builtins,
      ),
    ).toContain("conflicts with a built-in");

    expect(
      validateUserPrompt(
        { name: "gitpulse_handoff", title: "", description: "", template: "x", arguments: [] },
        [],
        builtins,
      ),
    ).toContain("conflicts with a built-in");

    expect(
      validateUserPrompt(
        { name: "bad name!", title: "", description: "", template: "x", arguments: [] },
        [],
        builtins,
      ),
    ).toContain("1–64 ASCII");
  });

  it("parses and formats env lines cleanly", () => {
    const parsed = parseEnvLines("FOO=bar\n# comment\nBAZ=qux=1\n");
    expect(parsed).toEqual({ FOO: "bar", BAZ: "qux=1" });
    expect(formatEnvLines(parsed)).toBe("BAZ=qux=1\nFOO=bar");
  });
});

describe("Agents hub 4-tab UI and defaults", () => {
  it("keeps turn_checkpoints and McpFamilySettings.awake off by default", () => {
    expect(DEFAULT_MCP_FAMILY_SETTINGS.awake).toBe(false);
    expect(MCP_FAMILIES).toHaveLength(7);

    const cp = render(TurnCheckpointsSetting, { props: { active: false } }).body;
    expect(cp).toContain('data-testid="turn-checkpoints-setting"');
    expect(cp).toContain('aria-checked="false"');

    const families = render(McpFamiliesSetting, { props: { active: false } }).body;
    expect(families).toContain('data-testid="mcp-families-setting"');
    for (const key of ["devmap", "tasks", "terminal", "worktrees", "insights", "browser", "awake"]) {
      expect(families).toContain(`data-testid="mcp-family-${key}"`);
    }
    const awakeChunk = families.slice(families.indexOf('data-testid="mcp-family-awake"'));
    expect(awakeChunk).toContain('aria-checked="false"');
  });

  it("renders Rules, MCP Servers, and Prompts tab components", () => {
    const rules = render(AgentRulesTab, { props: { active: false, repoPath: null } }).body;
    expect(rules).toContain('data-testid="agent-rules-tab"');
    expect(rules).toContain("CLAUDE.md");
    expect(rules).toContain("AGENTS.md");
    expect(rules).toContain(".cursor/rules/*.mdc");

    const servers = render(McpServersEditor, { props: { active: false, repoPath: null } }).body;
    expect(servers).toContain('data-testid="mcp-servers-editor"');
    expect(servers).toContain(".mcp.json");

    const prompts = render(McpPromptsTab, { props: { active: false } }).body;
    expect(prompts).toContain('data-testid="mcp-prompts-tab"');
    expect(prompts).toContain('data-testid="prompt-save-btn"');
  });

  it("replaces the 11 stacked Agents groups with 4 tabs and preserves search across all 4 tabs", () => {
    const agentGroups = SETTINGS_GROUPS.filter((g) => g.section === "agents");
    expect(agentGroups.map((g) => g.label)).toEqual(["Config", "Rules", "MCP", "Prompts"]);

    const body = render(SettingsModal, { props: { isOpen: true } }).body;
    expect(body).toContain('data-testid="agents-hub-tabs"');
    expect(body).toContain('data-testid="agents-tab-config"');
    expect(body).toContain('data-testid="agents-tab-rules"');
    expect(body).toContain('data-testid="agents-tab-mcp"');
    expect(body).toContain('data-testid="agents-tab-prompts"');

    // Search matches entries across all 4 tabs
    expect(matchSettings("turn checkpoints").settings).toContain("turn-checkpoints");
    expect(matchSettings("CLAUDE.md").settings).toContain("agent-rules");
    expect(matchSettings("awake").settings).toContain("mcp-families");
    expect(matchSettings(".mcp.json").settings).toContain("mcp-servers");
    expect(matchSettings("prompts").settings).toContain("mcp-prompts");
  });
});
