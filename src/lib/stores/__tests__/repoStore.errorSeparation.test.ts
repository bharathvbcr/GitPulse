// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { IpcError } from "../../ipc/invoke";
import { diagnostics } from "../../diagnostics/diagnostics";
import { cancelPrompt, completePrompt, promptState } from "../modalStore";
import { mirrorUserFacingError } from "../../ui/copy/describeFailure";
import { toastStore } from "../toastStore";
import {
  createRepoStore,
  deriveRepoStatusViewState,
  type InvokeFn,
  type RepoStoreDeps,
} from "../repoStore";

function makeInvoke(overrides: Record<string, (...args: unknown[]) => unknown> = {}): InvokeFn {
  return (async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd in overrides) return overrides[cmd]!(cmd, args);
    switch (cmd) {
      case "cmd_resolve_repo": {
        const repoPath = String(args?.repoPath ?? "");
        const name = repoPath.split("/").filter(Boolean).pop() ?? "repo";
        return { path: repoPath, name, is_bare: false, common_dir: `${repoPath}/.git` };
      }
      case "cmd_get_status":
        return [];
      case "cmd_list_branches":
        return [{ name: "main", is_current: true, is_remote: false, last_commit_timestamp: 1_700_000_000 }];
      case "cmd_list_tags":
        return { tags: [], truncated: false };
      case "cmd_stash_list":
        return { entries: [], truncated: false };
      case "cmd_get_operation_state":
        return { operation: null };
      case "cmd_get_fetch_head_mtime":
        return null;
      case "cmd_branch_stats":
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
      case "cmd_watch_repo":
      case "cmd_unwatch_repo":
      case "cmd_set_recent_menu":
      case "cmd_note_tab_activated":
        return undefined;
      default:
        return undefined;
    }
  }) as InvokeFn;
}

function makeStore(invoke: InvokeFn = makeInvoke()) {
  const filterState = writable({ searchQuery: "", selectedBranch: null as string | null });
  const deps: RepoStoreDeps = {
    invoke,
    storage: null,
    persistWorkspace: false,
    graph: {
      showRepo: () => {},
      loadGraph: async () => {},
      evict: () => {},
    },
    filter: {
      subscribe: filterState.subscribe,
      setSearch: (searchQuery) => filterState.update((current) => ({ ...current, searchQuery })),
      selectBranch: (selectedBranch) => filterState.update((current) => ({ ...current, selectedBranch })),
      clear: () => filterState.set({ searchQuery: "", selectedBranch: null }),
    },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  };
  return createRepoStore(deps);
}

/**
 * Mirrors the reactive effect in `src/App.svelte` that forwards transient
 * `repoStore.errorNotice` events to diagnostics and `toastStore.error` and
 * clears only the transient notice.
 */
function wireAppErrorForwarding(store: ReturnType<typeof createRepoStore>) {
  return store.errorNotice.subscribe((notice) => {
    if (!notice) return;
    mirrorUserFacingError("repo:operation", notice.message);
    toastStore.error(notice.message);
    store.clearErrorNotice(notice.id);
  });
}

afterEach(() => {
  cancelPrompt();
  toastStore.clear();
  vi.restoreAllMocks();
});

