import { beforeEach, describe, expect, it } from "vitest";
import {
  armDiffReturnRestore,
  clearDiffReturnBookmark,
  consumeDiffReturnRestore,
  DIFF_RETURN_BOOKMARK_TTL_MS,
  DIFF_RETURN_RESTORE_TTL_MS,
  readDiffReturnBookmark,
  saveDiffReturnBookmark,
} from "./returnBookmark";

beforeEach(() => {
  clearDiffReturnBookmark();
});

describe("returnBookmark", () => {
  it("saves a bookmark and restores viewMode and scroll offsets for the matching repo and file", () => {
    saveDiffReturnBookmark(
      {
        repoPath: "/repo",
        sourceTab: "history",
        sourceSection: "diff",
        filePath: "src/lib/components/DiffViewer.svelte",
        commitId: null,
        isStaged: false,
        unifiedScroll: 420,
        splitScroll: 180,
        viewMode: "split",
      },
      1_000,
    );

    const saved = readDiffReturnBookmark("/repo", 2_000);
    expect(saved).toMatchObject({
      repoPath: "/repo",
      sourceTab: "history",
      sourceSection: "diff",
      filePath: "src/lib/components/DiffViewer.svelte",
      unifiedScroll: 420,
      splitScroll: 180,
      viewMode: "split",
    });

    // Wrong repository does not see the bookmark.
    expect(readDiffReturnBookmark("/other", 2_000)).toBeNull();

    const armed = armDiffReturnRestore("/repo", 3_000);
    expect(armed?.filePath).toBe("src/lib/components/DiffViewer.svelte");
    expect(readDiffReturnBookmark("/repo", 3_000)).toBeNull();

    // Wrong file does not consume the pending restore.
    expect(consumeDiffReturnRestore("/repo", "src/other.ts", null, 3_500)).toBeNull();

    // Matching file consumes it once.
    const restored = consumeDiffReturnRestore(
      "/repo",
      "src/lib/components/DiffViewer.svelte",
      null,
      3_500,
    );
    expect(restored).toMatchObject({
      unifiedScroll: 420,
      splitScroll: 180,
      viewMode: "split",
    });
    expect(
      consumeDiffReturnRestore("/repo", "src/lib/components/DiffViewer.svelte", null, 3_600),
    ).toBeNull();
  });

  it("expires abandoned bookmarks and armed restores past their TTL", () => {
    saveDiffReturnBookmark(
      {
        repoPath: "/repo",
        sourceTab: "history",
        sourceSection: "diff",
        filePath: "src/a.ts",
        commitId: null,
        isStaged: false,
        unifiedScroll: 200,
        splitScroll: 0,
        viewMode: "unified",
      },
      1_000,
    );
    expect(readDiffReturnBookmark("/repo", 1_000 + DIFF_RETURN_BOOKMARK_TTL_MS + 1)).toBeNull();

    saveDiffReturnBookmark(
      {
        repoPath: "/repo",
        sourceTab: "history",
        sourceSection: "diff",
        filePath: "src/a.ts",
        commitId: "abc123",
        isStaged: false,
        unifiedScroll: 300,
        splitScroll: 0,
        viewMode: "unified",
      },
      2_000,
    );
    expect(armDiffReturnRestore("/repo", 2_500)).not.toBeNull();
    expect(
      consumeDiffReturnRestore("/repo", null, "abc123", 2_500 + DIFF_RETURN_RESTORE_TTL_MS + 1),
    ).toBeNull();
  });
});
