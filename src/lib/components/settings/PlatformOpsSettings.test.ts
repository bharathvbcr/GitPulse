import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import WorkspaceImportModal, {
  deduplicateImportedRepos,
  formatAllMcpServersJson,
  formatMcpServerJson,
  importDiscoveredGroups,
  normalizeImportRepoPath,
  openImportedRepos,
  writeClipboardText,
} from "./WorkspaceImportModal.svelte";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";
import type { WorkspaceImportPreview } from "../../settings/platformOps";
import { formatError } from "../../ui/formatError";

const workspaceImportModalSource = readFileSync(
  new URL("./WorkspaceImportModal.svelte", import.meta.url),
  "utf8",
);

const OVERLAPPING_PREVIEW: WorkspaceImportPreview = {
  scanned_sources: [
    "~/.config/Code/User/globalStorage/storage.json",
    "~/.gitkraken/profiles/work/config",
    "~/.cursor/mcp.json",
    "~/.claude.json",
  ],
  repositories: [
    {
      path: "/Users/dev/code/repo-a",
      name: "Alpha",
      source: "vscode",
      group: "team",
      exists: true,
    },
    {
      path: "/Users/dev/code/repo-a/",
      name: "repo-a",
      source: "claude_code",
      group: null,
      exists: true,
    },
    {
      path: "/Users/dev/code/repo-b",
      name: "repo-b",
      source: "vscode",
      group: null,
      exists: true,
    },
    {
      path: "/Users/dev/code/repo-b",
      name: "repo-b",
      source: "gitkraken",
      group: "Work",
      exists: true,
    },
    {
      path: "/Users/dev/code/missing-repo",
      name: "missing-repo",
      source: "cursor",
      group: "Archive",
      exists: false,
    },
  ],
  mcp_servers: [
    {
      name: "waylode",
      command: "waylode-mcp",
      args: ["--stdio"],
      source: "cursor",
    },
    {
      name: "waylode",
      command: "waylode-mcp",
      args: ["--stdio", "--verbose"],
      source: "claude_code",
    },
    {
      name: "devmap",
      command: "devmap",
      args: ["mcp"],
      source: "claude_code",
    },
  ],
  warnings: [],
};

