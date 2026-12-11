import { describe, expect, it, vi } from "vitest";
import { loadFileHistory, MAX_FILE_HISTORY_PAGE } from "./fileHistory";

const entry = (i: number, over: Record<string, unknown> = {}) => ({
  id: String(i).padStart(40, "0"),
  author_name: `author ${i}`,
  author_email: `author${i}@example.com`,
  timestamp: 1_700_000_000 - i,
  summary: `change ${i}`,
  path: "a.ts",
  ...over,
});

function fakeInvoke(result: unknown, fail = false) {
  return vi.fn(async () => {
    if (fail) throw new Error("git log failed");
    return result;
  }) as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

describe("file history", () => {
  it("loads paths with spaces and preserves historical rename paths", async () => {
    const invoke = fakeInvoke({
      entries: [
        entry(0, { path: "docs/new notes.md", renamed_from: "docs/old notes.md" }),
        entry(1, { path: "docs/old notes.md" }),
      ],
      has_more: true,
    });
    const history = await loadFileHistory(invoke, "/r", "docs/new notes.md", 20, 0);
    expect(invoke).toHaveBeenCalledWith("cmd_get_file_history", {
      repoPath: "/r",
      filePath: "docs/new notes.md",
      revision: "HEAD",
      skip: 0,
      limit: 20,
    });
    expect(history).toEqual({
      status: "loaded",
      hasMore: true,
      commits: [
        {
          id: entry(0).id,
          author: "author 0",
          date: entry(0).timestamp * 1000,
          message: "change 0",
          path: "docs/new notes.md",
          renamedFrom: "docs/old notes.md",
        },
        {
          id: entry(1).id,
          author: "author 1",
          date: entry(1).timestamp * 1000,
          message: "change 1",
          path: "docs/old notes.md",
        },
      ],
    });
  });

  it("supports skip pagination past the initial page", async () => {
    const invoke = fakeInvoke({ entries: [entry(2)], has_more: false });
    const history = await loadFileHistory(invoke, "/r", "a.ts", 20, 40);
    expect(invoke).toHaveBeenCalledWith("cmd_get_file_history", {
      repoPath: "/r",
      filePath: "a.ts",
      revision: "HEAD",
      skip: 40,
      limit: 20,
    });
    expect(history).toMatchObject({ status: "loaded", hasMore: false });
  });

  it("caps an oversized answer and reports it as more", async () => {
    const history = await loadFileHistory(
      fakeInvoke({ entries: [entry(0), entry(1), entry(2)], has_more: false }),
      "/r",
      "a.ts",
      2,
    );
    expect(history).toMatchObject({ status: "loaded", hasMore: true });
    if (history.status === "loaded") expect(history.commits).toHaveLength(2);
  });

  it("bounds the request page size whatever the caller asks for", async () => {
    const invoke = fakeInvoke({ entries: [], has_more: false });
    await loadFileHistory(invoke, "/r", "a.ts", 10_000);
    await loadFileHistory(invoke, "/r", "a.ts", Number.NaN);
    const asked = vi.mocked(invoke).mock.calls.map((call) => (call as unknown[])[1] as { limit: number });
    expect(asked.map((a) => a.limit)).toEqual([MAX_FILE_HISTORY_PAGE, 1]);
  });

  it("keeps a failed read distinct from a file with no history", async () => {
    expect(await loadFileHistory(fakeInvoke({ entries: [], has_more: false }), "/r", "a.ts", 5)).toEqual({
      status: "loaded",
      commits: [],
      hasMore: false,
    });
    const failed = await loadFileHistory(fakeInvoke(null, true), "/r", "a.ts", 5);
    expect(failed.status).toBe("error");
  });
});
