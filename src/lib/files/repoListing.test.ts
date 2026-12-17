import { readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import { filesUnder } from "../stores/sourceScan";
import {
  createRepoListing,
  listFolderFiles,
  MAX_CACHED_LISTINGS,
  releaseListingsOfClosedTabs,
} from "./repoListing";

const invokeMock = vi.mocked(invoke);

beforeEach(() => {
  invokeMock.mockReset();
});

function rig(initialKey: string | null = "k1") {
  const calls: string[] = [];
  const state = { key: initialKey as string | null, fail: false, files: ["a.ts", "b.ts"] };
  const listing = createRepoListing({
    fetch: async (repoPath) => {
      calls.push(repoPath);
      if (state.fail) throw new Error("listing refused");
      return state.files;
    },
    keyFor: () => state.key,
  });
  return { listing, calls, state };
}

describe("repository file listing owner", () => {
  it("serves a held listing without asking the backend again", async () => {
    const { listing, calls } = rig();
    const first = await listing.list("/r/a");
    expect(listing.peek("/r/a")).toBe(first);
    expect(await listing.list("/r/a")).toBe(first);
    expect(calls).toEqual(["/r/a"]);
  });

  it("joins a caller that asks while the read is in flight", async () => {
    const { listing, calls } = rig();
    const [one, two] = await Promise.all([listing.list("/r/a"), listing.list("/r/a")]);
    expect(one).toBe(two);
    expect(calls).toHaveLength(1);
  });

  it("reads again when what the listing depends on changed, and not before", async () => {
    const { listing, calls, state } = rig();
    await listing.list("/r/a");
    state.key = "k2";
    expect(listing.peek("/r/a")).toBeNull();
    state.files = ["a.ts", "b.ts", "new.ts"];
    expect(await listing.list("/r/a")).toEqual(["a.ts", "b.ts", "new.ts"]);
    expect(calls).toHaveLength(2);
  });

  it("never keeps a failed read: the error reaches the caller and the next ask reads again", async () => {
    const { listing, calls, state } = rig();
    state.fail = true;
    await expect(listing.list("/r/a")).rejects.toThrow("listing refused");
    expect(listing.peek("/r/a")).toBeNull();
    state.fail = false;
    expect(await listing.list("/r/a")).toEqual(["a.ts", "b.ts"]);
    expect(calls).toHaveLength(2);
  });

  it("force reads again under the same key", async () => {
    const { listing, calls } = rig();
    await listing.list("/r/a");
    await listing.list("/r/a", { force: true });
    expect(calls).toHaveLength(2);
  });

  it("does not hold a repository it cannot key", async () => {
    const { listing, calls } = rig(null);
    await listing.list("/r/other");
    await listing.list("/r/other");
    expect(calls).toHaveLength(2);
    expect(listing.peek("/r/other")).toBeNull();
  });

  it("invalidate forgets one repository or all", async () => {
    const { listing } = rig();
    await listing.list("/r/a");
    await listing.list("/r/b");
    listing.invalidate("/r/a");
    expect(listing.peek("/r/a")).toBeNull();
    expect(listing.peek("/r/b")).not.toBeNull();
    listing.invalidate();
    expect(listing.peek("/r/b")).toBeNull();
  });

  it("holds at most MAX_CACHED_LISTINGS repositories, dropping the oldest", async () => {
    const { listing } = rig();
    const repos = Array.from({ length: MAX_CACHED_LISTINGS + 1 }, (_, i) => `/r/${i}`);
    for (const repo of repos) await listing.list(repo);
    expect(listing.peek(repos[0])).toBeNull();
    expect(listing.peek(repos[repos.length - 1])).not.toBeNull();
  });
});

describe("listings of closed tabs", () => {
  it("are dropped when the tab closes; open tabs keep theirs", async () => {
    const { listing } = rig();
    const tabs = writable({ openTabs: [{ path: "/r/a" }, { path: "/r/b" }] });
    const stop = releaseListingsOfClosedTabs(listing, tabs);
    await listing.list("/r/a");
    await listing.list("/r/b");
    tabs.set({ openTabs: [{ path: "/r/a" }] });
    expect(listing.peek("/r/b")).toBeNull();
    expect(listing.peek("/r/a")).not.toBeNull();
    stop();
  });

  it("are left alone by a publish that did not change the tab list", async () => {
    const { listing } = rig();
    const openTabs = [{ path: "/r/a" }];
    const tabs = writable({ openTabs });
    const stop = releaseListingsOfClosedTabs(listing, tabs);
    await listing.list("/r/gone");
    tabs.set({ openTabs });
    expect(listing.peek("/r/gone")).not.toBeNull();
    stop();
  });
});

describe("one owner for repository file catalog IPC commands", () => {
  it.each(["cmd_list_repo_files", "cmd_list_repo_dir", "cmd_search_repo_files"])(
    "no other source file invokes %s directly",
    (command) => {
      const src = join(dirname(fileURLToPath(import.meta.url)), "..");
      const askers = filesUnder(
        src,
        (name) => (name.endsWith(".ts") || name.endsWith(".svelte")) && !name.endsWith(".test.ts"),
      )
        .filter((file) => readFileSync(file, "utf8").includes(command))
        .map((file) => relative(src, file));
      expect(askers).toEqual([join("files", "repoListing.ts")]);
    },
  );
});

describe("directory-slice listing and server-side search", () => {
  it("caches per-directory pages, clamps limit to 500, and drops them on invalidate or tab close", async () => {
    const dirCalls: Array<{ repoPath: string; prefix: string; cursor: number; limit: number; force: boolean }> = [];
    const searchCalls: Array<{ repoPath: string; query: string; limit: number; priorityPaths?: readonly string[] }> = [];
    let key: string | null = "k1";
    let failDir = false;
    let failSearch = false;

    const listing = createRepoListing({
      fetch: async () => [],
      fetchDir: async (repoPath, prefix, cursor, limit, force) => {
        dirCalls.push({ repoPath, prefix, cursor, limit, force });
        if (failDir) throw new Error("catalog build failed");
        return {
          prefix,
          entries: [{ name: "src", path: prefix ? `${prefix}/src` : "src", kind: "dir", entry_count: 42 }],
          total_entries: 1,
          next_cursor: null,
          total_files: 250_000,
          truncated: false,
        };
      },
      search: async (repoPath, query, limit, priorityPaths) => {
        searchCalls.push({ repoPath, query, limit, priorityPaths });
        if (failSearch) throw new Error("search failed");
        return {
          files: ["src/needle.ts"],
          total_matches: 1,
          truncated: false,
          catalog_truncated: false,
        };
      },
      keyFor: () => key,
    });

    const page = await listing.listDir("/r/mono", "", { limit: 9999 });
    expect(page.total_files).toBe(250_000);
    expect(dirCalls).toHaveLength(1);
    expect(dirCalls[0].limit).toBe(500);
    expect(listing.peekDir("/r/mono", "", { limit: 500 })).toEqual(page);

    // Second read hits cache.
    await listing.listDir("/r/mono", "", { limit: 500 });
    expect(dirCalls).toHaveLength(1);

    // Tab close evicts directory cache.
    listing.retainOnly(new Set(["/r/other"]));
    expect(listing.peekDir("/r/mono", "", { limit: 500 })).toBeNull();

    // Failed directory reads are never cached and propagate loudly.
    failDir = true;
    await expect(listing.listDir("/r/mono", "src")).rejects.toThrow("catalog build failed");
    expect(listing.peekDir("/r/mono", "src")).toBeNull();

    // Server-side search clamps limit and propagates errors loudly.
    const hits = await listing.searchFiles("/r/mono", "needle", { limit: 9999, priorityPaths: ["src/needle.ts"] });
    expect(hits.files).toEqual(["src/needle.ts"]);
    expect(searchCalls[0].limit).toBe(500);
    expect(searchCalls[0].priorityPaths).toEqual(["src/needle.ts"]);

    failSearch = true;
    await expect(listing.searchFiles("/r/mono", "needle")).rejects.toThrow("search failed");
    key = "k2";
    expect(listing.peekDir("/r/mono", "")).toBeNull();
  });
});

describe("listFolderFiles", () => {
  it("invokes cmd_list_folder_files and returns the folder listing", async () => {
    const listing = {
      folderPath: "/Users/someone/Code/content/shorts/111-how-i-build",
      files: ["SHORTS.md", "notes/outline.md"],
      truncated: false,
    };
    invokeMock.mockResolvedValueOnce(listing);

    const result = await listFolderFiles(listing.folderPath);
    expect(result).toEqual(listing);
    expect(invokeMock).toHaveBeenCalledWith("cmd_list_folder_files", {
      folderPath: listing.folderPath,
    });
  });
});
