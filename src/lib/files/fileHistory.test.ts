// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { loadFileHistory, MAX_FILE_HISTORY } from "./fileHistory";

const entry = (i: number, over: Record<string, unknown> = {}) => ({
  commit_id: String(i).padStart(40, "0"),
  author: `author ${i}`,
  timestamp: 1_700_000_000 - i,
  summary: `change ${i}`,
  path: "a.ts",
  previous_path: null,
  change: "modified",
  additions: 1,
  deletions: 1,
  ...over,
});

function fakeInvoke(result: unknown, fail = false) {
  return vi.fn(async () => {
    if (fail) throw new Error("git log failed");
    return result;
  }) as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

describe("file history", () => {
  it("lists a path with spaces back through its rename, each commit at its own name", async () => {
    const invoke = fakeInvoke({
      entries: [entry(0, { path: "docs/new notes.md", change: "renamed", previous_path: "docs/old [1].md" }), entry(1, { path: "docs/old [1].md" })],
      has_more: true,
    });
    const history = await loadFileHistory(invoke, "/r", "docs/new notes.md", 2);
    expect(invoke).toHaveBeenCalledWith("cmd_get_file_history", { repoPath: "/r", filePath: "docs/new notes.md", limit: 2 });
    expect(history).toEqual({
      status: "loaded",
      hasMore: true,
      commits: [
        { id: entry(0).commit_id, author: "author 0", date: entry(0).timestamp * 1000, message: "change 0", path: "docs/new notes.md", renamedFrom: "docs/old [1].md" },
        { id: entry(1).commit_id, author: "author 1", date: entry(1).timestamp * 1000, message: "change 1", path: "docs/old [1].md", renamedFrom: null },
      ],
    });
  });

  it("starts a copied file at the commit that copied it", async () => {
    const invoke = fakeInvoke({
      entries: [entry(0, { path: "copy.ts" }), entry(1, { path: "copy.ts", change: "copied", previous_path: "a.ts" }), entry(2)],
      has_more: true,
    });
    const history = await loadFileHistory(invoke, "/r", "copy.ts", 5);
    expect(history).toMatchObject({ status: "loaded", hasMore: false, commits: [{ id: entry(0).commit_id }, { id: entry(1).commit_id, renamedFrom: null }] });
    if (history.status === "loaded") expect(history.commits).toHaveLength(2);
  });

  it("caps an oversized answer and reports it as more", async () => {
    const history = await loadFileHistory(fakeInvoke({ entries: [entry(0), entry(1), entry(2)], has_more: false }), "/r", "a.ts", 2);
    expect(history).toMatchObject({ status: "loaded", hasMore: true });
    if (history.status === "loaded") expect(history.commits).toHaveLength(2);
  });

  it("bounds the request whatever the caller asks for", async () => {
    const invoke = fakeInvoke({ entries: [] });
    await loadFileHistory(invoke, "/r", "a.ts", 10_000);
    await loadFileHistory(invoke, "/r", "a.ts", Number.NaN);
    const asked = vi.mocked(invoke).mock.calls.map((call) => (call as unknown[])[1] as { limit: number });
    expect(asked.map((a) => a.limit)).toEqual([MAX_FILE_HISTORY, 1]);
  });

  it("keeps a failed read distinct from a file with no history", async () => {
    expect(await loadFileHistory(fakeInvoke({ entries: [] }), "/r", "a.ts", 5)).toEqual({ status: "loaded", commits: [], hasMore: false });
    const failed = await loadFileHistory(fakeInvoke(null, true), "/r", "a.ts", 5);
    expect(failed.status).toBe("error");
  });
});
