// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  applyImportedPortableSettings,
  buildWorkspaceImportApplyRequest,
  detectMcpConflicts,
  IMPORT_SOURCE_OPTIONS,
  mcpEntryKey,
  mcpStoredSummary,
  PICKED_SOURCES_NOTE,
  suggestedMcpRename,
  WIZARD_STEPS,
} from "./workspaceImportWizard";
import type { ImportedMcpEntry, ImportedSessionEntry, ImportedSettingEntry } from "./platformOps";
import type { ImportRow } from "./workspaceImportRun";
import { interfaceStore } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";

describe("workspaceImportWizard", () => {
  it("exposes all four wizard steps and all twelve clients including Orca", () => {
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
      "orca",
    ]) {
      expect(values).toContain(expected);
    }
    const [picked = ""] = PICKED_SOURCES_NOTE.split(" are read only when you pick them.");
    for (const tool of ["GitHub Desktop", "Sublime Merge", "Tower", "Fork", "Conductor", "T3 Code", "Orca"]) {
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

  it("says that stored MCP definitions are disabled until opted in from Mavi", () => {
    const text = mcpStoredSummary([{ name: "waylode" }, { name: "devmap" }]);
    expect(text).toContain("Stored 2 MCP server definitions: waylode, devmap.");
    expect(text).toContain("stored disabled in Waylode's own tools.json");
    expect(mcpStoredSummary([{ name: "waylode" }])).toContain("Stored 1 MCP server definition: waylode.");
  });

  it("builds apply requests honoring rename overrides, groups, settings, and sessions", () => {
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
    const setting: ImportedSettingEntry = {
      source: "vscode",
      source_key: "editor.tabSize",
      target_key: "tabWidth",
      label: "Tab width",
      value: 2,
    };
    const session: ImportedSessionEntry = {
      id: "sess-1",
      source: "claude_code",
      title: "Fix migration tests",
      repo_path: "/code/app",
      updated_at_ms: 1700000000000,
      turn_count: 2,
      preview_excerpt: "user: Fix migration tests",
      transcript_body: "user: Fix migration tests\n\nassistant: Done.",
      redacted: false,
    };
    const key = mcpEntryKey(mcp);
    const rename = suggestedMcpRename(mcp);
    expect(rename).toBe("waylode-codex");

    const req = buildWorkspaceImportApplyRequest(
      repos,
      [mcp],
      { [key]: { policy: "rename", targetName: rename } },
      [setting],
      [session],
    );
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
          enabled: false,
        },
      ],
      settings: [{ source: "vscode", source_key: "editor.tabSize", target_key: "tabWidth", value: 2 }],
      sessions: [
        {
          id: "sess-1",
          source: "claude_code",
          title: "Fix migration tests",
          repo_path: "/code/app",
          updated_at_ms: 1700000000000,
          turn_count: 2,
          preview_excerpt: "user: Fix migration tests",
          transcript_body: "user: Fix migration tests\n\nassistant: Done.",
        },
      ],
    });
  });

  it("applies only allowlisted portable settings and ignores security/trust keys", () => {
    const applied = applyImportedPortableSettings([
      { target_key: "theme", value: "light", source: "vscode" },
      { target_key: "tabWidth", value: 2, source: "vscode" },
      { target_key: "diffWordWrap", value: true, source: "cursor" },
      { target_key: "trustedFolders", value: ["/tmp"], source: "vscode" },
      { target_key: "maviMcpActions", value: true, source: "cursor" },
      { target_key: "protectionMode", value: "off", source: "orca" },
    ]);

    expect(applied).toEqual(["theme", "tabWidth", "diffWordWrap"]);
    expect(get(themeStore)).toBe("light");
    expect(get(interfaceStore).tabWidth).toBe(2);
    expect(get(interfaceStore).diffWordWrap).toBe(true);
  });
});