describe("Settings Wave-3 Platform Ops & Custom Launchers UI", () => {
  it("renders WorkspaceImportModal when open", () => {
    expect(render(WorkspaceImportModal, { props: { isOpen: false } }).body).not.toContain(
      'data-testid="workspace-import-modal"',
    );
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain("Import from Cursor / VS Code / GitKraken");
    expect(body).toContain('data-testid="workspace-import-scan-btn"');
  });

  it("compiles WorkspaceImportModal without Svelte 5 warnings", () => {
    const { warnings } = compile(workspaceImportModalSource, {
      generate: "client",
      filename: "WorkspaceImportModal.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders overlapping repository paths without duplicate-key crashes and shows merged badges, groups, and MCP copy buttons", () => {
    const { body } = render(WorkspaceImportModal, {
      props: {
        isOpen: true,
        initialPreview: OVERLAPPING_PREVIEW,
      },
    });

    // 5 raw entries deduplicate into 3 unique paths
    expect(body).toContain("Discovered Repositories (3)");
    expect(body.match(/data-testid="imported-repo-row"/g)?.length).toBe(3);

    // Merged source badges and preserved group chips
    expect(body).toContain("Alpha");
    expect(body).toContain("vscode");
    expect(body).toContain("claude_code");
    expect(body).toContain("gitkraken");
    expect(body).toContain('data-testid="imported-repo-group"');
    expect(body).toContain("team");
    expect(body).toContain("Work");

    // Bulk actions and missing-repo handling
    expect(body).toContain('data-testid="open-selected-repos-btn"');
    expect(body).toContain('data-testid="import-groups-workspaces-btn"');
    expect(body).toContain("Missing");

    // Missing repo checkbox is disabled
    expect(body).toMatch(
      /data-testid="imported-repository-checkbox"[^>]*disabled[^>]*aria-label="Select missing-repo"|aria-label="Select missing-repo"[^>]*disabled/,
    );

    // MCP copy actions
    expect(body).toContain("Discovered MCP Servers (3)");
    expect(body).toContain('data-testid="copy-all-mcp-json-btn"');
    expect(body).toContain("Copy all MCP JSON");
    expect(body.match(/data-testid="copy-mcp-json-btn"/g)?.length).toBe(3);
    expect(body).toContain("Copy JSON");
  });

  it("deduplicates repositories by normalized path and preserves first non-empty group", () => {
    expect(normalizeImportRepoPath("/Users/dev/code/repo-a///")).toBe("/Users/dev/code/repo-a");
    expect(normalizeImportRepoPath("/")).toBe("/");
    expect(normalizeImportRepoPath("C:\\")).toBe("C:\\");

    const merged = deduplicateImportedRepos(OVERLAPPING_PREVIEW.repositories);
    expect(merged).toEqual([
      {
        key: "/Users/dev/code/repo-a",
        path: "/Users/dev/code/repo-a",
        name: "Alpha",
        sources: ["vscode", "claude_code"],
        group: "team",
        exists: true,
      },
      {
        key: "/Users/dev/code/repo-b",
        path: "/Users/dev/code/repo-b",
        name: "repo-b",
        sources: ["vscode", "gitkraken"],
        group: "Work",
        exists: true,
      },
      {
        key: "/Users/dev/code/missing-repo",
        path: "/Users/dev/code/missing-repo",
        name: "missing-repo",
        sources: ["cursor"],
        group: "Archive",
        exists: false,
      },
    ]);
  });

  it("preserves groups on single and bulk open and passes activate: false for all except last", async () => {
    const merged = deduplicateImportedRepos(OVERLAPPING_PREVIEW.repositories);

    // Single open preserves group and does not pass activate: false
    const singleOpen = vi.fn(async () => true);
    const singleOpened = await openImportedRepos([merged[0]], singleOpen);
    expect(singleOpened).toEqual(["/Users/dev/code/repo-a"]);
    expect(singleOpen).toHaveBeenCalledTimes(1);
    expect(singleOpen).toHaveBeenCalledWith("/Users/dev/code/repo-a", { group: "team" });

    // Bulk open skips missing repos and passes activate: false for every item except the last
    const bulkOpen = vi.fn(async () => true);
    const bulkOpened = await openImportedRepos(merged, bulkOpen);
    expect(bulkOpened).toEqual(["/Users/dev/code/repo-a", "/Users/dev/code/repo-b"]);
    expect(bulkOpen).toHaveBeenCalledTimes(2);
    expect(bulkOpen).toHaveBeenNthCalledWith(1, "/Users/dev/code/repo-a", {
      group: "team",
      activate: false,
    });
    expect(bulkOpen).toHaveBeenNthCalledWith(2, "/Users/dev/code/repo-b", {
      group: "Work",
    });
  });

  it("imports discovered groups as durable workspaces after reading all existing workspace pages", async () => {
    const merged = deduplicateImportedRepos(OVERLAPPING_PREVIEW.repositories);
    const listWorkspacesFn = vi
      .fn()
      .mockResolvedValueOnce({
        items: [{ id: "ws-1", name: "Existing", position: 1000 }],
        next_cursor: "page-2",
      })
      .mockResolvedValueOnce({
        items: [{ id: "ws-2", name: "Work", position: 2000 }],
        next_cursor: null,
      });
    const importTabGroupsFn = vi.fn(async (plans, existing) => ({
      created: [{ name: plans[0].name, repositories: plans[0].paths.length }],
      skipped: [{ name: existing[1].name, reason: "A workspace with this name already exists." }],
      failed: [],
    }));

    const report = await importDiscoveredGroups(merged, {
      listWorkspacesFn: listWorkspacesFn as never,
      importTabGroupsFn: importTabGroupsFn as never,
    });

    expect(listWorkspacesFn).toHaveBeenCalledTimes(2);
    expect(listWorkspacesFn).toHaveBeenNthCalledWith(1, undefined);
    expect(listWorkspacesFn).toHaveBeenNthCalledWith(2, "page-2");
    expect(importTabGroupsFn).toHaveBeenCalledTimes(1);
    // Only existing repos with groups ("team" and "Work") are included; "Archive" (exists: false) is skipped
    expect(importTabGroupsFn).toHaveBeenCalledWith(
      [
        { name: "team", color: "", paths: ["/Users/dev/code/repo-a"] },
        { name: "Work", color: "", paths: ["/Users/dev/code/repo-b"] },
      ],
      [
        { id: "ws-1", name: "Existing", position: 1000 },
        { id: "ws-2", name: "Work", position: 2000 },
      ],
    );
    expect(report.created).toEqual([{ name: "team", repositories: 1 }]);
    expect(report.skipped).toHaveLength(1);
  });

  it("formats single and bulk MCP JSON snippets without key collisions and surfaces clipboard errors", async () => {
    const single = JSON.parse(formatMcpServerJson(OVERLAPPING_PREVIEW.mcp_servers[0]));
    expect(single).toEqual({
      mcpServers: {
        waylode: {
          command: "waylode-mcp",
          args: ["--stdio"],
        },
      },
    });

    const all = JSON.parse(formatAllMcpServersJson(OVERLAPPING_PREVIEW.mcp_servers));
    expect(all).toEqual({
      mcpServers: {
        "waylode-cursor": {
          command: "waylode-mcp",
          args: ["--stdio"],
        },
        "waylode-claude_code": {
          command: "waylode-mcp",
          args: ["--stdio", "--verbose"],
        },
        devmap: {
          command: "devmap",
          args: ["mcp"],
        },
      },
    });

    const writeText = vi.fn(async () => {});
    await writeClipboardText(formatMcpServerJson(OVERLAPPING_PREVIEW.mcp_servers[2]), {
      clipboard: { writeText },
    });
    expect(writeText).toHaveBeenCalledTimes(1);

    // Clipboard write failures reject cleanly for inline formatError display
    await expect(
      writeClipboardText("{}", {
        clipboard: {
          writeText: async () => {
            throw new Error("Clipboard permission denied");
          },
        },
      }),
    ).rejects.toThrow("Clipboard permission denied");

    try {
      await writeClipboardText("{}", {
        clipboard: null,
        fallbackCopy: async () => false,
      });
      expect.unreachable("expected clipboard unavailability error");
    } catch (err) {
      expect(formatError(err)).toContain("Clipboard is unavailable");
    }
  });

  it("renders CustomLaunchersEditor for tools.json profiles", () => {
    const { body } = render(CustomLaunchersEditor, { props: { active: false } });
    expect(body).toContain('data-testid="custom-launchers-editor"');
    expect(body).toContain('data-testid="launcher-id-input"');
    expect(body).toContain('data-testid="launcher-binary-input"');
    expect(body).toContain('data-testid="custom-launchers-save-btn"');
  });

  it("renders 1-click Redacted Diagnostics Bundle exporter", () => {
    const { body } = render(DiagnosticsBundleCard, { props: { compact: false } });
    expect(body).toContain('data-testid="diagnostics-bundle-card"');
    expect(body).toContain('data-testid="export-diagnostics-bundle-btn"');
    expect(body).toContain("dc-redact");
  });
});
