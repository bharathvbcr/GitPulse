import { describe, expect, it, vi } from "vitest";
import { FileTreeWorkerEngine, type TreeQueryRequest } from "./fileTreeEngine";
import { FileTreeWorkerClient, type WorkerLike } from "./fileTreeWorkerClient";
import type { TreeWorkerResponse } from "./fileTree.worker";

function makeQuery(overrides: Partial<TreeQueryRequest> = {}): TreeQueryRequest {
  return {
    viewId: "v1",
    generation: 1,
    repoPath: "/repo",
    queryText: "",
    effectiveRepoPath: "/repo",
    statusFilter: "all",
    selectedExt: null,
    sortOrder: "name-asc",
    collapsed: {},
    statuses: [],
    windowStart: 0,
    windowEnd: 50,
    ...overrides,
  };
}

describe("FileTreeWorkerEngine", () => {
  it("streams 250,000 paths in batches of 10,000, updates availableExts, and slices only the requested viewport window", () => {
    const engine = new FileTreeWorkerEngine();
    const total = 250_000;
    const batchSize = 10_000;

    engine.loadStart("/repo");
    for (let start = 0; start < total; start += batchSize) {
      const batch: string[] = new Array(batchSize);
      for (let i = 0; i < batchSize; i += 1) {
        const idx = start + i;
        const dir = `pkg${String(Math.floor(idx / 1000)).padStart(3, "0")}`;
        const ext = idx % 3 === 0 ? "ts" : idx % 3 === 1 ? "rs" : "md";
        batch[i] = `${dir}/file_${String(idx).padStart(6, "0")}.${ext}`;
      }
      const done = start + batchSize >= total;
      const ack = engine.loadBatch("/repo", batch, done);
      expect(ack.totalFiles).toBe(start + batchSize);
      expect(ack.done).toBe(done);

      // Progressive rendering: after the very first batch, root folders are queryable.
      if (start === 0) {
        const firstRes = engine.queryTree(
          makeQuery({
            generation: 1,
            collapsed: { pkg000: true, pkg001: true },
            windowStart: 0,
            windowEnd: 20,
          }),
        );
        expect(firstRes.streaming).toBe(true);
        expect(firstRes.totalRows).toBeGreaterThan(0);
        expect(firstRes.rows.length).toBeLessThanOrEqual(20);
      }
    }

    const res = engine.queryTree(makeQuery({ generation: 2, windowStart: 100, windowEnd: 140 }));
    expect(res.streaming).toBe(false);
    expect(res.listedFileCount).toBe(250_000);
    expect(res.filteredFileCount).toBe(250_000);
    expect(res.rows.length).toBe(40);
    expect(res.windowStart).toBe(100);
    expect(res.availableExts).toEqual([".ts", ".rs", ".md"]);
    // parentIndex is precomputed on every row so ARIA navigation works on a windowed slice.
    for (const row of res.rows) {
      expect(typeof row.parentIndex).toBe("number");
    }

    // Viewport scroll fetches a new slice without rebuilding the tree.
    const scrolled = engine.getWindow({
      viewId: "v1",
      generation: 3,
      windowStart: 200_000,
      windowEnd: 200_030,
    });
    expect(scrolled.rows.length).toBe(30);
    expect(scrolled.totalRows).toBe(res.totalRows);
  });

  it("executes fileQuery grammar filters and evicts indexes on retainOnly (tab close)", () => {
    const engine = new FileTreeWorkerEngine();
    engine.setPaths("/repo-a", ["src/a.ts", "src/b.rs", "docs/readme.md"]);
    engine.setPaths("/repo-b", ["pkg/index.ts"]);

    const filtered = engine.queryTree(
      makeQuery({ repoPath: "/repo-a", effectiveRepoPath: "/repo-a", queryText: "ext:rs" }),
    );
    expect(filtered.filteredFileCount).toBe(1);
    expect(filtered.rows.some((r) => r.kind === "file" && r.path === "src/b.rs")).toBe(true);

    expect(engine.searchPaths({ repoPath: "/repo-a", query: "readme", limit: 10 })).toEqual([
      "docs/readme.md",
    ]);

    engine.retainOnly(["/repo-b"]);
    expect(engine.searchPaths({ repoPath: "/repo-a", query: "", limit: 10 })).toEqual([]);
    expect(engine.searchPaths({ repoPath: "/repo-b", query: "index", limit: 10 })).toEqual([
      "pkg/index.ts",
    ]);
  });

  it("supports generation-ID cancellation and degrades to an explicit error with restart() recovery on worker crash", async () => {
    let created = 0;
    let activeMock: WorkerLike | null = null;
    const posted: Array<{ id: number; type: string }> = [];

    const client = new FileTreeWorkerClient(() => {
      created += 1;
      const mock: WorkerLike = {
        onmessage: null,
        onerror: null,
        onmessageerror: null,
        postMessage(message: unknown) {
          posted.push(message as { id: number; type: string });
        },
        terminate: vi.fn(),
      };
      activeMock = mock;
      return mock;
    });

    // Generation-ID cancellation: fire gen 1 then gen 2 before gen 1 responds.
    const p1 = client.queryTree(makeQuery({ generation: 1 }));
    const p2 = client.queryTree(makeQuery({ generation: 2 }));
    expect(posted.length).toBe(2);

    const mock = activeMock!;
    const mkResp = (id: number, generation: number): TreeWorkerResponse => ({
      id,
      ok: true,
      result: {
        generation,
        windowStart: 0,
        rows: [],
        totalRows: 0,
        filteredFileCount: 0,
        listedFileCount: 0,
        filterTruncated: false,
        availableExts: [],
        allCollapsed: false,
        queryError: null,
        streaming: false,
      },
    });
    mock.onmessage?.({ data: mkResp(posted[0].id, 1) } as MessageEvent<TreeWorkerResponse>);
    mock.onmessage?.({ data: mkResp(posted[1].id, 2) } as MessageEvent<TreeWorkerResponse>);

    // Stale generation 1 resolves to null; generation 2 resolves with payload.
    expect(await p1).toBeNull();
    expect((await p2)?.generation).toBe(2);

    // Crash simulation: onerror rejects pending promise and sets error.
    const crashCall = client.queryTree(makeQuery({ generation: 3 }));
    mock.onerror?.({ message: "Worker OOM" } as ErrorEvent);
    await expect(crashCall).rejects.toThrow("Worker OOM");
    expect(client.error?.message).toContain("Worker OOM");

    // Restart clears error and spawns a fresh worker on next call.
    client.restart();
    expect(client.error).toBeNull();
    const afterRestart = client.queryTree(makeQuery({ generation: 4 }));
    expect(created).toBe(2);
    const lastPosted = posted.at(-1)!;
    activeMock!.onmessage?.({
      data: mkResp(lastPosted.id, 4),
    } as MessageEvent<TreeWorkerResponse>);
    expect((await afterRestart)?.generation).toBe(4);
  });
});
