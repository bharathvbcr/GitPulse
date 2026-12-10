import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import WorkspaceImportModal, {
  mcpSelectionKey,
  runBatchWorkspaceImport,
} from "./WorkspaceImportModal.svelte";
import type { ImportedMcpEntry, ImportedRepoEntry } from "../../settings/platformOps";

describe("WorkspaceImportModal", () => {
  it("renders Conductor option and Import selected footer action", () => {
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain("Conductor");
    expect(body).toContain('data-testid="workspace-import-apply-btn"');
    expect(body).toContain("Import selected");
  });

  it("batch-opens selected repositories with group, activate: index === 0, and deferTrust: true", async () => {
    const repos: ImportedRepoEntry[] = [
      { path: "/work/api", name: "api", source: "vscode", group: "Platform", exists: true },
      { path: "/work/web", name: "web", source: "gitkraken", group: "Frontend", exists: true },
      { path: "/work/missing", name: "missing", source: "conductor", group: "Ops", exists: false },
    ];
    const mcps: ImportedMcpEntry[] = [
      { name: "waylode", command: "waylode-mcp", args: ["--stdio"], source: "conductor" },
      { name: "devmap", command: "devmap", args: ["mcp"], source: "cursor" },
    ];

    const openRepo = vi.fn().mockResolvedValue(true);
    const applyMcp = vi.fn().mockResolvedValue({
      saved_count: 2,
      total_count: 2,
      servers: mcps.map((m) => ({ ...m, id: mcpSelectionKey(m) })),
    });

    const result = await runBatchWorkspaceImport(repos, mcps, { openRepo, applyMcp });

    expect(applyMcp).toHaveBeenCalledTimes(1);
    expect(applyMcp).toHaveBeenCalledWith(mcps);

    expect(openRepo).toHaveBeenCalledTimes(2);
    expect(openRepo).toHaveBeenNthCalledWith(1, "/work/api", {
      group: "Platform",
      activate: true,
      deferTrust: true,
    });
    expect(openRepo).toHaveBeenNthCalledWith(2, "/work/web", {
      group: "Frontend",
      activate: false,
      deferTrust: true,
    });

    expect(result.openedCount).toBe(2);
    expect(result.savedMcpCount).toBe(2);
    expect(result.totalMcpCount).toBe(2);
    expect(result.receiptMessage).toContain("Opened 2 repositories");
    expect(result.receiptMessage).toContain("saved 2 MCP servers");
  });

  it("persists MCP servers alone without calling openRepo when no repos are selected", async () => {
    const mcps: ImportedMcpEntry[] = [
      { name: "linear", command: "npx", args: ["-y", "linear-mcp"], source: "conductor" },
    ];
    const openRepo = vi.fn().mockResolvedValue(true);
    const applyMcp = vi.fn().mockResolvedValue({
      saved_count: 1,
      total_count: 3,
      servers: [],
    });

    const result = await runBatchWorkspaceImport([], mcps, { openRepo, applyMcp });

    expect(openRepo).not.toHaveBeenCalled();
    expect(applyMcp).toHaveBeenCalledWith(mcps);
    expect(result.receiptMessage).toContain("saved 1 MCP server");
    expect(result.receiptMessage).toContain("3 total");
  });
});
