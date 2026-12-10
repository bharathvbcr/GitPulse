import { describe, expect, it, vi } from "vitest";
import {
  EMPTY_PATH_REASON,
  FILE_HISTORY_REVISION,
  loadFileHistory,
  MAX_FILE_HISTORY,
} from "./fileHistory";

const entry = (i: number, overrides: Partial<{ path: string; previous_path: string; status: string }> = {}) => ({
  id: String(i).padStart(40, "0"),
  short_id: String(i).padStart(7, "0"),
  author_name: `author ${i}`,
  author_email: `author${i}@example.invalid`,
  timestamp: 1_700_000_000 - i,
  summary: `change ${i}`,
  path: overrides.path ?? "a.ts",
  previous_path: overrides.previous_path,
  status: overrides.status ?? "M",
});

function fakeInvoke(result: unknown, fail = false) {
  return vi.fn(async () => {
    if (fail) throw new Error("git log failed");
    return result;
  }) as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

describe("file history", () => {
  it("rejects an empty path without calling IPC", async () => {
    const invoke = fakeInvoke({ entries: [], has_more: false });
    expect(await loadFileHistory(invoke, "/r", "", 10)).toEqual({
      status: "unsupported",
      reason: EMPTY_PATH_REASON,
    });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("loads paths with spaces and follows renames via cmd_investigate_file_history", async () => {
    const invoke = fakeInvoke({
      entries: [
        entry(0, { path: "docs/my notes.md", previous_path: "docs/old notes.md", status: "R100" }),
        entry(1, { path: "docs/old notes.md", status: "A" }),
      ],
      has_more: true,
      truncated: false,
      truncated_reason: null,
      revision: "deadbeef",
    });

    const history = await loadFileHistory(invoke, "/r", "docs/my notes.md", 2);
    expect(invoke).toHaveBeenCalledWith("cmd_investigate_file_history", {
      repoPath: "/r",
      filePath: "docs/my notes.md",
      options: {
        revision: FILE_HISTORY_REVISION,
        max_commits: 2,
        skip: 0,
        follow: true,
      },
      cancelToken: null,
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
          path: "docs/my notes.md",
          previousPath: "docs/old notes.md",
          status: "R100",
        },
        {
          id: entry(1).id,
          author: "author 1",
          date: entry(1).timestamp * 1000,
          message: "change 1",
          path: "docs/old notes.md",
          previousPath: undefined,
          status: "A",
        },
      ],
    });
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

  it("bounds the request whatever the caller asks for", async () => {
    const invoke = fakeInvoke({ entries: [], has_more: false });
    await loadFileHistory(invoke, "/r", "a.ts", 10_000);
    await loadFileHistory(invoke, "/r", "a.ts", Number.NaN);
    const asked = vi
      .mocked(invoke)
      .mock.calls.map((call) => ((call as unknown[])[1] as { options: { max_commits: number } }).options.max_commits);
    expect(asked).toEqual([MAX_FILE_HISTORY, 1]);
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

  it("supports skip pagination past the initial page", async () => {
    const invoke = fakeInvoke({ entries: [entry(40)], has_more: false, truncated: false, truncated_reason: null });
    await loadFileHistory(invoke, "/r", "a.ts", 20, 40);
    expect(invoke).toHaveBeenCalledWith(
      "cmd_investigate_file_history",
      expect.objectContaining({
        options: expect.objectContaining({ skip: 40, max_commits: 20 }),
      }),
    );
  });

  it("surfaces a truncated walk with its reason", async () => {
    const history = await loadFileHistory(
      fakeInvoke({ entries: [entry(0)], has_more: true, truncated: true, truncated_reason: "deadline" }),
      "/r",
      "a.ts",
      5,
    );
    expect(history).toMatchObject({ status: "loaded", truncated: true, truncationReason: "deadline" });
  });
});
