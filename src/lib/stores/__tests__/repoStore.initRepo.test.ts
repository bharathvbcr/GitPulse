import { afterEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore } from "../repoStore";
import type { InvokeFn } from "../graphStore";
import { cancelPrompt, completePrompt, promptState } from "../modalStore";
import type { StorageLike } from "../../repos/persist";

function memoryStorage(): StorageLike {
  const data = new Map<string, string>();
  return {
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
    removeItem: (key) => {
      data.delete(key);
    },
  };
}

function makeGraph() {
  return {
    showRepo: () => {},
    loadGraph: async () => {},
    evict: () => {},
  };
}

function makeFilter() {
  const inner = writable<{ searchQuery: string; selectedBranch: string | null }>({
    searchQuery: "",
    selectedBranch: null,
  });
  return {
    subscribe: inner.subscribe,
    setSearch: (searchQuery: string) => inner.update((s) => ({ ...s, searchQuery })),
    selectBranch: (selectedBranch: string | null) =>
      inner.update((s) => ({ ...s, selectedBranch })),
    clear: () => inner.set({ searchQuery: "", selectedBranch: null }),
  };
}

function makeInvoke(overrides: Partial<Record<string, InvokeFn>> = {}): InvokeFn {
  return async (cmd, args) => {
    const custom = overrides[cmd];
    if (custom) return custom(cmd, args);
    if (cmd === "cmd_resolve_repo") {
      return { path: String(args?.repoPath), name: "repo", is_bare: false } as never;
    }
    if (cmd === "cmd_get_status") return [] as never;
    if (cmd === "cmd_get_branches") return [] as never;
    if (cmd === "cmd_get_tags") return [] as never;
    if (cmd === "cmd_get_operation_state") return { kind: "none" } as never;
    if (cmd === "cmd_list_stashes") return [] as never;
    if (cmd === "cmd_branch_stats") return [] as never;
    if (cmd === "cmd_watch_repo") return String(args?.repoPath) as never;
    if (cmd === "cmd_unwatch_repo") return undefined as never;
    if (cmd === "cmd_note_tab_activated") return undefined as never;
    if (cmd === "cmd_set_recent_menu") return undefined as never;
    throw new Error(`unexpected command ${cmd}`);
  };
}

function makeStore(invoke: InvokeFn) {
  return createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: false,
    graph: makeGraph(),
    filter: makeFilter(),
  });
}

describe("non-Git folder git init recovery", () => {
  afterEach(() => cancelPrompt());

  it("initializes and opens with zero extra trust prompt when inside a trusted folder", async () => {
    let initialized = false;
    const calls: string[] = [];
    const invokeFn = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        calls.push("cmd_resolve_repo");
        const repoPath = String(args?.repoPath);
        if (!initialized) {
          throw new Error(`Not a Git repository: ${repoPath}`);
        }
        return { path: repoPath, name: "fresh-app", is_bare: false } as never;
      },
      cmd_init_repo: async (_cmd, args) => {
        calls.push("cmd_init_repo");
        expect(args).toEqual({ path: "/Users/alex/Projects/fresh-app" });
        initialized = true;
        return "/Users/alex/Projects/fresh-app" as never;
      },
      cmd_repository_trust: async () => {
        calls.push("cmd_repository_trust");
        return {
          path: "/Users/alex/Projects/fresh-app",
          git_dir: "/Users/alex/Projects/fresh-app/.git",
          common_dir: "/Users/alex/Projects/fresh-app/.git",
          identity: "id-1",
          scope: "folder",
          worktrees: 1,
        } as never;
      },
    });

    const store = makeStore(invokeFn);
    const opening = store.openRepo("/Users/alex/Projects/fresh-app");
    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize Git repository?"),
    );
    completePrompt(true);

    expect(await opening).toBe(true);
    expect(get(store).currentPath).toBe("/Users/alex/Projects/fresh-app");
    expect(calls).toEqual([
      "cmd_resolve_repo",
      "cmd_init_repo",
      "cmd_repository_trust",
      "cmd_resolve_repo",
    ]);
  });

  it("prompts for repository or folder trust when initialized outside any trusted folder", async () => {
    let initialized = false;
    let grantedRepo = false;
    const calls: string[] = [];
    const invokeFn = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        calls.push("cmd_resolve_repo");
        const repoPath = String(args?.repoPath);
        if (!initialized) {
          throw new Error(`Not a Git repository: ${repoPath}`);
        }
        return { path: repoPath, name: "scratch", is_bare: false } as never;
      },
      cmd_init_repo: async () => {
        calls.push("cmd_init_repo");
        initialized = true;
        return "/Users/alex/Scratch/app" as never;
      },
      cmd_repository_trust: async () => {
        calls.push("cmd_repository_trust");
        return {
          path: "/Users/alex/Scratch/app",
          git_dir: "/Users/alex/Scratch/app/.git",
          common_dir: "/Users/alex/Scratch/app/.git",
          identity: "repo-id",
          scope: grantedRepo ? "repository" : "inert",
          worktrees: 1,
        } as never;
      },
      cmd_inspect_trusted_folder: async () => {
        calls.push("cmd_inspect_trusted_folder");
        return {
          path: "/Users/alex/Scratch",
          identity: "folder-id",
          refused: null,
          trusted: false,
        } as never;
      },
      cmd_grant_repository_trust: async () => {
        calls.push("cmd_grant_repository_trust");
        grantedRepo = true;
        return undefined as never;
      },
    });

    const store = makeStore(invokeFn);
    const opening = store.openRepo("/Users/alex/Scratch/app");

    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize Git repository?"),
    );
    completePrompt(true);

    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Trust this repository?"),
    );
    const trustPrompt = get(promptState);
    expect(trustPrompt?.options.mode).toBe("confirm");
    if (trustPrompt?.options.mode === "confirm") {
      expect(trustPrompt.options.alternateLabel).toBe("Trust Scratch");
    }
    completePrompt(true);

    expect(await opening).toBe(true);
    expect(get(store).currentPath).toBe("/Users/alex/Scratch/app");
    expect(calls).toContain("cmd_init_repo");
    expect(calls).toContain("cmd_grant_repository_trust");
  });

  it("does not initialize when the user declines the prompt", async () => {
    const initSpy = vi.fn();
    const invokeFn = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        throw new Error(`Not a Git repository: ${String(args?.repoPath)}`);
      },
      cmd_init_repo: initSpy as never,
    });

    const store = makeStore(invokeFn);
    const opening = store.openRepo("/Users/alex/Projects/uninit");
    await vi.waitFor(() =>
      expect(get(promptState)?.options.title).toBe("Initialize Git repository?"),
    );
    completePrompt(false);

    expect(await opening).toBe(false);
    expect(initSpy).not.toHaveBeenCalled();
    expect(get(store).currentPath).toBeNull();
  });

  it("never prompts to initialize during background or allowBroken opens", async () => {
    const invokeFn = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        throw new Error(`Not a Git repository: ${String(args?.repoPath)}`);
      },
    });
    const store = makeStore(invokeFn);
    expect(await store.openRepo("/Users/alex/Projects/bg", { activate: false })).toBe(false);
    expect(get(promptState)).toBeNull();
    expect(await store.openRepo("/Users/alex/Projects/broken", { allowBroken: true })).toBe(true);
    expect(get(promptState)).toBeNull();
  });
});
