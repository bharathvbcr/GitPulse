import { readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import { filesUnder } from "../stores/sourceScan";
import {
  createDebouncedMembershipTracker,
  createRepoListing,
  listFolderFiles,
  MAX_CACHED_LISTINGS,
  MEMBERSHIP_INVALIDATION_DEBOUNCE_MS,
  releaseListingsOfClosedTabs,
  type RepoFileListing,
} from "./repoListing";

const invokeMock = vi.mocked(invoke);

beforeEach(() => {
  invokeMock.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
});

function makeListing(files: string[], overrides: Partial<RepoFileListing> = {}): RepoFileListing {
  return {
    files,
    truncated: false,
    total_count: files.length,
    ...overrides,
  };
}

function rig(initialKey: string | null = "k1") {
  const calls: string[] = [];
  const dirCalls: Array<{ repoPath: string; prefix: string }> = [];
  const state = {
    key: initialKey as string | null,
    fail: false,
    failDir: false,
    listing: makeListing(["a.ts", "b.ts"]),
    dirs: new Map<string, RepoFileListing>([
      ["src", makeListing(["src/index.ts", "src/util.ts"])],
      ["zeta", makeListing(["zeta/one.rs", "zeta/sub/two.rs"])],
    ]),
  };
  const listing = createRepoListing({
    fetch: async (repoPath) => {
      calls.push(repoPath);
      if (state.fail) throw new Error("listing refused");
      return state.listing;
    },
    fetchDir: async (repoPath, prefix) => {
      dirCalls.push({ repoPath, prefix });
      if (state.failDir) throw new Error("dir listing refused");
      return state.dirs.get(prefix) ?? makeListing([]);
    },
    keyFor: () => state.key,
  });
  return { listing, calls, dirCalls, state };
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
    state.listing = makeListing(["a.ts", "b.ts", "new.ts"]);
    expect(await listing.list("/r/a")).toEqual(makeListing(["a.ts", "b.ts", "new.ts"]));
    expect(calls).toHaveLength(2);
  });

  it("never keeps a failed read: the error reaches the caller and the next ask reads again", async () => {
    const { listing, calls, state } = rig();
    state.fail = true;
    await expect(listing.list("/r/a")).rejects.toThrow("listing refused");
    expect(listing.peek("/r/a")).toBeNull();
    state.fail = false;
    expect(await listing.list("/r/a")).toEqual(makeListing(["a.ts", "b.ts"]));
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

  it("caches directory slices per repository key, joins in-flight reads, and clears on invalidation", async () => {
    const { listing, dirCalls, state } = rig();
    await listing.list("/r/a");
    const [first, second] = await Promise.all([
      listing.listDir("/r/a", "zeta/"),
      listing.listDir("/r/a", "zeta"),
    ]);
    expect(first).toBe(second);
    expect(first.files).toEqual(["zeta/one.rs", "zeta/sub/two.rs"]);
    expect(listing.peekDir("/r/a", "zeta")).toBe(first);
    expect(dirCalls).toEqual([{ repoPath: "/r/a", prefix: "zeta" }]);

    // Failed directory read is never cached
    state.failDir = true;
    await expect(listing.listDir("/r/a", "src")).rejects.toThrow("dir listing refused");
    expect(listing.peekDir("/r/a", "src")).toBeNull();

    // Key change invalidates cached directory slices too
    state.failDir = false;
    state.key = "k2";
    expect(listing.peekDir("/r/a", "zeta")).toBeNull();
    await listing.listDir("/r/a", "zeta");
    expect(dirCalls).toHaveLength(3);
  });
});

describe("scoped and debounced membership invalidation", () => {
  it("does not invalidate the cached listing on tracked-file edits", async () => {
    vi.useFakeTimers();
    const commits: string[] = [];
    const tracker = createDebouncedMembershipTracker({
      debounceMs: MEMBERSHIP_INVALIDATION_DEBOUNCE_MS,
      onCommit: (_repo, key) => commits.push(key),
    });

    const calls: string[] = [];
    const listing = createRepoListing({
      fetch: async (repoPath) => {
        calls.push(repoPath);
        return makeListing(["src/a.ts", "src/b.ts"]);
      },
      keyFor: (repoPath) => tracker.currentKey(repoPath),
    });

    tracker.observe("/r/a", []);
    await listing.list("/r/a");
    expect(calls).toHaveLength(1);

    // Repeated status polls editing tracked files trigger 0 reloads
    tracker.observe("/r/a", [{ path: "src/a.ts", status_code: " M" }]);
    tracker.observe("/r/a", [
      { path: "src/a.ts", status_code: "MM" },
      { path: "src/b.ts", status_code: "M " },
    ]);
    await vi.advanceTimersByTimeAsync(MEMBERSHIP_INVALIDATION_DEBOUNCE_MS * 3);
    expect(commits).toEqual([]);
    await listing.list("/r/a");
    expect(calls).toHaveLength(1);

    // Untracked/deleted status changes coalesce on the debounce window
    tracker.observe("/r/a", [{ path: "src/new1.ts", status_code: "??" }]);
    await vi.advanceTimersByTimeAsync(100);
    tracker.observe("/r/a", [
      { path: "src/new1.ts", status_code: "??" },
      { path: "src/new2.ts", status_code: "??" },
    ]);
    await vi.advanceTimersByTimeAsync(MEMBERSHIP_INVALIDATION_DEBOUNCE_MS);
    expect(commits).toEqual(["src/new1.ts\nsrc/new2.ts"]);

    await listing.list("/r/a");
    expect(calls).toHaveLength(2);
    tracker.dispose();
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

describe("one owner for cmd_list_repo_files and cmd_list_repo_dir", () => {
  it("no other source file asks the backend for repo listings or dir slices", () => {
    const src = join(dirname(fileURLToPath(import.meta.url)), "..");
    const files = filesUnder(
      src,
      (name) => (name.endsWith(".ts") || name.endsWith(".svelte")) && !name.endsWith(".test.ts"),
    );
    const repoListingAskers = files
      .filter((file) => readFileSync(file, "utf8").includes("cmd_list_repo_files"))
      .map((file) => relative(src, file));
    expect(repoListingAskers).toEqual([join("files", "repoListing.ts")]);

    const repoDirAskers = files
      .filter((file) => readFileSync(file, "utf8").includes("cmd_list_repo_dir"))
      .map((file) => relative(src, file));
    expect(repoDirAskers).toEqual([join("files", "repoListing.ts")]);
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
