import { describe, expect, it } from "vitest";
import {
  deduplicateImportedRepos,
  deriveParentTrustFolders,
  formatAllMcpServersJson,
  formatImportSourceLabel,
  formatMcpServerJson,
  isRepoInsideTrustedFolder,
  resolveConflictSafeMcpNames,
} from "./workspaceImportMerge";

describe("settings/workspaceImportMerge", () => {
  it("formats human-readable labels for all desktop Git clients and editors", () => {
    expect(formatImportSourceLabel("gitkraken")).toBe("GitKraken");
    expect(formatImportSourceLabel("fork")).toBe("Fork");
    expect(formatImportSourceLabel("sublime_merge")).toBe("Sublime Merge");
    expect(formatImportSourceLabel("lazygit")).toBe("lazygit");
    expect(formatImportSourceLabel("tower")).toBe("Tower");
    expect(formatImportSourceLabel("github_desktop")).toBe("GitHub Desktop");
    expect(formatImportSourceLabel("claude_code")).toBe("Claude Code");
  });

  it("deduplicates repositories across multiple clients while preserving sources and groups", () => {
    const merged = deduplicateImportedRepos([
      {
        path: "/code/app",
        name: "app",
        source: "fork",
        group: "Core",
        exists: true,
      },
      {
        path: "/code/app/",
        name: "App",
        source: "tower",
        group: "Mobile",
        exists: true,
      },
      {
        path: "/code/docs",
        name: "docs",
        source: "lazygit",
        group: null,
        exists: false,
      },
    ]);

    expect(merged).toHaveLength(2);
    expect(merged[0]).toEqual({
      path: "/code/app",
      name: "app",
      sources: ["fork", "tower"],
      groups: ["Core", "Mobile"],
      exists: true,
    });
    expect(merged[1].sources).toEqual(["lazygit"]);
    expect(merged[1].groups).toEqual([]);
  });

  it("resolves conflict-safe MCP server names and formats single and bulk JSON", () => {
    const servers = [
      { name: "waylode", command: "waylode-mcp", args: ["--stdio"], source: "cursor" },
      { name: "waylode", command: "waylode-mcp", args: ["--read-only"], source: "codex" },
      { name: "devmap", command: "devmap", args: ["mcp"], source: "claude_code" },
    ];

    const resolved = resolveConflictSafeMcpNames(servers);
    expect(resolved.map((r) => [r.resolvedName, r.renamed])).toEqual([
      ["waylode", false],
      ["waylode-codex", true],
      ["devmap", false],
    ]);

    const single = JSON.parse(formatMcpServerJson(servers[1], resolved[1].resolvedName));
    expect(single.mcpServers["waylode-codex"]).toEqual({
      command: "waylode-mcp",
      args: ["--read-only"],
    });

    const bulk = JSON.parse(formatAllMcpServersJson(servers));
    expect(Object.keys(bulk.mcpServers)).toEqual(["waylode", "waylode-codex", "devmap"]);
  });

  it("evaluates parent folder trust status against live trusted folders", () => {
    const trusted = [
      { folder: "/code/work", granted_by: "desktop" as const, live: true },
      { folder: "/code/stale", granted_by: "desktop" as const, live: false },
    ];
    expect(isRepoInsideTrustedFolder("/code/work/api", trusted)).toBe(true);
    expect(isRepoInsideTrustedFolder("/code/stale/old", trusted)).toBe(false);
    expect(isRepoInsideTrustedFolder("/code/personal/blog", trusted)).toBe(false);

    const parents = deriveParentTrustFolders(
      [
        { path: "/code/work/api", name: "api", sources: ["fork"], groups: [], exists: true },
        { path: "/code/work/web", name: "web", sources: ["tower"], groups: [], exists: true },
        { path: "/code/personal/blog", name: "blog", sources: ["lazygit"], groups: [], exists: true },
        { path: "/code/missing/old", name: "old", sources: ["lazygit"], groups: [], exists: false },
      ],
      trusted,
    );
    expect(parents).toEqual([
      { path: "/code/work", repoCount: 2, trusted: true },
      { path: "/code/personal", repoCount: 1, trusted: false },
    ]);
  });
});
