import { describe, expect, it } from "vitest";
import {
  conflictSafeMcpName,
  formatAllMcpServersJson,
  formatMcpServerJson,
  groupMigrationRepos,
  mcpSelectionKey,
  summarizeMigrationDiff,
} from "./workspaceImportMerge";
import type { MigrationPlan } from "./platformOps";

describe("settings/workspaceImportMerge", () => {
  it("generates conflict-safe MCP server names across colliding entries", () => {
    const existing = new Set<string>(["waylode"]);
    expect(conflictSafeMcpName("devmap", "claude_code", existing)).toBe("devmap");
    expect(conflictSafeMcpName("waylode", "cursor", existing)).toBe("waylode-cursor");
    existing.add("waylode-cursor");
    expect(conflictSafeMcpName("waylode", "cursor", existing)).toBe("waylode-cursor-2");
  });

  it("formats single and batched MCP JSON with conflict-safe keys", () => {
    const single = JSON.parse(
      formatMcpServerJson(
        { name: "waylode", command: "waylode-mcp", args: ["--stdio"], source: "cursor" },
        "waylode-cursor",
      ),
    );
    expect(single.mcpServers["waylode-cursor"]).toEqual({
      command: "waylode-mcp",
      args: ["--stdio"],
    });

    const all = JSON.parse(
      formatAllMcpServersJson([
        { name: "waylode", command: "waylode-mcp", args: ["--stdio"], source: "cursor" },
        { name: "waylode", command: "waylode-mcp", args: ["--read-only"], source: "codex" },
      ]),
    );
    expect(Object.keys(all.mcpServers)).toEqual(["waylode", "waylode-codex"]);
  });

  it("groups deduplicated repositories by workspace/bookmark group with Ungrouped last", () => {
    const buckets = groupMigrationRepos([
      {
        path: "/code/z",
        name: "z",
        source: "lazygit",
        group: null,
        kind: "recent",
        exists: true,
        parent_dir: "/code",
        status: "new",
        already_imported: false,
      },
      {
        path: "/code/a",
        name: "a",
        source: "gitkraken",
        group: "Core",
        kind: "workspace",
        exists: true,
        parent_dir: "/code",
        status: "new",
        already_imported: false,
      },
      {
        path: "/code/b",
        name: "b",
        source: "tower",
        group: "Apps",
        kind: "bookmark",
        exists: true,
        parent_dir: "/code",
        status: "unchanged",
        already_imported: true,
      },
    ]);
    expect(buckets.map((b) => b.group)).toEqual(["Apps", "Core", "Ungrouped"]);
  });

  it("summarizes dry-run diffs accurately for new, conflict, and unchanged selections", () => {
    const plan: MigrationPlan = {
      scanned_sources: [],
      detected_clients: [],
      repositories: [
        {
          path: "/code/new-repo",
          name: "new-repo",
          source: "gitkraken",
          group: "Work",
          kind: "workspace",
          exists: true,
          parent_dir: "/code",
          status: "new",
          already_imported: false,
        },
        {
          path: "/code/old-repo",
          name: "old-repo",
          source: "fork",
          group: null,
          kind: "bookmark",
          exists: true,
          parent_dir: "/code",
          status: "unchanged",
          already_imported: true,
        },
      ],
      parent_folders: [],
      git_profiles: [
        {
          profile: {
            id: "gk-work",
            name: "Work",
            author_name: "Ada",
            author_email: "ada@example.com",
            signing_key: null,
            ssh_key_path: "/home/ada/.ssh/id_ed25519",
            ssh_key_exists: true,
            use_ssh_agent: true,
            source: "gitkraken",
          },
          status: "new",
          already_imported: false,
        },
      ],
      mcp_servers: [
        {
          mcp: { name: "devmap", command: "devmap", args: ["mcp"], source: "codex" },
          conflict_safe_name: "devmap-codex",
          status: "conflict",
          already_imported: false,
          conflict_reason: "Renamed to avoid collision",
        },
      ],
      tier_a_targets: ["/cfg/migration/workspace-groups.json"],
      tier_b_targets: ["/cfg/security/mcp-servers.json"],
      warnings: [],
    };

    const summary = summarizeMigrationDiff(
      plan,
      new Set(["/code/new-repo", "/code/old-repo"]),
      new Set(["gk-work"]),
      new Set([mcpSelectionKey(plan.mcp_servers[0])]),
    );
    expect(summary).toEqual({
      newRepos: 1,
      unchangedRepos: 1,
      newProfiles: 1,
      unchangedProfiles: 0,
      newMcps: 0,
      conflictMcps: 1,
      unchangedMcps: 0,
      totalChanges: 3,
    });
  });
});
