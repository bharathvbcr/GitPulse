// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { IpcError } from "../../ipc/invoke";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import { cancelPrompt, completePrompt, promptState } from "../modalStore";

function makeInitStore(opts: {
  pickedFolder?: string | null;
  requireTrustAfterInit?: boolean;
  enclosing?: string;
  initFails?: string;
} = {}) {
  const initialized = new Set<string>();
  const trusted = new Set<string>();
  const calls: string[] = [];

  const invoke: InvokeFn = async (cmd, args) => {
    calls.push(cmd);
    const repoPath = String(args?.repoPath ?? "");
    const dirPath = String(args?.dirPath ?? "");
    switch (cmd) {
      case "cmd_pick_folder":
        return (opts.pickedFolder ?? "/code/plain-folder") as never;
      case "cmd_resolve_repo":
        if (!initialized.has(repoPath)) {
          throw new IpcError("not_a_git_repository", `Not a Git repository: ${repoPath}`);
        }
        if (opts.requireTrustAfterInit && !trusted.has(repoPath)) {
          throw new IpcError("repository_trust_required", `REPOSITORY_TRUST_REQUIRED: ${repoPath}`);
        }
        return {
          path: repoPath,
          name: repoPath.split("/").pop() ?? "repo",
          is_bare: false,
          common_dir: `${repoPath}/.git`,
        } as never;
      case "cmd_resolve_git_root":
        if (opts.enclosing) return opts.enclosing as never;
        throw `Not a Git repository: ${String(args?.path ?? "")}`;
      case "cmd_init_repo":
        if (opts.initFails) throw new IpcError("unclassified", opts.initFails);
        initialized.add(dirPath);
        return dirPath as never;
      case "cmd_repository_trust":
        return {
          path: repoPath,
          git_dir: `${repoPath}/.git`,
          common_dir: `${repoPath}/.git`,
          identity: "id-init",
          scope: trusted.has(repoPath) ? "repository" : "none",
          worktrees: 1,
        } as never;
      case "cmd_grant_repository_trust":
        trusted.add(repoPath);
        return undefined as never;
      case "cmd_list_branches":
      case "cmd_get_status":
        return [] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_branch_stats":
        return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false } as never;
      case "cmd_watch_repo":
        return repoPath as never;
      default:
        return undefined as never;
    }
  };

  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: false,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
  });

  return { store, calls, initialized };
}

afterEach(() => cancelPrompt());

describe("inline git init recovery", () => {
  it("prompts on a non-Git folder picked from the welcome screen, runs cmd_init_repo, and opens the tab", async () => {
    const { store, calls, initialized } = makeInitStore({ pickedFolder: "/code/new-project" });

    const pending = store.pickAndOpenRepo();
    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize a Git repository?"),
    );
    completePrompt(true);
    await pending;

    expect(initialized.has("/code/new-project")).toBe(true);
    expect(calls).toContain("cmd_init_repo");
    expect(get(store).currentPath).toBe("/code/new-project");
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/code/new-project"]);
    expect(get(store).error).toBeNull();
  });

  it("leaves the folder untouched and returns cleanly without a broken tab when declined", async () => {
    const { store, calls, initialized } = makeInitStore({ pickedFolder: "/code/plain-folder" });

    const pending = store.pickAndOpenRepo();
    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize a Git repository?"),
    );
    completePrompt(false);
    await pending;

    expect(initialized.size).toBe(0);
    expect(calls).not.toContain("cmd_init_repo");
    expect(get(store).currentPath).toBeNull();
    expect(get(store).openTabs).toEqual([]);
    expect(get(store).error).toBeNull();
  });

  it("handles repository trust confirmation if the newly initialized repo requires trust", async () => {
    const { store, calls } = makeInitStore({
      pickedFolder: "/code/windows-project",
      requireTrustAfterInit: true,
    });

    const pending = store.pickAndOpenRepo();
    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize a Git repository?"),
    );
    completePrompt(true);

    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Trust this repository?"),
    );
    completePrompt(true);
    await pending;

    expect(calls).toContain("cmd_init_repo");
    expect(calls).toContain("cmd_grant_repository_trust");
    expect(get(store).currentPath).toBe("/code/windows-project");
  });

  it("names the enclosing repository instead of asking", async () => {
    const { store, calls } = makeInitStore({ pickedFolder: "/code/app/docs", enclosing: "/code/app" });
    await store.pickAndOpenRepo();
    expect(get(promptState)).toBeNull();
    expect(calls).not.toContain("cmd_init_repo");
    expect(get(store).error).toContain("inside the Git repository at /code/app");
  });

  it("shows why git init failed and opens nothing", async () => {
    const { store } = makeInitStore({ initFails: "Permission denied" });
    const pending = store.pickAndOpenRepo();
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    completePrompt(true);
    await pending;
    expect(get(store).error).toContain("Permission denied");
    expect(get(store).openTabs).toEqual([]);
  });

  it("does not prompt when openRepo is called without offerInit", async () => {
    const { store, calls } = makeInitStore();

    const opened = await store.openRepo("/code/non-git");
    expect(opened).toBe(false);
    expect(get(promptState)).toBeNull();
    expect(calls).not.toContain("cmd_init_repo");
    expect(get(store).openTabs).toEqual([]);
    expect(get(store).error).toContain("Not a Git repository");
  });
});
