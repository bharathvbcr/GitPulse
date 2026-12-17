import { afterEach, describe, expect, it, vi } from "vitest";
import type { RepoFileSearchResult } from "../files/repoListing";
import {
  MAVI_FILE_SEARCH_DELAY_MS,
  scheduleComposerFileSearch,
  type ComposerFileSearchState,
} from "./composerFileSearch";

afterEach(() => {
  vi.useRealTimers();
});

describe("Mavi @ mention composer file search", () => {
  it("sets filesError explicitly when repoListing search rejects instead of swallowing the failure", async () => {
    vi.useFakeTimers();
    const search = vi.fn().mockRejectedValueOnce(new Error("catalog unavailable"));
    const states: ComposerFileSearchState[] = [];

    scheduleComposerFileSearch(
      { repoPath: "/r/monorepo", query: "needle", priorityPaths: ["src/touched.ts"] },
      (state) => states.push(state),
      { search },
    );

    expect(states.at(-1)).toMatchObject({ filesLoading: true, filesError: null });
    await vi.advanceTimersByTimeAsync(MAVI_FILE_SEARCH_DELAY_MS);

    expect(search).toHaveBeenCalledWith("/r/monorepo", "needle", {
      limit: 12,
      priorityPaths: ["src/touched.ts"],
    });
    expect(states.at(-1)).toMatchObject({
      files: [],
      filesLoading: false,
      filesTruncated: false,
    });
    expect(states.at(-1)?.filesError).toContain("catalog unavailable");
  });

  it("surfaces matches and partial-index truncation flags on success", async () => {
    vi.useFakeTimers();
    const response: RepoFileSearchResult = {
      files: ["src/touched.ts", "packages/a/needle.ts"],
      total_matches: 42,
      truncated: true,
      catalog_truncated: true,
    };
    const search = vi.fn().mockResolvedValueOnce(response);
    const states: ComposerFileSearchState[] = [];

    scheduleComposerFileSearch(
      { repoPath: "/r/monorepo", query: "needle", priorityPaths: ["src/touched.ts"] },
      (state) => states.push(state),
      { search },
    );
    await vi.advanceTimersByTimeAsync(MAVI_FILE_SEARCH_DELAY_MS);

    expect(states.at(-1)).toEqual({
      files: ["src/touched.ts", "packages/a/needle.ts"],
      filesLoading: false,
      filesError: null,
      filesTruncated: true,
      catalogTruncated: true,
    });
  });

  it("cancels stale in-flight queries when a newer query starts", async () => {
    vi.useFakeTimers();
    let resolveFirst!: (val: RepoFileSearchResult) => void;
    const firstPromise = new Promise<RepoFileSearchResult>((resolve) => {
      resolveFirst = resolve;
    });
    const search = vi
      .fn()
      .mockReturnValueOnce(firstPromise)
      .mockResolvedValueOnce({
        files: ["src/newer.ts"],
        total_matches: 1,
        truncated: false,
        catalog_truncated: false,
      });

    const states: ComposerFileSearchState[] = [];
    const cancelFirst = scheduleComposerFileSearch(
      { repoPath: "/r/monorepo", query: "old" },
      (state) => states.push(state),
      { search },
    );
    await vi.advanceTimersByTimeAsync(MAVI_FILE_SEARCH_DELAY_MS);

    cancelFirst();
    scheduleComposerFileSearch(
      { repoPath: "/r/monorepo", query: "new" },
      (state) => states.push(state),
      { search },
    );
    await vi.advanceTimersByTimeAsync(MAVI_FILE_SEARCH_DELAY_MS);

    resolveFirst({
      files: ["src/stale.ts"],
      total_matches: 1,
      truncated: false,
      catalog_truncated: false,
    });
    await vi.runAllTimersAsync();

    expect(states.at(-1)?.files).toEqual(["src/newer.ts"]);
  });
});
