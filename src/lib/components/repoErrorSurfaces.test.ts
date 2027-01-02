// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { toastStore } from "../stores/toastStore";
import { mirrorUserFacingError } from "../ui/copy/describeFailure";
import type { InvokeFn, RepoState, RepoStoreDeps } from "../stores/repoStore";

const live = vi.hoisted(() => ({
  store: null as ReturnType<typeof import("../stores/repoStore").createRepoStore> | null,
}));

vi.mock("../stores/repoStore", async (importOriginal) => {
  const real = await importOriginal<typeof import("../stores/repoStore")>();
  const active = () => live.store ?? real.repoStore;
  const proxyField = <T,>(pick: (s: ReturnType<typeof real.createRepoStore>) => { subscribe: (run: (value: T) => void) => () => void }) => ({
    subscribe: (run: (value: T) => void) => pick(active()).subscribe(run),
  });
  return {
    ...real,
    currentRepoPath: proxyField((s) => s.currentPath),
    repoStatusViewState: proxyField((s) => s.repoStatusViewState),
    repoStore: {
      ...real.repoStore,
      subscribe: (run: (value: RepoState) => void) => active().subscribe(run),
      currentPath: proxyField((s) => s.currentPath),
      statuses: proxyField((s) => s.statuses),
      branches: proxyField((s) => s.branches),
      tags: proxyField((s) => s.tags),
      openTabs: proxyField((s) => s.openTabs),
      currentBranch: proxyField((s) => s.currentBranch),
      watch: proxyField((s) => s.watch),
      operation: proxyField((s) => s.operation),
      statusUnavailableSince: proxyField((s) => s.statusUnavailableSince),
      isLoading: proxyField((s) => s.isLoading),
      repoStatusViewState: proxyField((s) => s.repoStatusViewState),
      conflictedCount: proxyField((s) => s.conflictedCount),
      stagedCount: proxyField((s) => s.stagedCount),
      errorNotice: proxyField((s) => s.errorNotice),
      mutationActivity: proxyField((s) => s.mutationActivity),
    },
  };
});

import { createRepoStore } from "../stores/repoStore";
import BranchesCard from "./dashboard/BranchesCard.svelte";
import Sidebar from "./Sidebar.svelte";
import BranchList from "./BranchList.svelte";
import WorkView from "./WorkView.svelte";

function makeFailingStore() {
  const filterState = writable({ searchQuery: "", selectedBranch: null as string | null });
  const invoke: InvokeFn = (async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "cmd_resolve_repo": {
        const repoPath = String(args?.repoPath ?? "");
        return { path: repoPath, name: "broken-repo", is_bare: false, common_dir: `${repoPath}/.git` };
      }
      case "cmd_get_status":
      case "cmd_list_branches":
        throw new Error("fatal: repository metadata is unreadable");
      default:
        return undefined;
    }
  }) as InvokeFn;

  const deps: RepoStoreDeps = {
    invoke,
    storage: null,
    persistWorkspace: false,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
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

afterEach(() => {
  live.store = null;
  toastStore.clear();
  vi.restoreAllMocks();
});

describe("repository error surfaces stay visible after toast forwarding", () => {
  it("renders inline error notices and Try again controls across BranchesCard, Sidebar, BranchList, WorkView, and active tab", async () => {
    const store = makeFailingStore();
    live.store = store;

    const stopForwarding = store.errorNotice.subscribe((notice) => {
      if (!notice) return;
      mirrorUserFacingError("repo:operation", notice.message);
      toastStore.error(notice.message);
      store.clearErrorNotice(notice.id);
    });

    try {
      await store.openRepo("/r/broken-repo");

      // Toast fired and transient notice cleared, while persistent error remains.
      expect(get(toastStore)).toHaveLength(1);
      expect(get(store).errorNotice).toBeNull();
      expect(get(store).error).toContain("repository metadata is unreadable");
      expect(get(store.repoStatusViewState)).toBe("error");
      expect(Boolean(get(store).openTabs[0]?.error)).toBe(true);

      // BranchesCard renders its inline notice with loading={false} (no skeleton aria-busy).
      const branchesCard = render(BranchesCard, { props: { remote: false, now: Date.now() } });
      expect(branchesCard.body).toContain("Couldn't read this repository's branches.");
      expect(branchesCard.body).not.toContain('aria-busy="true"');

      // Sidebar renders "Status unavailable" with "Try again".
      const sidebar = render(Sidebar);
      expect(sidebar.body).toContain("Status unavailable");
      expect(sidebar.body).toContain("Try again");

      // BranchList renders "Branches unavailable" with "Try again".
      const branchList = render(BranchList);
      expect(branchList.body).toContain("Branches unavailable");
      expect(branchList.body).toContain("Try again");

      // WorkView keeps its role="alert" notice and "Status unavailable" with "Try again".
      const workView = render(WorkView);
      expect(workView.body).toContain('role="alert"');
      expect(workView.body).toContain("Status unavailable");
      expect(workView.body).toContain("Try again");
    } finally {
      stopForwarding();
    }
  });
});