describe("persistent repository errors vs transient toast notices", () => {
  it("preserves persistent error state and active tab error after App toast forwarding on failed initial load", async () => {
    let failStatus = true;
    const store = makeStore(
      makeInvoke({
        cmd_get_status: async () => {
          if (failStatus) throw new Error("fatal: unable to read working tree");
          return [];
        },
      }),
    );
    const diagSpy = vi.spyOn(diagnostics, "error");
    const stopForwarding = wireAppErrorForwarding(store);
    try {
      await store.openRepo("/r/broken");

      expect(get(toastStore)).toHaveLength(1);
      expect(get(toastStore)[0]?.message).toContain("unable to read working tree");
      expect(diagSpy).toHaveBeenCalledWith(
        "repo:operation",
        expect.stringContaining("unable to read working tree"),
      );

      // The transient notice was consumed, while the persistent repo error stayed intact.
      expect(get(store).errorNotice).toBeNull();
      expect(get(store).error).toContain("unable to read working tree");
      expect(get(store.repoStatusViewState)).toBe("error");
      expect(get(store).openTabs[0]?.error).toContain("unable to read working tree");

      // Retrying once Git recovers clears the persistent error cleanly.
      failStatus = false;
      await store.refresh();
      expect(get(store).error).toBeNull();
      expect(get(store.repoStatusViewState)).toBe("clean");
      expect(get(store).openTabs[0]?.error).toBeNull();
    } finally {
      stopForwarding();
    }
  });

  it("keeps untrusted repository errors persistent and does not emit duplicate toasts when switching tabs back", async () => {
    const store = makeStore(
      makeInvoke({
        cmd_resolve_repo: async (_cmd, args) => {
          const repoPath = String((args as Record<string, unknown> | undefined)?.repoPath ?? "");
          if (repoPath === "/r/untrusted") {
            throw new IpcError(
              "repository_trust_required",
              "REPOSITORY_TRUST_REQUIRED: Trust /r/untrusted before opening",
              { path: repoPath },
            );
          }
          return { path: repoPath, name: "healthy", is_bare: false, common_dir: `${repoPath}/.git` };
        },
        cmd_repository_trust: async () => ({
          scope: "none",
          path: "/r/untrusted",
          risks: [],
          hooks: [],
        }),
      }),
    );
    const stopForwarding = wireAppErrorForwarding(store);
    try {
      await store.openRepo("/r/untrusted", { deferTrust: true });
      const untrustedId = get(store).activeTabId!;

      expect(get(toastStore)).toHaveLength(1);
      expect(get(store).errorNotice).toBeNull();
      expect(get(store).trustRequired).toBe(true);
      expect(get(store).error).toBeTruthy();
      expect(get(store.repoStatusViewState)).toBe("error");
      expect(get(store).openTabs.find((tab) => tab.id === untrustedId)?.error).toBeTruthy();

      // Open a healthy repo, then switch back to the untrusted repo without granting trust.
      await store.openRepo("/r/healthy");
      expect(get(store.repoStatusViewState)).toBe("clean");

      const toastsBeforeSwitch = get(toastStore).length;
      const activating = store.activateTab(untrustedId);
      await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
      completePrompt(false);
      await activating;
      expect(get(toastStore)).toHaveLength(toastsBeforeSwitch);
      expect(get(store).error).toBeTruthy();
      expect(get(store.repoStatusViewState)).toBe("error");
    } finally {
      stopForwarding();
    }
  });

  it("keeps deriveRepoStatusViewState in error when refresh fails on a hydrated clean repository", async () => {
    let failRefresh = false;
    const store = makeStore(
      makeInvoke({
        cmd_get_status: async () => {
          if (failRefresh) throw new Error("index.lock prevents reading status");
          return [];
        },
      }),
    );
    const stopForwarding = wireAppErrorForwarding(store);
    try {
      await store.openRepo("/r/clean");
      expect(get(store).hasHydrated).toBe(true);
      expect(deriveRepoStatusViewState(get(store))).toBe("clean");

      failRefresh = true;
      await store.refresh();

      expect(get(toastStore)).toHaveLength(1);
      expect(get(store).errorNotice).toBeNull();
      expect(get(store).error).toContain("index.lock");
      expect(deriveRepoStatusViewState(get(store))).toBe("error");
      expect(get(store.repoStatusViewState)).toBe("error");

      // A successful retry clears the error and returns to clean.
      failRefresh = false;
      await store.refresh();
      expect(get(store).error).toBeNull();
      expect(deriveRepoStatusViewState(get(store))).toBe("clean");
    } finally {
      stopForwarding();
    }
  });

  it("shows a toast and diagnostics entry for repoStore.setError without degrading a hydrated repository", async () => {
    const store = makeStore();
    const diagSpy = vi.spyOn(diagnostics, "error");
    const stopForwarding = wireAppErrorForwarding(store);
    try {
      await store.openRepo("/r/healthy");
      expect(get(store.repoStatusViewState)).toBe("clean");

      store.setError("Couldn't copy path to clipboard");

      expect(get(toastStore)).toHaveLength(1);
      expect(get(toastStore)[0]?.message).toBe("Couldn't copy path to clipboard");
      expect(diagSpy).toHaveBeenCalledWith("repo:operation", "Couldn't copy path to clipboard");
      expect(get(store).errorNotice).toBeNull();
      expect(get(store).error).toBeNull();
      expect(get(store).openTabs[0]?.error).toBeNull();
      expect(get(store.repoStatusViewState)).toBe("clean");
    } finally {
      stopForwarding();
    }
  });

  it("routes one-shot mutation failures and failed openRepo calls to toasts without breaking a healthy active repo", async () => {
    const store = makeStore(
      makeInvoke({
        cmd_create_branch: async () => {
          throw new Error("A branch named 'main' already exists.");
        },
        cmd_resolve_repo: async (_cmd, args) => {
          const repoPath = String((args as Record<string, unknown> | undefined)?.repoPath ?? "");
          if (repoPath === "/r/not-a-repo") {
            throw new IpcError("not_a_git_repository", `Not a Git repository: ${repoPath}`);
          }
          return { path: repoPath, name: "healthy", is_bare: false, common_dir: `${repoPath}/.git` };
        },
      }),
    );
    const stopForwarding = wireAppErrorForwarding(store);
    try {
      await store.openRepo("/r/healthy");
      expect(get(store.repoStatusViewState)).toBe("clean");

      const outcome = await store.createBranch("main", "HEAD");
      expect(outcome).toMatchObject({ ok: false, surfaced: true });
      expect(get(toastStore)).toHaveLength(1);
      expect(get(toastStore)[0]?.message).toContain("already exists");
      expect(get(store).error).toBeNull();
      expect(get(store.repoStatusViewState)).toBe("clean");

      const opened = await store.openRepo("/r/not-a-repo");
      expect(opened).toBe(false);
      expect(get(toastStore)).toHaveLength(2);
      expect(get(store).error).toBeNull();
      expect(get(store.repoStatusViewState)).toBe("clean");
    } finally {
      stopForwarding();
    }
  });
});
