// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildWorkspaceImportApplyRequest,
  detectMcpConflicts,
  IMPORT_SOURCE_OPTIONS,
  mcpEntryKey,
  mcpStoredSummary,
  PICKED_SOURCES_NOTE,
  suggestedMcpRename,
  WIZARD_STEPS,
} from "./workspaceImportWizard";
import type { ImportedMcpEntry } from "./platformOps";
import type { ImportRow } from "./workspaceImportRun";

describe("workspaceImportWizard", () => {
  it("exposes all four wizard steps and all eleven clients", () => {
    expect(WIZARD_STEPS.map((s) => s.step)).toEqual([1, 2, 3, 4]);
    const values = IMPORT_SOURCE_OPTIONS.map((o) => o.value);
    for (const expected of [
      "cursor",
      "vscode",
      "gitkraken",
      "claude",
      "codex",
      "tower",
      "fork",
      "sublime_merge",
      "github_desktop",
      "conductor",
      "t3_code",
    ]) {
      expect(values).toContain(expected);
    }
    // Its list has no reader yet, so it is not offered.
    expect(values).not.toContain("orca");
    const [picked = ""] = PICKED_SOURCES_NOTE.split(" are read only when you pick them.");
    for (const tool of ["GitHub Desktop", "Sublime Merge", "Tower", "Fork", "Conductor", "T3 Code"]) {
      expect(picked).toContain(tool);
    }
    expect(IMPORT_SOURCE_OPTIONS[0]!.label).toBe("All sources (5 tools)");
  });

  it("detects existing and in-batch MCP name conflicts and defaults to skip", () => {
    const mcps: ImportedMcpEntry[] = [
      { name: "waylode", command: "waylode-mcp", args: ["--stdio"], source: "cursor", redacted: false },
      { name: "devmap", command: "devmap", args: ["mcp"], source: "claude_code", redacted: false },
      { name: "devmap", command: "devmap", args: ["mcp"], source: "codex", redacted: true },
    ];
    const selected = new Set(mcps.map(mcpEntryKey));
    const conflicts = detectMcpConflicts(mcps, selected, ["waylode"], {});

    expect(conflicts.get(mcpEntryKey(mcps[0]!))).toEqual({
      conflictsWith: "existing",
      effectiveName: "waylode",
      policy: "skip",
    });
    expect(conflicts.has(mcpEntryKey(mcps[1]!))).toBe(false);
    expect(conflicts.get(mcpEntryKey(mcps[2]!))).toEqual({
      conflictsWith: "batch",
      effectiveName: "devmap",
      policy: "skip",
    });
  });

  it("says that stored MCP definitions are not started or given to an agent", () => {
    const text = mcpStoredSummary([{ name: "waylode" }, { name: "devmap" }]);
    expect(text).toContain("Stored 2 MCP server definitions: waylode, devmap.");
    expect(text).toContain("does not start these servers, and no agent gets them");
    expect(mcpStoredSummary([{ name: "waylode" }])).toContain("Stored 1 MCP server definition: waylode.");
  });

  it("builds apply requests honoring rename overrides and repository groups", () => {
    const repos: ImportRow[] = [
      {
        path: "/code/app",
        name: "app",
        exists: true,
        sources: ["tower"],
        groups: [{ id: "/bookmarks.plist#Platform", name: "Platform" }],
      },
    ];
    const mcp: ImportedMcpEntry = {
      name: "waylode",
      command: "waylode-mcp",
      args: ["--read-only"],
      source: "codex",
      redacted: false,
    };
    const key = mcpEntryKey(mcp);
    const rename = suggestedMcpRename(mcp);
    expect(rename).toBe("waylode-codex");

    const req = buildWorkspaceImportApplyRequest(repos, [mcp], {
      [key]: { policy: "rename", targetName: rename },
    });
    expect(req).toEqual({
      repositories: [
        {
          path: "/code/app",
          name: "app",
          group: "Platform",
          group_id: "/bookmarks.plist#Platform",
        },
      ],
      mcp_servers: [
        {
          name: "waylode",
          target_name: "waylode-codex",
          command: "waylode-mcp",
          args: ["--read-only"],
          source: "codex",
          on_conflict: "rename",
        },
      ],
    });
  });
});
