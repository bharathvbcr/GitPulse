import { describe, expect, it, vi } from "vitest";
import { fileHistoryQuery, loadFileHistory, MAX_FILE_HISTORY } from "./fileHistory";

const row = (i: number, extra: { path_at_commit?: string } = {}) => ({
  id: String(i).padStart(40, "0"),
  author_name: `author ${i}`,
  timestamp: 1_700_000_000 - i,
  summary: `change ${i}`,
  ...extra,
});

function fakeInvoke(result: unknown, fail = false) {
  return vi.fn(async () => {
    if (fail) throw new Error("git log failed");
    return result;
  }) as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

describe("file history", () => {
  it("asks the graph for the file's rename-following history, quoting paths with spaces", () => {
    expect(fileHistoryQuery("src/routes/[id]/+page.svelte")).toBe(
      "path:src/routes/[id]/+page.svelte follow:true",
    );
    expect(fileHistoryQuery("docs/my notes.md")).toBe('path:"docs/my notes.md" follow:true');
    expect(fileHistoryQuery('docs/say "hi".md')).toBe('path:"docs/say \\"hi\\".md" follow:true');
    expect(fileHistoryQuery("")).toBeNull();
  });

  it("loads paths with spaces and returns empty list for empty path without invoking", async () => {
    const invoke = fakeInvoke({ rows: [row(0, { path_at_commit: "docs/old notes.md" })], has_more: false });
    const history = await loadFileHistory(invoke, "/r", "docs/my notes.md", 10);
    expect(invoke).toHaveBeenCalledWith("cmd_get_commit_graph", {
      repoPath: "/r",
      maxCommits: 10,
      query: 'path:"docs/my notes.md" follow:true',
      revision: "HEAD",
      skip: 0,
    });
    expect(history).toEqual({
      status: "loaded",
      hasMore: false,
      commits: [
        {
          id: row(0).id,
          author: "author 0",
          date: row(0).timestamp * 1000,
          message: "change 0",
          pathAtCommit: "docs/old notes.md",
        },
      ],
    });

    const emptyInvoke = fakeInvoke({ rows: [] });
    expect(await loadFileHistory(emptyInvoke, "/r", "", 10)).toEqual({
      status: "loaded",
      commits: [],
      hasMore: false,
    });
    expect(emptyInvoke).not.toHaveBeenCalled();
  });

  it("maps rows newest first, forwards skip offset, and says when older commits were left out", async () => {
    const invoke = fakeInvoke({ rows: [row(0), row(1)], has_more: true });
    const history = await loadFileHistory(invoke, "/r", "a.ts", 2, 20);
    expect(invoke).toHaveBeenCalledWith("cmd_get_commit_graph", {
      repoPath: "/r",
      maxCommits: 2,
      query: "path:a.ts follow:true",
      // From HEAD: with no revision the graph walks every branch and tag,
      // listing changes that were never part of this file's past.
      revision: "HEAD",
      skip: 20,
    });
    expect(history).toEqual({
      status: "loaded",
      hasMore: true,
      commits: [
        { id: row(0).id, author: "author 0", date: row(0).timestamp * 1000, message: "change 0" },
        { id: row(1).id, author: "author 1", date: row(1).timestamp * 1000, message: "change 1" },
      ],
    });
  });

  it("caps an oversized answer and reports it as more", async () => {
    const history = await loadFileHistory(fakeInvoke({ rows: [row(0), row(1), row(2)], has_more: false }), "/r", "a.ts", 2);
    expect(history).toMatchObject({ status: "loaded", hasMore: true });
    if (history.status === "loaded") expect(history.commits).toHaveLength(2);
  });

  it("bounds the request whatever the caller asks for", async () => {
    const invoke = fakeInvoke({ rows: [] });
    await loadFileHistory(invoke, "/r", "a.ts", 10_000, -5);
    await loadFileHistory(invoke, "/r", "a.ts", Number.NaN, Number.NaN);
    const asked = vi.mocked(invoke).mock.calls.map((call) => (call as unknown[])[1] as { maxCommits: number; skip: number });
    expect(asked.map((a) => a.maxCommits)).toEqual([MAX_FILE_HISTORY, 1]);
    expect(asked.map((a) => a.skip)).toEqual([0, 0]);
  });

  it("keeps a failed read distinct from a file with no history", async () => {
    expect(await loadFileHistory(fakeInvoke({ rows: [] }), "/r", "a.ts", 5)).toEqual({ status: "loaded", commits: [], hasMore: false });
    const failed = await loadFileHistory(fakeInvoke(null, true), "/r", "a.ts", 5);
    expect(failed.status).toBe("error");
  });
});
