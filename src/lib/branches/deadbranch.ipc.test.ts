import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

const { invoke } = await import("../ipc/invoke");
const { deadbranchListBackups, deadbranchScan, deadbranchScanPage } = await import("./deadbranch");
const invokeMock = vi.mocked(invoke);

beforeEach(() => invokeMock.mockReset());

// Clean and restore are repoStore mutations (repoStore.deadbranchClean and
// deadbranchRestore, tested in repoStore.test.ts), not IPC wrappers.
describe("the deadbranch IPC wrappers", () => {
  it("scans with config and optional pageSize, forwarding null when omitted", async () => {
    invokeMock.mockResolvedValue({ branches: [], scan_id: "dbscan-1", total_matching: 0, offset: 0, limit: 100, has_more: false });
    await deadbranchScan("/r");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_deadbranch_scan", {
      repoPath: "/r",
      config: null,
      pageSize: null,
    });
    const config = { days_threshold: 30, include_remote: true };
    await deadbranchScan("/r", config, 50);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_deadbranch_scan", {
      repoPath: "/r",
      config,
      pageSize: 50,
    });
  });

  it("fetches a scan page with offset, limit, and trimmed optional search query", async () => {
    invokeMock.mockResolvedValue({
      scan_id: "dbscan-1",
      branches: [],
      total_matching: 120,
      offset: 100,
      limit: 100,
      has_more: false,
    });
    await deadbranchScanPage("dbscan-1", 100, 100);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_deadbranch_scan_page", {
      scanId: "dbscan-1",
      offset: 100,
      limit: 100,
      query: null,
    });

    await deadbranchScanPage("dbscan-1", 0, 50, "  feature/oauth  ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_deadbranch_scan_page", {
      scanId: "dbscan-1",
      offset: 0,
      limit: 50,
      query: "feature/oauth",
    });

    await deadbranchScanPage("dbscan-1", 0, 50, "   ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_deadbranch_scan_page", {
      scanId: "dbscan-1",
      offset: 0,
      limit: 50,
      query: null,
    });
  });

  it("lists backups for the repository", async () => {
    invokeMock.mockResolvedValue([{ path: "/b/1" }]);
    await expect(deadbranchListBackups("/r")).resolves.toEqual([{ path: "/b/1" }]);
    expect(invokeMock).toHaveBeenCalledWith("cmd_deadbranch_list_backups", { repoPath: "/r" });
  });
});
