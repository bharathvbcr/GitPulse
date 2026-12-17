import { describe, expect, it, vi } from "vitest";
import { createComposerInput } from "./composerInput.svelte";
import type { RepoFileListing } from "../files/types";

function listing(files: string[], overrides: Partial<RepoFileListing> = {}): RepoFileListing {
  return {
    files,
    truncated: false,
    total_count: files.length,
    ...overrides,
  };
}

describe("createComposerInput", () => {
  it("sets filesError loudly when listRepoFiles rejects instead of failing silently", async () => {
    const listFiles = vi.fn().mockRejectedValueOnce(new Error("permission denied"));
    const input = createComposerInput({ listFiles, peekListing: () => null });

    await input.ensureFiles("/repo/a");

    expect(listFiles).toHaveBeenCalledWith("/repo/a", { force: false });
    expect(input.filesLoading).toBe(false);
    expect(input.filesError).toContain("permission denied");
    expect(input.files).toEqual([]);
  });

  it("exposes filesTruncated and filesTotalCount for bounded listings", async () => {
    const listFiles = vi
      .fn()
      .mockResolvedValueOnce(listing(["src/a.ts", "zzz/b.ts"], { truncated: true, total_count: 200_001 }));
    const input = createComposerInput({ listFiles, peekListing: () => null });

    await input.ensureFiles("/repo/large");

    expect(input.files).toEqual(["src/a.ts", "zzz/b.ts"]);
    expect(input.filesError).toBeNull();
    expect(input.filesTruncated).toBe(true);
    expect(input.filesTotalCount).toBe(200_001);
  });

  it("retries with force=true and clears filesError on recovery", async () => {
    const listFiles = vi
      .fn()
      .mockRejectedValueOnce(new Error("transient failure"))
      .mockResolvedValueOnce(listing(["README.md"]));
    const input = createComposerInput({ listFiles, peekListing: () => null });

    await input.ensureFiles("/repo/a");
    expect(input.filesError).toContain("transient failure");

    await input.retryFiles("/repo/a");
    expect(listFiles).toHaveBeenNthCalledWith(2, "/repo/a", { force: true });
    expect(input.filesError).toBeNull();
    expect(input.files).toEqual(["README.md"]);
  });

  it("ignores stale rejections after switching repositories", async () => {
    let rejectFirst!: (err: Error) => void;
    const firstPromise = new Promise<RepoFileListing>((_, reject) => {
      rejectFirst = reject;
    });
    const listFiles = vi
      .fn()
      .mockReturnValueOnce(firstPromise)
      .mockResolvedValueOnce(listing(["b.ts"]));
    const input = createComposerInput({ listFiles, peekListing: () => null });

    const pending = input.ensureFiles("/repo/first");
    input.syncRepo("/repo/second");
    await input.ensureFiles("/repo/second");
    rejectFirst(new Error("stale error"));
    await pending;

    expect(input.filesError).toBeNull();
    expect(input.files).toEqual(["b.ts"]);
  });
});
