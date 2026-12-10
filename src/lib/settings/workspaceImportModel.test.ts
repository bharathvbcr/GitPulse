import { describe, expect, it, vi } from "vitest";
import {
  batchOpenImportedRepos,
  buildConflictChoices,
  buildDefaultConflictResolutions,
  conflictResolutionKey,
  groupImportedRepos,
} from "./workspaceImportModel";
import type { ImportedRepoEntry, WorkspaceImportPlan } from "./platformOps";

describe("workspaceImportModel", () => {
  it("groups discovered repositories by parsed workspace group with Ungrouped last", () => {
    const repos: ImportedRepoEntry[] = [
      { path: "/code/misc", name: "misc", source: "cursor", group: null, exists: true },
      { path: "/code/beta", name: "beta", source: "vscode", group: "Platform", exists: true },
      { path: "/code/alpha", name: "alpha", source: "conductor", group: "Core", exists: true },
      { path: "/code/gamma", name: "gamma", source: "vscode", group: "Platform", exists: true },
    ];
    const buckets = groupImportedRepos(repos);
    expect(buckets.map((b) => b.label)).toEqual(["Core", "Platform", "Ungrouped"]);
    expect(buckets[1].repos.map((r) => r.name)).toEqual(["beta", "gamma"]);
  });

  it("defaults every MCP server collision to Skip and serializes chosen conflict resolutions", () => {
    const plan: WorkspaceImportPlan = {
      warnings: [],
      targets: [
        {
          target: "claude_code",
          target_label: "Claude Code",
          config_path: "/home/dev/.claude.json",
          exists: true,
          blocked: false,
          warning: null,
          items: [
            {
              name: "github",
              command: "npx",
              args: ["-y", "github-mcp"],
              source: "cursor",
              action: "conflict",
              existing_command: "old-github",
              suggested_rename: "github-cursor",
              reason: "Collision",
            },
            {
              name: "linear",
              command: "npx",
              args: ["linear-mcp"],
              source: "conductor",
              action: "add",
              existing_command: null,
              suggested_rename: null,
              reason: null,
            },
          ],
        },
        {
          target: "codex",
          target_label: "Codex",
          config_path: "/home/dev/.codex/config.toml",
          exists: true,
          blocked: false,
          warning: null,
          items: [
            {
              name: "github",
              command: "npx",
              args: ["-y", "github-mcp"],
              source: "cursor",
              action: "conflict",
              existing_command: "old-codex",
              suggested_rename: "github-cursor",
              reason: "Collision",
            },
          ],
        },
      ],
    };

    const defaults = buildDefaultConflictResolutions(plan);
    const claudeKey = conflictResolutionKey("claude_code", { name: "github", source: "cursor" });
    const codexKey = conflictResolutionKey("codex", { name: "github", source: "cursor" });
    expect(defaults[claudeKey]).toBe("skip");
    expect(defaults[codexKey]).toBe("skip");

    const choices = buildConflictChoices(plan, {
      ...defaults,
      [claudeKey]: "rename",
      [codexKey]: "overwrite",
    });
    expect(choices).toEqual([
      {
        target: "claude_code",
        server_name: "github",
        source: "cursor",
        resolution: "rename",
        rename_to: "github-cursor",
      },
      {
        target: "codex",
        server_name: "github",
        source: "cursor",
        resolution: "overwrite",
        rename_to: null,
      },
    ]);
  });

  it("batch-opens selected repositories with parsed group, first-tab activation, and deferTrust=true", async () => {
    const openRepo = vi.fn().mockResolvedValue(true);
    const repos: ImportedRepoEntry[] = [
      { path: "/code/a", name: "a", source: "vscode", group: "TeamA", exists: true },
      { path: "/code/b", name: "b", source: "conductor", group: "Core", exists: true },
      { path: "/code/c", name: "c", source: "cursor", group: null, exists: true },
    ];

    const summary = await batchOpenImportedRepos(repos, { openRepo });
    expect(summary).toEqual({ opened: 3, failed: [] });
    expect(openRepo).toHaveBeenCalledTimes(3);
    expect(openRepo).toHaveBeenNthCalledWith(1, "/code/a", {
      group: "TeamA",
      activate: true,
      deferTrust: true,
    });
    expect(openRepo).toHaveBeenNthCalledWith(2, "/code/b", {
      group: "Core",
      activate: false,
      deferTrust: true,
    });
    expect(openRepo).toHaveBeenNthCalledWith(3, "/code/c", {
      group: null,
      activate: false,
      deferTrust: true,
    });
  });
});
