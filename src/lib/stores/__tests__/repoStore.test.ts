// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { AUTOSTASH_KEPT } from "../../repos/pullOptions";
import { describe, expect, it, vi, afterEach } from "vitest";
import { get, writable } from "svelte/store";
import { IpcError } from "../../ipc/invoke";
import { createRepoStore, repositoryTrustRefused, STATS_DRAIN_MAX_BATCHES, STATS_PUBLISH_EVERY, pathsTrustedForBackground, type BranchInfo, type InvokeFn } from "../repoStore";
import { memoryStorage, STORAGE_KEY_WORKSPACE } from "../../repos/persist";
import { STATUS_POLL_INTERVAL_MS } from "../../repos/statusPoll";
import { BACKGROUND_REFRESH_MIN_MS, WATCHER_REFRESH_DEBOUNCE_MS } from "../../repos/watcherRefresh";
import { noteEventLoopDelay, resetEventLoopDelay } from "../../runtime/loadCadence";
import { resetForegroundFocus } from "../../runtime/foreground";
import type { FilterState } from "../filterStore";
import { interfaceStore } from "../interfaceStore";
import { diagnostics } from "../../diagnostics/diagnostics";
import { INTERNAL_ERROR_COPY } from "../../ui/copy/describeFailure";
import { promptState, completePrompt, cancelPrompt } from "../modalStore";
import { autoInit } from "../../codeintel/autoInit";
import * as workspaceSync from "../../codeintel/workspaceSync";
import { withDeferralRetry } from "../../ipc/invoke";
import { jitteredRetryDelayMs } from "../../async/deferral";
import { harnessStore } from "../harnessStore";
import { gitActionCount } from "../../desktop/exitGuard";
import { toastStore } from "../toastStore";
import { readFileSync } from "node:fs";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeFilter() {
  const store = writable<FilterState>({
    searchQuery: "",
    selectedBranch: null,
  });
  return {
    subscribe: store.subscribe,
    setSearch: (query: string) => store.update((s) => ({ ...s, searchQuery: query })),
    selectBranch: (branch: string | null) => store.update((s) => ({ ...s, selectedBranch: branch })),
    clear: () => store.set({ searchQuery: "", selectedBranch: null }),
  };
}

function makeGraph() {
  const shown: string[] = [];
  const loaded: string[] = [];
  const evicted: string[] = [];
  return {
    shown,
    loaded,
    evicted,
    api: {
      showRepo: (path: string | null) => {
        if (path) shown.push(path);
      },
      loadGraph: async (path: string) => {
        loaded.push(path);
      },
      evict: (path: string) => {
        evicted.push(path);
      },
    },
  };
}

function snapshotFor(path: string) {
  return {
    branches: [
      {
        name: `${path}-main`,
        is_current: true,
        is_remote: false,
        tip_commit_id: "abc",
        ahead_count: 0,
        behind_count: 0,
        is_default: true,
        is_gone: false,
        last_commit_timestamp: 0,
        last_author: "ada",
        last_summary: "init",
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        additions: 0,
        deletions: 0,
        files_changed: 0,
      },
    ],
    statuses: [{ path: "README.md", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }],
    tags: [],
  };
}

function statsFor(path: string, tipCommitId = "abc") {
  return {
    compared_to: `${path}-main`,
    updates: [
      {
        name: `${path}-main`,
        tip_commit_id: tipCommitId,
        is_remote: false,
        remote_name: null,
        additions: 10,
        deletions: 2,
        files_changed: 3,
        commits_ahead_of_base: 4,
        commits_behind_base: 1,
      },
    ],
    computed: 1,
    cached: 0,
    capped: false,
  };
}

function branchFor(name: string, tipCommitId: string, extras: Partial<BranchInfo> = {}): BranchInfo {
  return {
    name,
    is_current: false,
    is_remote: false,
    remote_name: null,
    tip_commit_id: tipCommitId,
    ahead_count: 0,
    behind_count: 0,
    upstream: null,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 0,
    last_author: "ada",
    last_summary: "init",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...extras,
  };
}

function churnFor(
  name: string,
  tipCommitId: string,
  additions: number,
  isRemote = false,
  remoteName: string | null = null,
) {
  return {
    name,
    tip_commit_id: tipCommitId,
    is_remote: isRemote,
    remote_name: remoteName,
    additions,
    deletions: additions,
    files_changed: additions,
    commits_ahead_of_base: additions,
    commits_behind_base: 0,
  };
}

function makeInvoke(overrides: Partial<Record<string, InvokeFn>> = {}): InvokeFn {
  const invokeFn: InvokeFn = async (cmd, args) => {
    const override = overrides[cmd];
    if (override) return override(cmd, args);
    if (cmd === "cmd_resolve_repo") {
      const path = String(args?.repoPath ?? "");
      return { path, name: path.split("/").pop(), is_bare: false } as never;
    }
    if (cmd === "cmd_list_branches") {
      return snapshotFor(String(args?.repoPath)).branches as never;
    }
    if (cmd === "cmd_get_status") {
      return snapshotFor(String(args?.repoPath)).statuses as never;
    }
    if (cmd === "cmd_list_tags") return { tags: [], truncated: false } as never;
    // Idle by default; suites that care park an operation via overrides.
    if (cmd === "cmd_repo_operation") return null as never;
    if (cmd === "cmd_stash_list") return { entries: [], truncated: false } as never;
    if (cmd === "cmd_branch_stats") return statsFor(String(args?.repoPath)) as never;
    if (cmd === "cmd_watch_repo") return String(args?.repoPath) as never;
    if (cmd === "cmd_unwatch_repo") return undefined as never;
    if (cmd === "cmd_note_tab_activated") return undefined as never;
    if (cmd === "cmd_set_recent_menu") return undefined as never;
    if (cmd === "cmd_get_file_diff")
      return { text: `diff ${args?.filePath}`, truncated: false } as never;
    if (cmd === "cmd_get_commit_diff")
      return { text: `commit ${args?.commitId}`, truncated: false } as never;
    throw new Error(`unexpected command ${cmd}`);
  };
  return invokeFn;
}

function makeStore(invoke: InvokeFn = makeInvoke()) {
  const graph = makeGraph();
  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: graph.api,
    filter: makeFilter(),
  });
  return { store, graph };
}

describe("explicit repository trust", () => {
  afterEach(() => cancelPrompt());
  const preview = { path: "/canonical/repo", git_dir: "/canonical/repo/.git", common_dir: "/canonical/repo/.git", identity: "opaque-native-identity", scope: "none", worktrees: 1 };

  it.each([false, true])("does no repository work before approval, including broken-tab restore (%s)", async allowBroken => {
    const calls: string[] = [];
    const invokeFn: InvokeFn = async command => {
      calls.push(command);
      if (command === "cmd_resolve_repo") throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: explicit approval required");
      if (command === "cmd_repository_trust") return preview as never;
      throw new Error(`Unexpected pre-trust work: ${command}`);
    };
    const { store, graph } = makeStore(invokeFn);
    const opening = store.openRepo("/alias", { allowBroken });
    await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("Trust this repository?"));
    expect(get(store).currentPath).toBeNull();
    expect(get(store).openTabs).toEqual([]);
    expect(graph.loaded).toEqual([]);
    // The prompt may also offer the repository's parent folder, so it reads that
    // folder's metadata (`cmd_inspect_trusted_folder`: a directory snapshot, no
    // Git, nothing of the repository). Here that read fails, so no folder is
    // offered and the prompt is the plain one asserted above.
    const beforeApproval = ["cmd_resolve_repo", "cmd_repository_trust", "cmd_inspect_trusted_folder"];
    expect(calls).toEqual(beforeApproval);
    cancelPrompt();
    expect(await opening).toBe(false);
    expect(calls).toEqual(beforeApproval);
    expect(get(store).currentPath).toBeNull();
  });

  it("grants only the displayed identity, then resolves again before publishing", async () => {
    let approved = false;
    const order: string[] = [];
    const invokeFn = makeInvoke({
      cmd_resolve_repo: async () => {
        order.push("resolve");
        if (!approved) throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED");
        return { path: preview.path, name: "repo", is_bare: false } as never;
      },
      cmd_repository_trust: async () => preview as never,
      cmd_grant_repository_trust: async (_command, args) => {
        expect(args).toEqual({ repoPath: preview.path, expectedIdentity: preview.identity });
        approved = true;
        order.push("grant");
        return undefined as never;
      },
      cmd_watch_repo: async () => { order.push("watch"); return preview.path as never; },
    });
    const { store } = makeStore(invokeFn);
    const opening = store.openRepo("/alias");
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    expect(get(store).currentPath).toBeNull();
    completePrompt(true);
    expect(await opening).toBe(true);
    expect(order).toEqual(["resolve", "grant", "resolve", "watch"]);
    expect(get(store).currentPath).toBe(preview.path);
    const activeId = get(store).activeTabId;
    if (!activeId) throw new Error("approved repository did not become active");
    await store.closeTab(activeId);
  });

  it("keeps a changed or failed grant closed even during restore", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_resolve_repo: async () => { throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED"); },
      cmd_repository_trust: async () => preview as never,
      cmd_grant_repository_trust: async () => { throw new Error("Repository changed while trust was being requested"); },
    }));
    const opening = store.openRepo("/alias", { allowBroken: true });
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    completePrompt(true);
    expect(await opening).toBe(false);
    expect(get(store).currentPath).toBeNull();
    expect(get(store).error).toContain("Repository changed");
  });
});

describe("pathsTrustedForBackground", () => {
  it("keeps parked repositories in membership and out of background work", () => {
    const tabs = [
      { path: "/r/live" },
      { path: "/r/parked", parked: true },
      { path: "/r/active", parked: true },
      { path: "/r/untrusted", trustRequired: true },
    ];
    expect(pathsTrustedForBackground(tabs, "/r/active")).toEqual({
      activeKey: "/r/active",
      retainedKeys: ["/r/live", "/r/parked", "/r/active"],
      // The active tab is never left out, even if it is marked parked.
      liveKeys: ["/r/live", "/r/active"],
    });
  });
});

describe("restored untrusted tabs", () => {
  afterEach(() => {
    cancelPrompt();
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  const REFUSED = "/r/refused";
  const TRUSTED = "/r/ok";
  const preview = {
    path: REFUSED,
    git_dir: `${REFUSED}/.git`,
    common_dir: `${REFUSED}/.git`,
    identity: "opaque-native-identity",
    scope: "none" as const,
    worktrees: 1,
  };

  function persisted(paths: string[], activePath: string) {
    return memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        epoch: 1,
        tabs: paths.map((path) => ({
          path,
          pinned: false,
          viewTab: "work",
          searchQuery: "",
          selectedBranch: null,
        })),
        activePath,
        recents: [],
        lastClosed: [],
        collapsedGroups: [],
      }),
    });
  }

  function refusalCalls() {
    const calls: string[] = [];
    const state = { granted: false };
    const base = makeInvoke({
      cmd_repository_trust: async () => preview as never,
      cmd_grant_repository_trust: async () => {
        state.granted = true;
        return undefined as never;
      },
    });
    const invoke: InvokeFn = async (command, args) => {
      calls.push(command);
      const path = String(args?.repoPath ?? "");
      if (
        !state.granted &&
        path === REFUSED &&
        command !== "cmd_resolve_repo" &&
        command !== "cmd_repository_trust" &&
        command !== "cmd_grant_repository_trust"
      ) {
        throw new IpcError("repository_trust_required", `REPOSITORY_TRUST_REQUIRED: Open ${REFUSED} in GitPulse and trust it`);
      }
      return base(command, args);
    };
    return { calls, invoke };
  }

  function restoredStore(paths: string[], activePath: string, invoke: InvokeFn) {
    return createRepoStore({
      invoke,
      storage: persisted(paths, activePath),
      caseInsensitive: true,
      graph: makeGraph().api,
      filter: makeFilter(),
    });
  }

  it("prompts to trust a restored tab whose hydrate was refused, then re-hydrates", async () => {
    const { calls, invoke } = refusalCalls();
    const store = restoredStore([REFUSED], REFUSED, invoke);
    await store.restoreWorkspace();
    expect(get(promptState)).toBeNull();
    expect(calls).not.toContain("cmd_repository_trust");
    expect(get(store).trustRequired).toBe(true);
    const id = get(store).activeTabId;
    if (!id) throw new Error("restored tab did not become active");

    const activating = store.activateTab(id);
    await vi.waitFor(() => expect(get(promptState)?.options.confirmLabel).toBe("Trust and Open"));
    completePrompt(true);
    await activating;

    const trustAt = calls.indexOf("cmd_repository_trust");
    const grantAt = calls.indexOf("cmd_grant_repository_trust");
    const rehydrateAt = calls.findIndex(
      (command, index) => index > grantAt && (command === "cmd_list_branches" || command === "cmd_get_status"),
    );
    expect(trustAt).toBeGreaterThanOrEqual(0);
    expect(grantAt).toBeGreaterThan(trustAt);
    expect(rehydrateAt).toBeGreaterThan(grantAt);
    expect(get(store).trustRequired).toBe(false);
    expect(get(store).error).toBeNull();
    expect(get(store).currentPath).toBe(REFUSED);
    await store.closeTab(id);
  });

  it("does not prompt when restore activates the refused tab with force", async () => {
    const { calls, invoke } = refusalCalls();
    const store = restoredStore([REFUSED], REFUSED, invoke);
    await store.restoreWorkspace();
    const id = get(store).activeTabId;
    if (!id) throw new Error("restored tab did not become active");
    const before = calls.length;
    await store.activateTab(id, { force: true });
    expect(get(promptState)).toBeNull();
    expect(calls.slice(before)).not.toContain("cmd_repository_trust");
    expect(calls.slice(before)).not.toContain("cmd_grant_repository_trust");
    expect(get(store).trustRequired).toBe(true);
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual([REFUSED]);
    await store.closeTab(id);
  });

  it("leaves the tab and trustRequired set when the prompt is declined", async () => {
    const { invoke } = refusalCalls();
    const store = restoredStore([REFUSED], REFUSED, invoke);
    await store.restoreWorkspace();
    const id = get(store).activeTabId;
    if (!id) throw new Error("restored tab did not become active");
    const activating = store.activateTab(id);
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    cancelPrompt();
    await activating;
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual([REFUSED]);
    expect(get(store).trustRequired).toBe(true);
    expect(get(store).activeTabId).toBe(id);
    await store.closeTab(id);
  });

  it("issues no status, auto-init, or workspace-sync calls for a refused path", async () => {
    vi.useFakeTimers();
    const sync = vi.spyOn(workspaceSync, "scheduleWorkspaceSync");
    const init = vi.spyOn(autoInit, "setScope");
    const { calls, invoke } = refusalCalls();
    const store = restoredStore([REFUSED, TRUSTED], REFUSED, invoke);
    await store.restoreWorkspace();
    expect(get(store).trustRequired).toBe(true);
    expect(get(promptState)).toBeNull();

    const lastSync = sync.mock.calls.at(-1) as [string | null, readonly string[]] | undefined;
    const lastInit = init.mock.calls.at(-1)?.[0];
    expect(sync).toHaveBeenCalled();
    expect(init).toHaveBeenCalled();
    expect(lastSync?.[0] ?? null).toBeNull();
    expect([...(lastSync?.[1] ?? [])]).toEqual([TRUSTED]);
    expect(lastInit?.activeKey ?? null).toBeNull();
    expect([...(lastInit?.retainedKeys ?? [])]).toEqual([TRUSTED]);
    expect(pathsTrustedForBackground(get(store).openTabs, get(store).currentPath)).toEqual({
      activeKey: null,
      retainedKeys: [TRUSTED],
      liveKeys: [TRUSTED],
    });

    sync.mockClear();
    init.mockClear();
    const mark = calls.length;
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS * 2);
    const later = calls.slice(mark);
    expect(later).not.toContain("cmd_get_status");
    expect(later).not.toContain("cmd_list_branches");
    expect(later).not.toContain("cmd_watch_repo");
    expect(later).not.toContain("cmd_branch_stats");
    expect(later).not.toContain("cmd_devcouncil_init");
    expect(later).not.toContain("cmd_workspace_sync");
    const followedUp = sync.mock.calls as [string | null, readonly string[]][];
    expect(followedUp.some(([root, paths]) => root === REFUSED || paths.includes(REFUSED))).toBe(false);
    expect(
      init.mock.calls.some(([scope]) =>
        scope.activeKey === REFUSED || scope.retainedKeys.includes(REFUSED),
      ),
    ).toBe(false);
  });
});

describe("a snapshot deferred under load", () => {
  afterEach(() => vi.useRealTimers());
  const DEFERRAL =
    "git status deferred under load after 2.013s: the git spawn rate limit admitted nothing sooner";

  // Composed the way the app composes it: the store over the one IPC entry
  // point, which owns the retry (src/lib/ipc/invoke.ts).
  it("is neither an error nor retried straight back into the limit", async () => {
    vi.useFakeTimers();
    let snapshots = 0;
    let deferrals = 1;
    const invoke = makeInvoke({
      cmd_get_status: async (_cmd, args) => {
        snapshots += 1;
        if (deferrals > 0) {
          deferrals -= 1;
          throw new IpcError("deferred_under_load", DEFERRAL);
        }
        return snapshotFor(String(args?.repoPath)).statuses as never;
      },
    });
    const { store } = makeStore(withDeferralRetry(invoke as never) as InvokeFn);
    // Not awaited: the open settles only once the retried snapshot does.
    const opening = store.openRepo("/r/deferred");
    await vi.advanceTimersByTimeAsync(0);
    const opened = get(store);
    expect(opened.error).toBeNull();
    expect(opened.isLoading).toBe(true);
    const afterOpen = snapshots;

    await vi.advanceTimersByTimeAsync(2_000);
    expect(snapshots, "retried inside the gate's own queue budget").toBe(afterOpen);

    // The first retry lands between the bare backoff and its jittered bound.
    const latestFirstRetry = jitteredRetryDelayMs(1, () => 1);
    await vi.advanceTimersByTimeAsync(latestFirstRetry - 2_000);
    await opening;
    const recovered = get(store);
    expect(snapshots).toBeGreaterThan(afterOpen);
    expect(recovered.error).toBeNull();
    expect(recovered.isLoading).toBe(false);
  });

  it("becomes the error once the retry budget is spent", async () => {
    vi.useFakeTimers();
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        throw new IpcError("deferred_under_load", DEFERRAL);
      },
    });
    const { store } = makeStore(withDeferralRetry(invoke as never) as InvokeFn);
    const opening = store.openRepo("/r/always-deferred");
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    await opening;
    expect(get(store).error).toContain("deferred under load");
    expect(get(store).isLoading).toBe(false);
  });

  it("keeps the snapshot already rendered when a later refresh is deferred", async () => {
    vi.useFakeTimers();
    let defer = false;
    const invoke = makeInvoke({
      cmd_get_status: async (_cmd, args) => {
        if (defer) throw new IpcError("deferred_under_load", DEFERRAL);
        return snapshotFor(String(args?.repoPath)).statuses as never;
      },
    });
    const { store } = makeStore(withDeferralRetry(invoke as never) as InvokeFn);
    const opening = store.openRepo("/r/rendered");
    await vi.advanceTimersByTimeAsync(0);
    await opening;
    const rendered = get(store).branches;
    expect(rendered.length).toBeGreaterThan(0);

    defer = true;
    const refreshing = store.refresh("/r/rendered");
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    await refreshing;
    const after = get(store);
    expect(after.branches).toEqual(rendered);
    expect(after.error).toContain("deferred under load");
  });
});

describe("repository content revisions", () => {
  it("advances on an identical full snapshot without turning unrelated publications into content changes", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/content");
    const initial = get(store.contentRevisions)["/r/content"];
    expect(initial).toBeTruthy();
    for (let i = 0; i < 100; i++) store.setError(null);
    expect(get(store.contentRevisions)["/r/content"]).toBe(initial);
    await store.refresh();
    expect(get(store.contentRevisions)["/r/content"]).not.toBe(initial);
  });

  it("never publishes a superseded or failed snapshot as fresh content", async () => {
    const slow = deferred<unknown>();
    let call = 0;
    const { store } = makeStore(makeInvoke({ cmd_get_status: async () => {
      call++;
      if (call === 2) return slow.promise as never;
      if (call === 4) throw new Error("snapshot unavailable");
      return snapshotFor("/r/content").statuses as never;
    } }));
    await store.openRepo("/r/content");
    const opened = get(store.contentRevisions)["/r/content"];
    // The second refresh waits for the slow first one and reads once more
    // (hydrateFlight.ts), so both snapshots land and each advances the revision.
    const pending = store.refresh();
    const queued = store.refresh();
    slow.resolve(snapshotFor("/r/content").statuses);
    await pending;
    await queued;
    const current = get(store.contentRevisions)["/r/content"];
    expect(current).not.toBe(opened);
    // A snapshot that fails (call 4) publishes nothing as fresh content.
    await store.refresh();
    expect(get(store.contentRevisions)["/r/content"]).toBe(current);
  });

  it("does not reuse a closed repository's revision or retain closed repositories indefinitely", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/content");
    const initial = get(store.contentRevisions)["/r/content"];
    const activeId = get(store).activeTabId;
    if (!activeId) throw new Error("approved repository did not become active");
    await store.closeTab(activeId);
    await store.openRepo("/r/content");
    expect(get(store.contentRevisions)["/r/content"]).not.toBe(initial);
    for (let i = 0; i < 20; i++) {
      const activeId = get(store).activeTabId;
    if (!activeId) throw new Error("approved repository did not become active");
    await store.closeTab(activeId);
      await store.openRepo(`/r/content-${i}`);
      expect(Object.keys(get(store.contentRevisions))).toHaveLength(1);
    }
  });
});

describe("repoStore.setError", () => {
  afterEach(() => vi.restoreAllMocks());

  it("routes to errorNotice without touching persistent state.error; a second setError(null) does not republish", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    store.setError("boom");
    expect(get(store).errorNotice?.message).toBe("boom");
    expect(get(store).error).toBeNull();
    let publishes = 0;
    const unsub = store.subscribe(() => {
      publishes += 1;
    });
    publishes = 0;
    store.setError(null);
    expect(get(store).errorNotice).toBeNull();
    expect(get(store).error).toBeNull();
    expect(publishes).toBe(1);
    publishes = 0;
    store.setError(null);
    expect(get(store).errorNotice).toBeNull();
    expect(publishes).toBe(0);
    unsub();
  });

  it("still records a truthy error in diagnostics when the value is unchanged", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    const spy = vi.spyOn(diagnostics, "error");
    store.setError("boom");
    const firstId = get(store).errorNotice?.id;
    store.setError("boom");
    const secondId = get(store).errorNotice?.id;
    expect(spy).toHaveBeenCalledTimes(2);
    expect(spy).toHaveBeenNthCalledWith(1, "repo", "boom");
    expect(spy).toHaveBeenNthCalledWith(2, "repo", "boom");
    expect(get(store).errorNotice?.message).toBe("boom");
    expect(secondId).toBeGreaterThan(firstId ?? 0);
    expect(get(store).error).toBeNull();
  });
});

describe("repoStore.setError and the internal-error sentence", () => {
  afterEach(() => vi.restoreAllMocks());

  it("shows the internal-error sentence as a transient notice without logging it as a fault of its own", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    const spy = vi.spyOn(diagnostics, "error");
    store.setError(INTERNAL_ERROR_COPY);
    expect(get(store).errorNotice?.message).toBe(INTERNAL_ERROR_COPY);
    expect(get(store).error).toBeNull();
    expect(spy).not.toHaveBeenCalled();
  });
});

describe("repoStore tabs", () => {
  it("opens a new repository on Work, not Graph", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    expect(get(store).activeTab).toBe("work");
  });

  it("opens a second repo as a new tab without inheriting the first selection", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    await store.selectFileDiff("README.md");
    expect(get(store).selectedFilePath).toBe("README.md");
    expect(get(store).selectedIsStaged).toBe(false);
    // Diff is a section of History now, so "landed on the diff" is two facts:
    // the view, and the lens it is showing.
    expect(get(store).activeTab).toBe("history");
    expect(get(store).viewSections.history).toBe("diff");

    await store.openRepo("/r/beta");
    const state = get(store);
    expect(state.openTabs).toHaveLength(2);
    expect(state.currentPath).toBe("/r/beta");
    expect(state.selectedFilePath).toBeNull();
    expect(state.selectedDiff).toBeNull();
    expect(state.activeTab).toBe("work");
    expect(state.currentBranch).toBe("/r/beta-main");
  });

  it("clears the shared file selection when the editor closes its last tab", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    store.selectFilePath("README.md");
    expect(get(store).selectedFilePath).toBe("README.md");

    store.selectFilePath(null);
    expect(get(store).selectedFilePath).toBeNull();
  });

  it("remembers whether the selected worktree diff is the staged side", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/dual");
    await store.selectFileDiff("README.md", true);
    expect(get(store).selectedIsStaged).toBe(true);
    await store.selectFileDiff("README.md", false);
    expect(get(store).selectedIsStaged).toBe(false);
    await store.selectCommitDiff("abc");
    expect(get(store).selectedIsStaged).toBe(false);
    expect(get(store).selectedFilePath).toBeNull();
  });

  it("restores per-tab selection when switching back", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    await store.selectFileDiff("README.md");
    const alphaId = get(store).activeTabId!;
    await store.openRepo("/r/beta");
    await store.activateTab(alphaId);
    const state = get(store);
    expect(state.currentPath).toBe("/r/alpha");
    expect(state.selectedFilePath).toBe("README.md");
    expect(state.activeTab).toBe("history");
    expect(state.viewSections.history).toBe("diff");
    expect(state.selectedDiff).toBe("diff README.md");
  });

  /**
   * The terminal dock belongs to one repository tab.
   *
   * It used to be a single workspace-wide preference, so opening a shell in
   * one repository opened the dock over every other repository the user
   * switched to — and because `TerminalDock` hosts a panel for the active tab
   * whenever the dock is open, and a panel spawns a shell on mount, it also
   * started a PTY in each. The user's way out was to hide the terminal every
   * time they wanted to read another repository.
   */
  describe("terminal dock scope", () => {
    it("does not open on a second repository because the first one has it open", async () => {
      const { store } = makeStore();
      await store.openRepo("/r/alpha");
      const alphaId = get(store).activeTabId!;
      expect(store.setTerminalOpen(true)).toBe(true);
      expect(get(store).terminalOpen).toBe(true);

      await store.openRepo("/r/beta");
      // The regression: this read `true`, and the dock hosted — and spawned —
      // a shell in /r/beta that nobody asked for.
      expect(get(store).currentPath).toBe("/r/beta");
      expect(get(store).terminalOpen).toBe(false);

      await store.activateTab(alphaId);
      expect(get(store).terminalOpen).toBe(true);
    });

    it("keeps each tab's dock state independent in both directions", async () => {
      const { store } = makeStore();
      await store.openRepo("/r/alpha");
      const alphaId = get(store).activeTabId!;
      await store.openRepo("/r/beta");
      const betaId = get(store).activeTabId!;

      store.setTerminalOpen(true);
      await store.activateTab(alphaId);
      expect(get(store).terminalOpen).toBe(false);
      store.setTerminalOpen(true);
      await store.activateTab(betaId);
      expect(get(store).terminalOpen).toBe(true);

      // Closing beta's dock must not close alpha's.
      store.setTerminalOpen(false);
      expect(get(store).terminalOpen).toBe(false);
      await store.activateTab(alphaId);
      expect(get(store).terminalOpen).toBe(true);
    });

    it("toggles only the active tab and reports whether anything changed", async () => {
      const { store } = makeStore();
      await store.openRepo("/r/alpha");
      expect(store.toggleTerminal()).toBe(true);
      expect(get(store).terminalOpen).toBe(true);
      expect(store.toggleTerminal()).toBe(true);
      expect(get(store).terminalOpen).toBe(false);
      // A set to the value it already holds is a no-op, which is what lets a
      // caller that opens the dock to reveal something tell the two apart.
      expect(store.setTerminalOpen(false)).toBe(false);
      expect(store.setTerminalOpen(true)).toBe(true);
    });

    it("refuses to record a dock with no repository open", async () => {
      const { store } = makeStore();
      expect(store.setTerminalOpen(true)).toBe(false);
      expect(store.toggleTerminal()).toBe(false);
      expect(get(store).terminalOpen).toBe(false);
    });

    it("persists per tab and restores each tab's own dock state", async () => {
      const storage = memoryStorage();
      const graph = makeGraph();
      const make = () =>
        createRepoStore({
          invoke: makeInvoke(),
          storage,
          caseInsensitive: true,
          graph: graph.api,
          filter: makeFilter(),
        });

      const first = make();
      await first.openRepo("/r/alpha");
      const alphaId = get(first).activeTabId!;
      first.setTerminalOpen(true);
      await first.openRepo("/r/beta");
      expect(get(first).terminalOpen).toBe(false);
      await first.activateTab(alphaId);

      const blob = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE)!);
      expect(blob.tabs.find((tab: { path: string }) => tab.path === "/r/alpha").terminalOpen).toBe(true);
      expect(blob.tabs.find((tab: { path: string }) => tab.path === "/r/beta").terminalOpen).toBe(false);
      // Additive on the schema: the blob is still version 1, so an older
      // build reads these tabs instead of falling into legacy recovery.
      expect(blob.version).toBe(1);

      const second = make();
      await second.restoreWorkspace();
      const restoredAlpha = get(second).openTabs.find((tab) => tab.path === "/r/alpha")!;
      const restoredBeta = get(second).openTabs.find((tab) => tab.path === "/r/beta")!;
      await second.activateTab(restoredAlpha.id);
      expect(get(second).terminalOpen).toBe(true);
      await second.activateTab(restoredBeta.id);
      expect(get(second).terminalOpen).toBe(false);
    });

    it("treats a blob with no terminalOpen field as every dock closed", async () => {
      const storage = memoryStorage({
        [STORAGE_KEY_WORKSPACE]: JSON.stringify({
          version: 1,
          tabs: [
            { path: "/r/alpha", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null },
          ],
          activePath: "/r/alpha",
          recents: [],
          lastClosed: [],
        }),
      });
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage,
        caseInsensitive: true,
        graph: makeGraph().api,
        filter: makeFilter(),
      });
      await store.restoreWorkspace();
      // Opening a dock is what spawns a shell, so an absent field — and any
      // non-boolean a hand-edited blob might carry — must mean "closed".
      expect(get(store).terminalOpen).toBe(false);
    });
  });

  /**
   * Closing a repository tab unmounts its terminal panel, which kills every
   * shell in it. That was silent. It became likely enough to matter once the
   * dock went per repository: before, only the repository in front could be
   * holding one, so the shell you killed was the shell you were looking at.
   */
  describe("closing a tab that holds live shells", () => {
    function withTerminals(counts: Record<string, number>) {
      const graph = makeGraph();
      const asked: string[] = [];
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage: memoryStorage(),
        caseInsensitive: true,
        graph: graph.api,
        filter: makeFilter(),
        terminals: {
          countFor: (path) => {
            asked.push(path);
            return counts[path] ?? 0;
          },
        },
      });
      return { store, asked };
    }

    it("closes without asking when nothing is running", async () => {
      const { store } = withTerminals({});
      await store.openRepo("/r/alpha");
      await store.closeTab(get(store).activeTabId!);
      expect(get(promptState)).toBeNull();
      expect(get(store).openTabs).toEqual([]);
    });

    it("asks before ending a shell, and keeps the tab when refused", async () => {
      const { store } = withTerminals({ "/r/alpha": 1 });
      await store.openRepo("/r/alpha");
      const id = get(store).activeTabId!;

      const closing = store.closeTab(id);
      await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("End the terminal session?"));
      cancelPrompt();
      await closing;

      // Refusing must leave the tab — and its shell — exactly as they were.
      expect(get(store).openTabs).toHaveLength(1);
      expect(get(store).activeTabId).toBe(id);
    });

    it("says when some sessions are agents hosted from other checkouts of the repository", async () => {
      // An agent in a worktree with no tab of its own runs in its repository's
      // tab (taskLaunches.hostTabFor). Closing that tab used to end it; it now
      // keeps running under Sessions, and the question says so.
      const graph = makeGraph();
      const store = createRepoStore({
        invoke: makeInvoke(), storage: memoryStorage(), caseInsensitive: true, graph: graph.api, filter: makeFilter(),
        terminals: { countFor: () => 3, hostedFor: () => 2 },
      });
      await store.openRepo("/r/alpha");
      const closing = store.closeTab(get(store).activeTabId!);
      await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("End 3 terminal sessions?"));
      expect(get(promptState)?.options.message).toContain("2 of them are agents working in another worktree of this repository, hosted here; they keep running.");
      cancelPrompt();
      await closing;
      expect(get(store).openTabs).toHaveLength(1);
    });

    it("closes once the user confirms", async () => {
      const { store } = withTerminals({ "/r/alpha": 2 });
      await store.openRepo("/r/alpha");

      const closing = store.closeTab(get(store).activeTabId!);
      await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("End 2 terminal sessions?"));
      completePrompt(true);
      await closing;

      expect(get(store).openTabs).toEqual([]);
    });

    it("guards Close Other Tabs, which never routes through closeTab", async () => {
      const { store } = withTerminals({ "/r/beta": 1 });
      await store.openRepo("/r/alpha");
      const alpha = get(store).activeTabId!;
      await store.openRepo("/r/beta");

      const closing = store.closeOtherTabs(alpha);
      await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("End the terminal session?"));
      cancelPrompt();
      await closing;
      expect(get(store).openTabs).toHaveLength(2);
    });

    it("guards Close Tabs to the Right and counts every repository it would discard", async () => {
      const { store } = withTerminals({ "/r/beta": 2, "/r/gamma": 1 });
      await store.openRepo("/r/alpha");
      const alpha = get(store).activeTabId!;
      await store.openRepo("/r/beta");
      await store.openRepo("/r/gamma");

      const closing = store.closeTabsToTheRight(alpha);
      // Three shells across two repositories, not one repository's worth.
      await vi.waitFor(() => expect(get(promptState)?.options.title).toBe("End 3 terminal sessions?"));
      expect(get(promptState)?.options.message).toContain("these 2 repository tabs");
      cancelPrompt();
      await closing;
      expect(get(store).openTabs).toHaveLength(3);
    });

    it("does not ask about repositories it is not closing", async () => {
      const { store } = withTerminals({ "/r/alpha": 3 });
      await store.openRepo("/r/alpha");
      const alpha = get(store).activeTabId!;
      await store.openRepo("/r/beta");

      // Closing beta must not warn about alpha's three shells.
      await store.closeTab(get(store).activeTabId!);
      expect(get(promptState)).toBeNull();
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/alpha"]);
      expect(get(store).activeTabId).toBe(alpha);
    });

    it("closes rather than trapping the tab when the counter throws", async () => {
      const graph = makeGraph();
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage: memoryStorage(),
        caseInsensitive: true,
        graph: graph.api,
        filter: makeFilter(),
        terminals: {
          countFor: () => {
            throw new Error("registry unavailable");
          },
        },
      });
      await store.openRepo("/r/alpha");
      await store.closeTab(get(store).activeTabId!);
      // Fails OPEN: an unclosable repository tab is worse than a missing
      // warning, and the count is a courtesy, not a safety interlock.
      expect(get(promptState)).toBeNull();
      expect(get(store).openTabs).toEqual([]);
    });

    it("abandons the first close rather than hanging when a second is asked for", async () => {
      // Holding ⌘W issues a close per microtask, so a second confirmation can
      // arrive while the first is still open. `modalStore.begin` retires the
      // superseded prompt as cancelled, so the first awaiter must resolve —
      // not close the tab, and not hang forever holding it.
      const { store } = withTerminals({ "/r/alpha": 1, "/r/beta": 1 });
      await store.openRepo("/r/alpha");
      const alpha = get(store).activeTabId!;
      await store.openRepo("/r/beta");
      const beta = get(store).activeTabId!;

      const first = store.closeTab(beta);
      await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
      const second = store.closeTab(alpha);
      await vi.waitFor(() => expect(get(promptState)?.options.message).toContain("/r/alpha"));

      await first; // must settle, superseded
      expect(get(store).openTabs).toHaveLength(2);

      completePrompt(true);
      await second;
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/beta"]);
    });

    it("treats a nonsense count as nothing running", async () => {
      const graph = makeGraph();
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage: memoryStorage(),
        caseInsensitive: true,
        graph: graph.api,
        filter: makeFilter(),
        terminals: { countFor: () => Number.NaN },
      });
      await store.openRepo("/r/alpha");
      await store.closeTab(get(store).activeTabId!);
      expect(get(promptState)).toBeNull();
      expect(get(store).openTabs).toEqual([]);
    });
  });

  it("drops a stale open when a faster second open of another repo wins the UI", async () => {
    const slow = deferred<{ path: string; name: string; is_bare: boolean }>();
    let resolveCount = 0;
    const invoke = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        const path = String(args?.repoPath);
        resolveCount += 1;
        if (path === "/r/slow") return slow.promise as never;
        return { path, name: "fast", is_bare: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    const slowOpen = store.openRepo("/r/slow");
    await store.openRepo("/r/fast");
    expect(get(store).currentPath).toBe("/r/fast");
    slow.resolve({ path: "/r/slow", name: "slow", is_bare: false });
    await slowOpen;
    const state = get(store);
    expect(state.openTabs).toHaveLength(2);
    expect(state.currentPath).toBe("/r/fast");
    expect(state.currentBranch).toBe("/r/fast-main");
    expect(resolveCount).toBe(2);
  });

  it("marks a tab whose checkout vanished and drops it from background work", async () => {
    const init = vi.spyOn(autoInit, "setScope");
    const { store } = makeStore();
    await store.openRepo("/r/kept");
    await store.openRepo("/r/removed");
    await store.activateTab(get(store).openTabs[0].id);
    init.mockClear();

    store.markRepoGone("/r/removed");

    const tabs = get(store).openTabs;
    // Flagged, not closed: pin, group and terminals stay with the tab.
    expect(tabs.map((tab) => tab.path)).toEqual(["/r/kept", "/r/removed"]);
    const gone = tabs.find((tab) => tab.path === "/r/removed");
    expect(gone?.missing).toBe(true);
    expect(gone?.error).toMatch(/no longer exists/);
    expect(tabs.find((tab) => tab.path === "/r/kept")?.missing).toBe(false);
    // The scope every background consumer reads (auto-init, live index,
    // workspace sync) no longer carries it, so nothing re-reports it.
    expect([...(init.mock.calls.at(-1)?.[0]?.retainedKeys ?? [])]).toEqual(["/r/kept"]);
    expect(pathsTrustedForBackground(tabs, "/r/removed")).toEqual({
      activeKey: null,
      retainedKeys: ["/r/kept"],
      liveKeys: ["/r/kept"],
    });
    init.mockRestore();
  });

  it("clears the vanished mark when the checkout comes back and hydrates", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/back");
    store.markRepoGone("/r/back");
    expect(get(store).openTabs[0].missing).toBe(true);
    await store.refresh("/r/back");
    expect(get(store).openTabs[0].missing).toBe(false);
    expect(get(store).openTabs[0].error).toBeNull();
  });

  it("ignores a vanished path that no tab holds", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    store.markRepoGone("/r/other");
    expect(get(store).openTabs[0].missing).toBe(false);
    expect(get(store).openTabs[0].error).toBeNull();
  });

  it("ignores watcher events for repos that are not open", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    await store.handleRepoChanged("/r/not-open");
    expect(get(store).currentPath).toBe("/r/alpha");
  });

  it("closes the active tab and activates its neighbor", async () => {
    const { store, graph } = makeStore();
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    await store.openRepo("/r/c");
    await store.closeActiveTab();
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/a", "/r/b"]);
    expect(get(store).currentPath).toBe("/r/b");
    expect(graph.evicted).toContain("/r/c");
  });

  it("opens past the 24 repositories the native watch table once capped it", async () => {
    const { store } = makeStore();
    for (let i = 0; i < 40; i += 1) {
      expect(await store.openRepo(`/r/repo-${i}`)).toBe(true);
    }
    expect(get(store).openTabs).toHaveLength(40);
    expect(get(store).error).toBeNull();
  });

  it("keeps a broken restored tab instead of pretending it opened", async () => {
    const invoke = makeInvoke({
      cmd_resolve_repo: async () => {
        throw new Error("Cannot access path");
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/missing/repo", { allowBroken: true });
    const state = get(store);
    expect(state.openTabs).toHaveLength(1);
    expect(state.openTabs[0].error).toMatch(/unavailable|Cannot access/i);
  });

  it("keeps lastClosed when reopen resolve fails", async () => {
    let failB = false;
    const invoke = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        const path = String(args?.repoPath);
        if (failB && path === "/r/b") throw new Error("missing");
        return { path, name: path.split("/").pop(), is_bare: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    await store.closeActiveTab();
    expect(get(store).lastClosed[0]).toBe("/r/b");
    failB = true;
    await store.reopenLastClosed();
    expect(get(store).lastClosed[0]).toBe("/r/b");
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/a"]);
    expect(get(store).currentPath).toBe("/r/a");
  });

  it("reorders tabs by id without changing the active repository, and persists the order", async () => {
    vi.useFakeTimers();
    try {
      const storage = memoryStorage();
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage,
        caseInsensitive: true,
        graph: makeGraph().api,
        filter: makeFilter(),
      });
      await store.openRepo("/r/a");
      await store.openRepo("/r/b");
      await store.openRepo("/r/c");
      const activeId = get(store).activeTabId;
      const first = get(store).openTabs[0];
      store.moveTabToEdge(first.id, "end");
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/c", "/r/a"]);
      expect(get(store).activeTabId).toBe(activeId);
      store.moveTabBy(first.id, -1);
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/a", "/r/c"]);
      store.moveTabBy("missing", 1);
      store.moveTabToEdge("missing", "start");
      store.moveTabBy(first.id, 0);
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/b", "/r/a", "/r/c"]);
      vi.advanceTimersByTime(300);
      const persisted = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
        tabs?: Array<{ path: string }>;
        activePath?: string;
      };
      expect(persisted.tabs?.map((tab) => tab.path)).toEqual(["/r/b", "/r/a", "/r/c"]);
      expect(persisted.activePath).toBe("/r/c");
    } finally {
      vi.useRealTimers();
    }
  });

  it("restores persisted tabs, view, and the previously active repo", async () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [
          { path: "/r/one", pinned: false, viewTab: "diff", searchQuery: "feat:", selectedBranch: "main" },
          { path: "/r/two", pinned: true, viewTab: "health", searchQuery: "", selectedBranch: null },
        ],
        activePath: "/r/two",
        recents: ["/r/two", "/r/one"],
        lastClosed: ["/r/old"],
      }),
    });
    const graph = makeGraph();
    const store = createRepoStore({
      invoke: makeInvoke(),
      storage,
      caseInsensitive: true,
      graph: graph.api,
      filter: makeFilter(),
    });
    await store.restoreWorkspace();
    const state = get(store);
    expect(state.openTabs.map((tab) => tab.path)).toEqual(["/r/one", "/r/two"]);
    expect(state.currentPath).toBe("/r/two");
    // `health` is a retired id: it became a section of Insights, and a
    // restored session must land on that section rather than on the view's
    // default pane.
    expect(state.activeTab).toBe("insights");
    expect(state.viewSections.insights).toBe("health");
    expect(state.openTabs.find((tab) => tab.path === "/r/two")?.pinned).toBe(true);
    expect(state.lastClosed).toEqual(["/r/old"]);
    expect(graph.shown[graph.shown.length - 1]).toBe("/r/two");
  });

  it("keeps persisted tab order when the middle tab is the previously active repo", async () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [
          { path: "/r/left", pinned: false, viewTab: "history", searchQuery: "", selectedBranch: null },
          { path: "/r/mid", pinned: false, viewTab: "diff", searchQuery: "wip", selectedBranch: "main" },
          { path: "/r/right", pinned: true, viewTab: "health", searchQuery: "", selectedBranch: null },
        ],
        activePath: "/r/mid",
        recents: ["/r/mid", "/r/right", "/r/left"],
        lastClosed: [],
      }),
    });
    const graph = makeGraph();
    const store = createRepoStore({
      invoke: makeInvoke(),
      storage,
      caseInsensitive: true,
      graph: graph.api,
      filter: makeFilter(),
    });
    await store.restoreWorkspace();
    const state = get(store);
    expect(state.openTabs.map((tab) => tab.path)).toEqual(["/r/left", "/r/mid", "/r/right"]);
    expect(state.currentPath).toBe("/r/mid");
    // The blob was written by a build that still had a Diff tab. Restoring it
    // must land on History showing the diff — not on Work, and not on
    // History's default Graph pane, either of which would look to the user
    // like the app lost where they were.
    expect(state.activeTab).toBe("history");
    expect(state.viewSections.history).toBe("diff");
    expect(state.openTabs[2]?.pinned).toBe(true);
    expect(graph.shown[graph.shown.length - 1]).toBe("/r/mid");
  });

  it("removes a successfully reopened path from lastClosed", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    await store.closeActiveTab();
    expect(get(store).lastClosed[0]).toBe("/r/b");
    await store.reopenLastClosed();
    expect(get(store).currentPath).toBe("/r/b");
    expect(get(store).lastClosed).not.toContain("/r/b");
  });

  it("never fetches the graph itself: the App effect is the single load owner", async () => {
    const { store, graph } = makeStore();
    await store.openRepo("/r/owner-a");
    await store.openRepo("/r/owner-b");
    await store.activateTab(get(store).openTabs[0].id);
    // openRepo + activateTab used to call graph.loadGraph directly here,
    // doubling every fetch with the App-level effect.
    expect(graph.loaded).toEqual([]);

    // Closing the active tab activates its neighbor: still no store-side
    // fetch, and the neighbor's epoch bumps so the App effect refetches
    // exactly once for it.
    await store.closeActiveTab();
    expect(graph.loaded).toEqual([]);
    expect(graph.shown).toContain("/r/owner-b");
    expect(get(store).currentPath).toBe("/r/owner-b");
  });

  it("hands out strictly rising session generations across opens, activations, and closes", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/gen-a");
    const genA = get(store).generation;
    expect(genA).toBeGreaterThanOrEqual(1);

    // A brand-new tab must not reuse an earlier generation: a restarted
    // counter would let a pre-close in-flight fetch pass the fresh session's
    // guard (F3).
    await store.openRepo("/r/gen-b");
    const genB = get(store).generation;
    expect(genB).toBeGreaterThan(genA);

    await store.activateTab(get(store).openTabs[0].id);
    // The SAME session (/r/gen-a) strictly rises on every activation. It may
    // equal another live session's absolute value — the guard is per session
    // id — but a generation is never handed out twice for one tab id.
    const genA2 = get(store).generation;
    expect(genA2).toBeGreaterThan(genA);

    // /r/gen-a is active; closing it re-activates /r/gen-b on a newer epoch.
    await store.closeActiveTab();
    expect(get(store).currentPath).toBe("/r/gen-b");
    expect(get(store).generation).toBeGreaterThan(genA2);
  });

  it("writes a pending workspace change when the page is hidden or closed", async () => {
    // The quit flush listened for `pagehide` on `document`, but the browser
    // fires it at `window` and window events never reach document listeners,
    // so a change inside the debounce window was lost on close.
    const listeners = new Map<string, Set<() => void>>();
    const win = {
      addEventListener: (type: string, fn: () => void) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(fn);
      },
      removeEventListener: (type: string, fn: () => void) => void listeners.get(type)?.delete(fn),
    };
    vi.stubGlobal("window", win);
    try {
      const storage = memoryStorage();
      const filter = makeFilter();
      const store = createRepoStore({
        invoke: makeInvoke(),
        storage,
        caseInsensitive: true,
        graph: makeGraph().api,
        filter,
      });
      await store.openRepo("/r/quit-a");
      store.flushPersistedWorkspace();
      // The search box is debounced state: it waits for the persist timer.
      filter.setSearch("needle");
      const read = () => (JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
        tabs?: Array<{ searchQuery?: string }>;
      }).tabs?.[0]?.searchQuery ?? "";
      expect(read()).toBe("");
      for (const fn of listeners.get("pagehide") ?? []) fn();
      expect(read()).toBe("needle");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("types a commit message without republishing the repository state", async () => {
    // ft-0ff882a6: the draft lived on the session, so each keystroke replaced
    // the session, rebuilt the active tab's row and notified every subscriber.
    const { store } = makeStore();
    await store.openRepo("/r/draft-a");
    let published = 0;
    const unsubscribe = store.subscribe(() => (published += 1));
    const rowBefore = get(store).openTabs[0];
    published = 0;
    let drafts = 0;
    const unsubscribeDraft = store.commitDraft.subscribe(() => (drafts += 1));
    drafts = 0;
    const message = "fix: keep the draft out of the repository state";
    for (let i = 1; i <= message.length; i += 1) store.commitDraft.set(message.slice(0, i));
    expect(published).toBe(0);
    expect(drafts).toBe(message.length);
    expect(get(store.commitDraft)).toBe(message);
    expect(get(store).openTabs[0]).toBe(rowBefore);
    unsubscribe();
    unsubscribeDraft();
  });

  it("notifies currentPath subscribers only when the active repository changes", async () => {
    // Effects key on this instead of `$repoStore.currentPath`, which re-runs
    // them on every publish: a status poll, a loading flag, an error.
    const { store } = makeStore();
    await store.openRepo("/r/path-a");
    const seen: (string | null)[] = [];
    let published = 0;
    const unsubscribe = store.subscribe(() => (published += 1));
    const unsubscribePath = store.currentPath.subscribe((path) => seen.push(path));
    published = 0;
    store.setError("unrelated");
    store.setError(null);
    expect(published).toBe(2);
    expect(seen).toEqual(["/r/path-a"]);
    await store.openRepo("/r/path-b");
    expect(seen.at(-1)).toBe("/r/path-b");
    const switched = seen.length;
    store.setError("unrelated again");
    expect(seen).toHaveLength(switched);
    unsubscribe();
    unsubscribePath();
  });

  it("keeps one draft per tab and drops a closed tab's draft", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/draft-a");
    const a = get(store).activeTabId!;
    store.commitDraft.set("draft for a");
    await store.openRepo("/r/draft-b");
    const b = get(store).activeTabId!;
    expect(get(store.commitDraft)).toBe("");
    store.commitDraft.set("draft for b");
    await store.activateTab(a);
    expect(get(store.commitDraft)).toBe("draft for a");
    await store.closeTab(b);
    expect(store.commitDraft.read(b)).toBe("");
    // Reopening the closed repository starts a fresh message, as before.
    await store.openRepo("/r/draft-b");
    expect(get(store.commitDraft)).toBe("");
  });

  it("skips storage writes and recent-menu IPC while only unpersisted state changes", async () => {
    const counts = { setItem: 0, menu: 0 };
    const storage = memoryStorage();
    const baseSetItem = storage.setItem;
    storage.setItem = (key, value) => {
      counts.setItem += 1;
      baseSetItem(key, value);
    };
    const invoke = makeInvoke({
      cmd_set_recent_menu: async () => {
        counts.menu += 1;
        return undefined as never;
      },
    });
    const graph = makeGraph();
    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: graph.api,
      filter: makeFilter(),
    });
    await store.openRepo("/r/persist-a");

    counts.setItem = 0;
    counts.menu = 0;

    store.commitDraft.set("fix: handle");
    store.commitDraft.set("fix: handle edge");
    await store.setAmending(true);

    expect(counts.setItem).toBe(0);
    expect(counts.menu).toBe(0);

    await store.setActiveTab("history", "diff");
    expect(counts.setItem).toBeGreaterThan(0);
    const persistedNow = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
      tabs?: Array<{ path: string; viewTab: string; viewSections?: Record<string, string> }>;
    };
    expect(persistedNow.tabs?.[0]).toMatchObject({
      path: "/r/persist-a",
      viewTab: "history",
      viewSections: { history: "diff" },
    });
  });
});

describe("repoStore persistence debounce", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function makePersistCountingStore() {
    // Count persisted-write BATCHES via the authoritative workspace key
    // (savePersistedWorkspace also touches legacy keys in the same batch).
    const counts = { setItem: 0, menu: 0 };
    const storage = memoryStorage();
    const baseSetItem = storage.setItem;
    storage.setItem = (key, value) => {
      if (key === STORAGE_KEY_WORKSPACE) counts.setItem += 1;
      baseSetItem(key, value);
    };
    const invoke = makeInvoke({
      cmd_set_recent_menu: async () => {
        counts.menu += 1;
        return undefined as never;
      },
    });
    const filter = makeFilter();
    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: makeGraph().api,
      filter,
    });
    return { store, filter, counts, storage };
  }

  it("coalesces rapid persisted-state changes into one write after the trailing delay", async () => {
    vi.useFakeTimers();
    const { store, filter, counts, storage } = makePersistCountingStore();
    await store.openRepo("/r/debounce");
    counts.setItem = 0;

    // Three keystrokes of a persisted field: no synchronous writes at all.
    filter.setSearch("a");
    filter.setSearch("ab");
    filter.setSearch("abc");
    expect(counts.setItem).toBe(0);

    vi.advanceTimersByTime(300);
    expect(counts.setItem).toBe(1);
    const persistedNow = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
      tabs?: Array<{ path: string; searchQuery: string }>;
    };
    expect(persistedNow.tabs?.[0]).toMatchObject({ path: "/r/debounce", searchQuery: "abc" });

    // The trailing timer is one-shot: no further writes without new changes.
    vi.advanceTimersByTime(600);
    expect(counts.setItem).toBe(1);
  });

  it("rebuilds the native menu only when recents actually change", async () => {
    vi.useFakeTimers();
    const { store, filter, counts } = makePersistCountingStore();
    await store.openRepo("/r/menu-a");
    await store.openRepo("/r/menu-b");
    counts.menu = 0;

    // Search keystrokes flush with unchanged recents: no menu rebuilds.
    filter.setSearch("x");
    await vi.advanceTimersByTimeAsync(300);
    filter.setSearch("xy");
    await vi.advanceTimersByTimeAsync(300);
    expect(counts.menu).toBe(0);

    store.removeRecent("/r/menu-a");
    await vi.advanceTimersByTimeAsync(300);
    expect(counts.menu).toBe(1);
  });
});

describe("repoStore canonical identity", () => {
  function makeResolvingInvoke(
    overrides: Partial<Record<string, InvokeFn>> = {},
    resolve?: (path: string) => { path: string; name: string; is_bare: boolean },
  ): InvokeFn {
    const base = makeInvoke(overrides);
    return async (cmd, args) => {
      if (!resolve && cmd === "cmd_resolve_repo") {
        const path = String(args?.repoPath ?? "");
        return { path, name: path.split("/").pop(), is_bare: false } as never;
      }
      if (resolve && cmd === "cmd_resolve_repo") {
        return resolve(String(args?.repoPath ?? "")) as never;
      }
      return base(cmd, args);
    };
  }

  it("dedupes tabs when an alias resolves to an already-open canonical repo", async () => {
    const invoke = makeResolvingInvoke({}, (raw) =>
      raw.startsWith("/link/")
        ? { path: "/r/real", name: "real", is_bare: false }
        : { path: raw, name: raw.split("/").pop() ?? raw, is_bare: false },
    );
    const { store } = makeStore(invoke);
    await store.openRepo("/r/real");
    await store.selectFileDiff("README.md");
    const realId = get(store).activeTabId!;
    const realDiff = get(store).selectedDiff;

    // Opening through a symlink alias must land on the existing canonical
    // tab, not spawn a second one for the same physical repository.
    await store.openRepo("/link/alias");
    const state = get(store);
    expect(state.openTabs).toHaveLength(1);
    expect(state.openTabs[0].id).toBe(realId);
    expect(state.openTabs[0].path).toBe("/r/real");
    expect(state.activeTabId).toBe(realId);
    // The canonical tab's own selection survives the alias re-open.
    expect(get(store).selectedDiff).toBe(realDiff);

    // A second alias of the same target dedupes too.
    await store.openRepo("/link/other");
    expect(get(store).openTabs).toHaveLength(1);
  });

  it("subscribes and unsubscribes the watcher under the canonical path", async () => {
    const watched: string[] = [];
    const unwatched: string[] = [];
    const invoke = makeResolvingInvoke(
      {
        cmd_watch_repo: async (_cmd, args) => {
          watched.push(String(args?.repoPath));
          return undefined as never;
        },
        cmd_unwatch_repo: async (_cmd, args) => {
          unwatched.push(String(args?.repoPath));
          return undefined as never;
        },
      },
      (raw) =>
        raw.startsWith("/link/")
          ? { path: "/r/real", name: "real", is_bare: false }
          : { path: raw, name: raw.split("/").pop() ?? raw, is_bare: false },
    );
    const { store } = makeStore(invoke);
    await store.openRepo("/link/repo");
    expect(watched).toEqual(["/r/real"]);

    await store.closeActiveTab();
    expect(unwatched).toEqual(["/r/real"]);
  });

  it("adopts a restored broken alias once it opens successfully, keeping its draft", async () => {
    let ghostResolves = false;
    const invoke = makeResolvingInvoke({}, (raw) => {
      if (raw === "/r/ghost") {
        if (!ghostResolves) throw new Error("Cannot access path");
        return { path: "/r/real", name: "real", is_bare: false };
      }
      return { path: raw, name: raw.split("/").pop() ?? raw, is_bare: false };
    });
    const storage = memoryStorage();
    const graph = makeGraph();
    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: graph.api,
      filter: makeFilter(),
    });

    // Restore-shaped entry: the alias cannot be resolved yet, so the tab
    // stays string-normalized under the raw path.
    await store.openRepo("/r/ghost", { allowBroken: true });
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/ghost"]);
    expect(get(store).error ?? "").toMatch(/unavailable|Cannot access/i);
    store.commitDraft.set("wip notes");

    // The volume comes back; retrying the alias adopts the canonical identity.
    ghostResolves = true;
    await store.openRepo("/r/ghost");
    const state = get(store);
    expect(state.openTabs.map((tab) => tab.path)).toEqual(["/r/real"]);
    expect(state.currentPath).toBe("/r/real");
    expect(state.error).toBeNull();
    // Draft state travels from the alias tab to its canonical successor.
    expect(get(store.commitDraft)).toBe("wip notes");
    // No stale alias entry lingers to resurrect a duplicate tab later.
    expect(state.lastClosed).not.toContain("/r/ghost");

    // Persisted shape is canonical after the first successful open.
    const persisted = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
      tabs?: Array<{ path: string }>;
      activePath?: string | null;
    };
    expect(persisted.tabs?.map((tab) => tab.path)).toEqual(["/r/real"]);
    expect(persisted.activePath).toBe("/r/real");
  });

  it("keeps the surviving canonical tab's draft over the alias's when merging", async () => {
    let ghostResolves = false;
    const invoke = makeResolvingInvoke({}, (raw) => {
      if (raw === "/r/ghost") {
        if (!ghostResolves) throw new Error("Cannot access path");
        return { path: "/r/real", name: "real", is_bare: false };
      }
      return { path: raw, name: raw.split("/").pop() ?? raw, is_bare: false };
    });
    const { store } = makeStore(invoke);
    // Canonical tab first, with its own draft.
    await store.openRepo("/r/real");
    store.commitDraft.set("canonical draft");
    const realId = get(store).activeTabId!;

    // Broken alias opened afterwards stays a separate tab until healed.
    await store.openRepo("/r/ghost", { allowBroken: true });
    store.commitDraft.set("alias draft");
    expect(get(store).openTabs).toHaveLength(2);

    ghostResolves = true;
    await store.openRepo("/r/ghost");
    const state = get(store);
    expect(state.openTabs).toHaveLength(1);
    expect(state.openTabs[0].id).toBe(realId);
    expect(get(store.commitDraft)).toBe("canonical draft");
  });
});

describe("repoStore branch stats", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  it("merges churn from cmd_branch_stats into the loaded branches", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/stats-a");

    await flushMicro();
    const state = get(store);
    expect(state.statsPending).toBe(false);
    expect(state.branches[0]).toMatchObject({
      name: "/r/stats-a-main",
      tip_commit_id: "abc",
      additions: 10,
      deletions: 2,
      files_changed: 3,
      commits_ahead_of_base: 4,
      commits_behind_base: 1,
      compared_to: "/r/stats-a-main",
    });
  });

  it("ignores a churn update whose tip no longer matches the loaded branch", async () => {
    const invoke = makeInvoke({
      cmd_branch_stats: async (_cmd, args) => statsFor(String(args?.repoPath), "old-tip") as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/stale-tip");
    await flushMicro();
    const state = get(store);
    expect(state.branches[0]).toMatchObject({ additions: 0, deletions: 0 });
    expect(state.branches[0].compared_to).toBeUndefined();
    expect(state.statsPending).toBe(false);
  });

  it("discards a stats response that lands after the session generation moved on, then asks again for the live one", async () => {
    const stale = deferred<unknown>();
    let calls = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async (_cmd, args) => {
        if (args?.repoPath !== "/r/race-a") return statsFor(String(args?.repoPath)) as never;
        calls += 1;
        return (calls === 1 ? stale.promise : statsFor("/r/race-a")) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/race-a");
    expect(get(store).statsPending).toBe(true);

    await store.openRepo("/r/race-b");
    await store.activateTab(get(store).openTabs[0].id);
    const staleReport = statsFor("/r/race-a");
    staleReport.updates[0].additions = 99;
    stale.resolve(staleReport);
    await vi.waitFor(() => expect(get(store).statsPending).toBe(false));

    const state = get(store);
    expect(state.currentPath).toBe("/r/race-a");
    // The response that landed late was dropped; the numbers are the live generation's own.
    expect(state.branches[0].additions).toBe(10);
    expect(state.branches[0].compared_to).toBe("/r/race-a-main");
    // One drain for the old generation, one hand-over to the live one; no duplicate.
    expect(calls).toBe(2);
  });

  it("runs one stats fetch while refreshes race and merges once it settles", async () => {
    const stats = deferred<unknown>();
    let count = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async () => {
        count += 1;
        return stats.promise as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/dedupe");

    const first = store.refresh();
    const second = store.refresh();
    await Promise.all([first, second]);
    stats.resolve(statsFor("/r/dedupe"));
    await flushMicro();

    expect(count).toBe(1);
    expect(get(store).branches[0].additions).toBe(10);
    expect(get(store).statsPending).toBe(false);
  });

  it("keeps statsPending true until the fetch settles", async () => {
    const stats = deferred<unknown>();
    const invoke = makeInvoke({ cmd_branch_stats: async () => stats.promise as never });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/pending");

    expect(get(store).statsPending).toBe(true);
    stats.resolve(statsFor("/r/pending"));
    await flushMicro();
    expect(get(store).statsPending).toBe(false);
  });

  it("clears statsPending on failure without surfacing an error", async () => {
    const stats = deferred<never>();
    const invoke = makeInvoke({ cmd_branch_stats: async () => stats.promise as never });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/fail-stats");

    expect(get(store).statsPending).toBe(true);
    stats.reject(new Error("Command not found: cmd_branch_stats"));
    await flushMicro();

    const state = get(store);
    expect(state.statsPending).toBe(false);
    expect(state.error).toBeNull();
    expect(state.branches[0].additions).toBe(0);
    expect(state.branches[0].deletions).toBe(0);
    expect(state.branches[0].compared_to).toBeUndefined();
  });

  it("drains capped reports until capped is false, keeping every batch", async () => {
    const path = "/r/drain";
    const branches = [
      branchFor(`${path}-main`, "abc", { is_current: true }),
      branchFor("feature-a", "tip-a"),
      branchFor("feature-b", "tip-b"),
      branchFor("feature-c", "tip-c"),
    ];
    const batches = [
      { compared_to: `${path}-main`, updates: [churnFor("feature-a", "tip-a", 11)], computed: 1, cached: 0, capped: true },
      { compared_to: `${path}-main`, updates: [churnFor("feature-b", "tip-b", 22)], computed: 1, cached: 0, capped: true },
      { compared_to: `${path}-main`, updates: [churnFor("feature-c", "tip-c", 33)], computed: 1, cached: 0, capped: false },
    ];
    let calls = 0;
    const invoke = makeInvoke({
      cmd_list_branches: async () => branches as never,
      cmd_branch_stats: async () => batches[calls++] as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo(path);
    await flushMicro();

    expect(calls).toBe(3);
    const names = get(store).branches;
    // Earlier batches must survive later ones: each merges into the CURRENT
    // session branches, not a stale copy.
    expect(names.find((b) => b.name === "feature-a")?.additions).toBe(11);
    expect(names.find((b) => b.name === "feature-b")?.additions).toBe(22);
    expect(names.find((b) => b.name === "feature-c")?.additions).toBe(33);
    expect(get(store).statsPending).toBe(false);
  });

  it("coalesces intermediate stats publishes every 8 batches and on drain", async () => {
    const path = "/r/coalesce";
    const branches = [
      branchFor(`${path}-main`, "abc", { is_current: true }),
      ...Array.from({ length: 16 }, (_, i) => branchFor(`f-${i}`, `tip-${i}`)),
    ];
    let calls = 0;
    const invoke = makeInvoke({
      cmd_list_branches: async () => branches as never,
      cmd_branch_stats: async () => {
        const i = calls++;
        return {
          compared_to: `${path}-main`,
          updates: [churnFor(`f-${i}`, `tip-${i}`, i + 1)],
          computed: 1,
          cached: 0,
          capped: i < 15,
        } as never;
      },
    });
    const { store } = makeStore(invoke);
    const sums: number[] = [];
    store.subscribe((s) => {
      if (s.currentPath !== path) return;
      sums.push(
        s.branches.filter((b) => b.name.startsWith("f-")).reduce((n, b) => n + b.additions, 0)
      );
    });
    await store.openRepo(path);
    await flushMicro();

    expect(calls).toBe(16);
    expect(STATS_PUBLISH_EVERY).toBe(8);
    const last = get(store)
      .branches.filter((b) => b.name.startsWith("f-"))
      .reduce((n, b) => n + b.additions, 0);
    expect(last).toBe(136);
    // Without coalescing the running sum would change on every batch (16
    // distinct totals). Coalescing publishes at batch 8 and 16.
    const distinct = new Set(sums.filter((n) => n > 0));
    expect(distinct.size).toBeLessThan(8);
    expect(distinct.has(136)).toBe(true);
  });

  it("stops draining at the named batch bound instead of looping forever", async () => {
    let calls = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async () => {
        calls += 1;
        return { compared_to: "x", updates: [], computed: 0, cached: 96, capped: true } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/bound");
    await flushMicro();

    expect(calls).toBe(STATS_DRAIN_MAX_BATCHES);
    expect(get(store).statsPending).toBe(false);
  });

  it("keeps earlier drain batches and degrades cleanly when a later batch fails", async () => {
    const path = "/r/drain-fail";
    let calls = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async () => {
        calls += 1;
        if (calls === 1) {
          return {
            compared_to: `${path}-main`,
            updates: [churnFor(`${path}-main`, "abc", 7)],
            computed: 1,
            cached: 0,
            capped: true,
          } as never;
        }
        throw new Error("backend hiccup");
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo(path);
    await flushMicro();

    expect(calls).toBe(2);
    const state = get(store);
    expect(state.branches[0].additions).toBe(7);
    expect(state.statsPending).toBe(false);
    expect(state.error).toBeNull();
  });

  it("applies churn independently when a local branch shares its name with a remote-tracking entry", async () => {
    const path = "/r/clash";
    const branches = [
      // A local branch literally named origin/foo...
      branchFor("origin/foo", "tip-local", { is_current: true }),
      // ...and remote origin's foo, whose update carries the same display name.
      branchFor("origin/foo", "tip-remote", { is_remote: true, remote_name: "origin" }),
    ];
    const invoke = makeInvoke({
      cmd_list_branches: async () => branches as never,
      cmd_branch_stats: async () =>
        ({
          compared_to: `${path}-main`,
          updates: [
            churnFor("origin/foo", "tip-local", 3),
            churnFor("origin/foo", "tip-remote", 9, true, "origin"),
          ],
          computed: 2,
          cached: 0,
          capped: false,
        }) as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo(path);
    await flushMicro();

    const state = get(store);
    const local = state.branches.find((b) => !b.is_remote && b.name === "origin/foo");
    const remote = state.branches.find((b) => b.is_remote && b.remote_name === "origin");
    expect(local).toMatchObject({ additions: 3 });
    expect(remote).toMatchObject({ additions: 9 });
  });

  it("flags statsFailed on a failed drain and clears it after the next success", async () => {
    const path = "/r/stats-failed";
    let calls = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async () => {
        calls += 1;
        if (calls === 1) throw new Error("Command not found: cmd_branch_stats");
        return statsFor(path) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo(path);
    await flushMicro();

    // Failure: pending is over AND the failure marker is lit, together —
    // rows must not read as "still computing" or as real zeros.
    expect(get(store)).toMatchObject({ statsPending: false, statsFailed: true });

    await store.refresh();
    await flushMicro();
    expect(calls).toBe(2);
    expect(get(store)).toMatchObject({ statsPending: false, statsFailed: false });
    expect(get(store).branches[0].additions).toBe(10);
  });

  it("keeps statsFailed clear when a capped drain recovers mid-flight", async () => {
    const path = "/r/drain-recover";
    const branches = [branchFor(`${path}-main`, "abc", { is_current: true }), branchFor("feat", "tip-f")];
    let calls = 0;
    const invoke = makeInvoke({
      cmd_list_branches: async () => branches as never,
      cmd_branch_stats: async () => {
        calls += 1;
        if (calls < 3) {
          return {
            compared_to: `${path}-main`,
            updates: [],
            computed: 0,
            cached: 96,
            capped: true,
          } as never;
        }
        return { compared_to: `${path}-main`, updates: [churnFor("feat", "tip-f", 5)], computed: 1, cached: 0, capped: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo(path);
    await flushMicro();

    expect(calls).toBe(3);
    expect(get(store)).toMatchObject({ statsPending: false, statsFailed: false });
    expect(get(store).branches.find((b) => b.name === "feat")?.additions).toBe(5);
  });

  it("does not mark the active session statsFailed when an orphaned fetch aborts on generation", async () => {
    const aborted = deferred<unknown>();
    let calls = 0;
    const invoke = makeInvoke({
      cmd_branch_stats: async () => {
        calls += 1;
        return (calls === 1 ? aborted.promise : statsFor("/r/race-fail")) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/race-fail");
    expect(get(store).statsPending).toBe(true);

    await store.openRepo("/r/race-other");
    await store.activateTab(get(store).openTabs[0].id);
    aborted.reject(new Error("aborted"));
    await vi.waitFor(() => expect(get(store).statsPending).toBe(false));

    const state = get(store);
    expect(state.currentPath).toBe("/r/race-fail");
    // The abort is not a failure of THIS session's data; the live generation drained on its own.
    expect(state.statsFailed).toBe(false);
    expect(state.error).toBeNull();
    expect(state.branches[0].compared_to).toBe("/r/race-fail-main");
  });
});

describe("repoStore status poll lifecycle", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    resetEventLoopDelay();
    resetForegroundFocus();
    vi.useRealTimers();
  });

  function pollSpies() {
    const setSpy = vi.spyOn(globalThis, "setTimeout");
    const clearSpy = vi.spyOn(globalThis, "clearTimeout");
    const arms = () => setSpy.mock.calls
      .map((call, index) => ({ delay: call[1], handle: setSpy.mock.results[index]?.value }))
      .filter((row) => row.delay === STATUS_POLL_INTERVAL_MS || row.delay === STATUS_POLL_INTERVAL_MS * 4);
    return { setSpy, clearSpy, arms };
  }

  it("schedules one interval per workspace, clears it on tab close, restarts lazily", async () => {
    const { clearSpy, arms } = pollSpies();
    const { store } = makeStore();
    await store.openRepo("/r/poll-a");
    // Re-opening the same workspace must not stack a second interval.
    await store.openRepo("/r/poll-b");
    expect(arms()).toHaveLength(1);
    const handle = arms()[0]?.handle;

    await store.closeTab(get(store).openTabs[0].id);
    expect(clearSpy.mock.calls.some(([timer]) => timer === handle)).toBe(true);

    await store.openRepo("/r/poll-c");
    expect(arms()).toHaveLength(2);
  });

  it("tells subscribers what a poll found moved, since the watcher cannot see nested edits", async () => {
    vi.useFakeTimers();
    let edited = false;
    const row = { path: "docs/guide.md", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 };
    const invoke = makeInvoke({
      cmd_get_status: async (_cmd, args) =>
        (edited ? [row] : snapshotFor(String(args?.repoPath)).statuses) as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/poll-nested");
    const heard: { path: string; kinds: string[]; paths: string[] }[] = [];
    const stop = store.onPolledChange((path, change) => heard.push({ path, kinds: change.kinds, paths: change.paths }));
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS + 100);
    expect(heard, "a quiet poll announces nothing").toEqual([]);
    edited = true;
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS + 100);
    expect(heard).toEqual([{ path: "/r/poll-nested", kinds: ["worktree", "documents"], paths: ["docs/guide.md", "README.md"] }]);
    stop();
  });

  it("restarts polling when a tab closes and another remains", async () => {
    const { clearSpy, arms } = pollSpies();
    const { store } = makeStore();
    await store.openRepo("/r/keep-a");
    await store.openRepo("/r/keep-b");
    expect(arms()).toHaveLength(1);
    const firstHandle = arms()[0]?.handle;

    await store.closeTab(get(store).openTabs[0].id);
    expect(clearSpy.mock.calls.some(([timer]) => timer === firstHandle)).toBe(true);
    expect(get(store).openTabs).toHaveLength(1);
    expect(arms()).toHaveLength(2);
  });

  it("clears the interval when the workspace is restored", async () => {
    const { clearSpy, arms } = pollSpies();
    const { store } = makeStore();
    await store.openRepo("/r/poll-reset");
    expect(arms()).toHaveLength(1);

    await store.restoreWorkspace();
    // Reset stops the old interval; reopening the persisted tab restarts one.
    expect(clearSpy).toHaveBeenCalled();
    expect(arms()).toHaveLength(2);
  });

  it("arms a stretched status poll when the event loop is hard-late", async () => {
    noteEventLoopDelay(800);
    const setSpy = vi.spyOn(globalThis, "setTimeout");
    const { store } = makeStore();
    await store.openRepo("/r/poll-late");
    const delays = setSpy.mock.calls.map((call) => call[1]);
    expect(delays).toContain(STATUS_POLL_INTERVAL_MS * 4);
    expect(delays).not.toContain(STATUS_POLL_INTERVAL_MS);
  });

  it("does not arm a status poll while the document is hidden, and arms one when it returns", async () => {
    const listeners = new Set<() => void>();
    const doc = {
      hidden: true,
      visibilityState: "hidden" as DocumentVisibilityState,
      addEventListener(_type: string, listener: () => void) { listeners.add(listener); },
      removeEventListener(_type: string, listener: () => void) { listeners.delete(listener); },
    };
    vi.stubGlobal("document", doc);
    const setSpy = vi.spyOn(globalThis, "setTimeout");
    const { store } = makeStore();
    await store.openRepo("/r/poll-hidden");
    const pollDelays = () => setSpy.mock.calls.map((call) => call[1]).filter((delay) => delay === STATUS_POLL_INTERVAL_MS);
    expect(pollDelays()).toHaveLength(0);

    doc.hidden = false;
    doc.visibilityState = "visible";
    for (const listener of [...listeners]) listener();
    expect(pollDelays()).toHaveLength(1);
  });

  it("does not arm a status poll while the window is blurred but still visible", async () => {
    // WKWebView leaves visibilityState "visible" when another app is in front.
    // The terminal lives in this document, so hasFocus stays true while it is
    // the focused control. hasFocus false is the window itself losing focus.
    // Focus is registered before blur. Firing every frame listener would arm
    // and then clear, so this test fires one type at a time.
    const frameListeners: { type: string; listener: () => void }[] = [];
    let focused = false;
    const doc = {
      hidden: false,
      visibilityState: "visible" as DocumentVisibilityState,
      hasFocus: () => focused,
      addEventListener(_type: string, _listener: () => void) {},
      removeEventListener(_type: string, _listener: () => void) {},
    };
    const frame = {
      addEventListener(type: string, listener: () => void) { frameListeners.push({ type, listener }); },
      removeEventListener(type: string, listener: () => void) {
        const index = frameListeners.findIndex((entry) => entry.type === type && entry.listener === listener);
        if (index >= 0) frameListeners.splice(index, 1);
      },
    };
    vi.stubGlobal("document", doc);
    vi.stubGlobal("window", frame);
    const setSpy = vi.spyOn(globalThis, "setTimeout");
    const clearSpy = vi.spyOn(globalThis, "clearTimeout");
    const scopes = vi.spyOn(autoInit, "setScope");
    const { store } = makeStore();
    await store.openRepo("/r/poll-blur");
    const pollArms = () => setSpy.mock.calls
      .map((call, index) => ({ delay: call[1], handle: setSpy.mock.results[index]?.value }))
      .filter((row) => row.delay === STATUS_POLL_INTERVAL_MS);
    const fire = (type: string) => {
      for (const entry of frameListeners) if (entry.type === type) entry.listener();
    };
    expect(pollArms()).toHaveLength(0);
    expect(scopes.mock.calls.at(-1)?.[0]).toMatchObject({ visible: false });

    focused = true;
    fire("focus");
    expect(pollArms()).toHaveLength(1);
    const handle = pollArms()[0]?.handle;
    fire("focus");
    expect(pollArms()).toHaveLength(1);
    expect(clearSpy.mock.calls.some(([timer]) => timer === handle)).toBe(false);

    focused = false;
    fire("blur");
    expect(clearSpy.mock.calls.some(([timer]) => timer === handle)).toBe(true);
    expect(pollArms()).toHaveLength(1);

    focused = true;
    fire("focus");
    expect(pollArms()).toHaveLength(2);
  });
});

describe("repoStore watcher coalescing", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function countingLoads(loaded: Record<string, number>): InvokeFn {
    return makeInvoke({
      cmd_list_branches: async (_cmd, args) => {
        const path = String(args?.repoPath);
        loaded[path] = (loaded[path] ?? 0) + 1;
        return [] as never;
      },
    });
  }

  it("collapses a burst of watcher events into one trailing refresh", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/storm");
    loaded["/r/storm"] = 0;

    await store.handleRepoChanged("/r/storm");
    await store.handleRepoChanged("/r/storm");
    await store.handleRepoChanged("/r/storm");
    expect(loaded["/r/storm"]).toBe(0);

    await vi.advanceTimersByTimeAsync(199);
    expect(loaded["/r/storm"]).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(loaded["/r/storm"]).toBe(1);

    // One-shot trailing window: no further refreshes without new events.
    await vi.advanceTimersByTimeAsync(1000);
    expect(loaded["/r/storm"]).toBe(1);
  });

  it("debounces each changed path separately so parallel repos each refresh once", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/storm-x");
    await store.openRepo("/r/storm-y");
    loaded["/r/storm-x"] = 0;
    loaded["/r/storm-y"] = 0;

    for (const suffix of ["x", "y", "x", "y", "x"]) {
      await store.handleRepoChanged(`/r/storm-${suffix}`);
    }
    await vi.advanceTimersByTimeAsync(200);

    expect(loaded["/r/storm-x"]).toBe(1);
    expect(loaded["/r/storm-y"]).toBe(1);
  });

  // Regression: every open tab refreshed in full on each of its own events,
  // so two background repos with agents writing spent the app's entire spawn
  // budget on tabs nobody was looking at. A background tab now refreshes at
  // most once per BACKGROUND_REFRESH_MIN_MS; the active tab is unchanged.
  it("bounds a busy background tab's refreshes while the active tab stays live", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/busy-bg");
    await store.openRepo("/r/active");
    loaded["/r/busy-bg"] = 0;
    loaded["/r/active"] = 0;

    // An agent writing in both every two seconds, for two minutes.
    for (let t = 0; t < 120_000; t += 2_000) {
      await store.handleRepoChanged("/r/busy-bg");
      await store.handleRepoChanged("/r/active");
      await vi.advanceTimersByTimeAsync(2_000);
    }
    await vi.advanceTimersByTimeAsync(BACKGROUND_REFRESH_MIN_MS);

    expect(loaded["/r/active"]).toBe(60);
    // Was 60; now at most one per floor, and the last event is still paid.
    expect(loaded["/r/busy-bg"]).toBeGreaterThanOrEqual(1);
    expect(loaded["/r/busy-bg"]).toBeLessThanOrEqual(
      1 + Math.ceil(150_000 / BACKGROUND_REFRESH_MIN_MS),
    );
  });

  it("lets an activation's hydrate stand in for a background tab's owed refresh", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/owed");
    await store.openRepo("/r/front");
    await store.handleRepoChanged("/r/owed");
    await vi.advanceTimersByTimeAsync(WATCHER_REFRESH_DEBOUNCE_MS);
    await store.handleRepoChanged("/r/owed");
    loaded["/r/owed"] = 0;

    const owedId = get(store).openTabs.find((tab) => tab.path === "/r/owed")!.id;
    await store.activateTab(owedId);
    expect(loaded["/r/owed"]).toBe(1);
    await vi.advanceTimersByTimeAsync(4 * BACKGROUND_REFRESH_MIN_MS);
    expect(loaded["/r/owed"]).toBe(1);
  });

  it("never refreshes a tab closed with a refresh still owed", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/closing");
    await store.openRepo("/r/stays");
    await store.handleRepoChanged("/r/closing");
    await vi.advanceTimersByTimeAsync(WATCHER_REFRESH_DEBOUNCE_MS);
    await store.handleRepoChanged("/r/closing");
    loaded["/r/closing"] = 0;

    const id = get(store).openTabs.find((tab) => tab.path === "/r/closing")!.id;
    await store.closeTab(id);
    await vi.advanceTimersByTimeAsync(4 * BACKGROUND_REFRESH_MIN_MS);
    expect(loaded["/r/closing"]).toBe(0);
  });

  /** Commands in call order, with the repository each was for. */
  function recording(base: InvokeFn = makeInvoke()) {
    const log: Array<[string, string]> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      log.push([cmd, String(args?.repoPath ?? "")]);
      return base(cmd, args);
    };
    return { invoke, log };
  }

  // Regression: a tab switch's hydrate ran as an ordinary read and queued
  // behind background refreshes; the click now earns the post-action credit
  // before its first read.
  it("credits a user's activation before its hydrate, and nothing a restore or background open does", async () => {
    const { invoke, log } = recording();
    const { store } = makeStore(invoke);
    await store.openRepo("/r/first");
    const opened = log.map(([cmd]) => cmd);
    expect(opened.indexOf("cmd_note_tab_activated")).toBeGreaterThan(-1);
    expect(opened.indexOf("cmd_note_tab_activated")).toBeLessThan(opened.indexOf("cmd_list_branches"));

    log.length = 0;
    await store.openRepo("/r/agent-checkout", { activate: false });
    expect(log.length, "the background open did its own work").toBeGreaterThan(0);
    expect(
      log.some(([cmd]) => cmd === "cmd_note_tab_activated"),
      "a background open is not a user action",
    ).toBe(false);
    await store.openRepo("/r/second");
    log.length = 0;
    const firstId = get(store).openTabs.find((tab) => tab.path === "/r/first")!.id;
    await store.activateTab(firstId);
    const clicked = log.filter(([, repo]) => repo === "/r/first").map(([cmd]) => cmd);
    expect(clicked[0], "the note precedes every read of the click").toBe("cmd_note_tab_activated");

    log.length = 0;
    await store.activateTab(firstId, { force: true });
    expect(log.length, "the forced activation hydrated").toBeGreaterThan(0);
    expect(log.some(([cmd]) => cmd === "cmd_note_tab_activated"), "restore presents, nobody clicked").toBe(false);
  });

  it("hydrates anyway when the activation note fails", async () => {
    const base = makeInvoke({
      cmd_note_tab_activated: async () => {
        throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: explicit approval required");
      },
    });
    const { invoke, log } = recording(base);
    const { store } = makeStore(invoke);
    await store.openRepo("/r/note-fails");
    expect(log.some(([cmd]) => cmd === "cmd_list_branches")).toBe(true);
    expect(get(store).error).toBeNull();
  });

  it("spends nothing while the window is hidden and pays once when shown", async () => {
    vi.useFakeTimers();
    const listeners = new Map<string, Set<() => void>>();
    const fakeDocument = {
      hidden: false,
      visibilityState: "visible",
      hasFocus: () => true,
      addEventListener: (type: string, fn: () => void) => {
        (listeners.get(type) ?? listeners.set(type, new Set()).get(type)!).add(fn);
      },
      removeEventListener: (type: string, fn: () => void) => listeners.get(type)?.delete(fn),
    };
    vi.stubGlobal("document", fakeDocument);
    try {
      const loaded: Record<string, number> = {};
      const { store } = makeStore(countingLoads(loaded));
      await store.openRepo("/r/hidden");
      // The first event binds the visibility listener.
      await store.handleRepoChanged("/r/hidden");
      await vi.advanceTimersByTimeAsync(WATCHER_REFRESH_DEBOUNCE_MS);
      loaded["/r/hidden"] = 0;

      fakeDocument.hidden = true;
      fakeDocument.visibilityState = "hidden";
      for (let i = 0; i < 300; i += 1) {
        await store.handleRepoChanged("/r/hidden");
        await vi.advanceTimersByTimeAsync(2_000);
      }
      expect(loaded["/r/hidden"]).toBe(0);

      fakeDocument.hidden = false;
      fakeDocument.visibilityState = "visible";
      for (const fn of listeners.get("visibilitychange") ?? []) fn();
      await vi.advanceTimersByTimeAsync(WATCHER_REFRESH_DEBOUNCE_MS);
      expect(loaded["/r/hidden"]).toBe(1);
      await vi.advanceTimersByTimeAsync(4 * BACKGROUND_REFRESH_MIN_MS);
      expect(loaded["/r/hidden"]).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("repoStore diff selection", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  const multiFileCommitDiff = [
    "diff --git a/src/a.rs b/src/a.rs",
    "index aaa..bbb 100644",
    "--- a/src/a.rs",
    "+++ b/src/a.rs",
    "@@ -1 +1 @@",
    "-alpha",
    "+ALPHA",
    "diff --git a/src/b.ts b/src/b.ts",
    "index ccc..ddd 100644",
    "--- a/src/b.ts",
    "+++ b/src/b.ts",
    "@@ -1 +1 @@",
    "-beta",
    "+BETA",
  ].join("\n");

  it("selectCommitFileDiff narrows a commit diff to one file and keeps the commit selected", async () => {
    const invoke = makeInvoke({
      cmd_get_commit_file_diff: async (_cmd, args) => {
        if (args?.filePath === "src/b.ts") {
          return {
            text: "diff --git a/src/b.ts b/src/b.ts\n--- a/src/b.ts\n+++ b/src/b.ts\n@@ -1 +1 @@\n-beta\n+BETA",
            truncated: false,
          } as never;
        }
        return { text: "", truncated: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/commit-file");

    await store.selectCommitFileDiff("c1", "src/b.ts");
    const state = get(store);
    expect(state.selectedCommitId).toBe("c1");
    expect(state.selectedFilePath).toBe("src/b.ts");
    expect(state.selectedDiff).toContain("+BETA");
    expect(state.selectedDiff).not.toContain("ALPHA");
    expect(state.activeTab).toBe("history");
    expect(state.viewSections.history).toBe("diff");
  });

  it("selectCommitFileDiff surfaces backend errors without clobbering the selection", async () => {
    const invoke = makeInvoke({
      cmd_get_commit_file_diff: async () => {
        throw new Error("bad object");
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/commit-file-err");

    await store.selectCommitFileDiff("cX", "src/b.ts");
    // The diff's own error: the repository status error stays untouched (ft-038e6ba5).
    expect(get(store).selectedDiffError).toMatch(/bad object/);
    expect(get(store).error).toBeNull();
  });

  it("applies rapid same-tab selections in click order, not resolve order", async () => {
    const slow = deferred<string>();
    let call = 0;
    const invoke = makeInvoke({
      cmd_get_file_diff: async (_cmd, args) => {
        call += 1;
        if (String(args?.filePath) === "slow.txt") return slow.promise as never;
        return { text: `diff ${args?.filePath}`, truncated: false } as never;
      },
    });
    void call;
    const { store } = makeStore(invoke);
    await store.openRepo("/r/race-select");

    const slowSelect = store.selectFileDiff("slow.txt");
    await store.selectFileDiff("fast.txt");
    expect(get(store).selectedFilePath).toBe("fast.txt");

    // The slow first click settles last; it must not overwrite fast.txt.
    slow.resolve("diff slow.txt" as never);
    await slowSelect;
    await flushMicro();
    expect(get(store).selectedFilePath).toBe("fast.txt");
    expect(get(store).selectedDiff).toBe("diff fast.txt");
  });

  it("drops a stale selection error when a newer selection already won", async () => {
    const failing = deferred<string>();
    const invoke = makeInvoke({
      cmd_get_file_diff: async (_cmd, args) =>
        String(args?.filePath) === "boom.txt"
          ? (failing.promise as never)
          : ({ text: `diff ${args?.filePath}`, truncated: false } as never),
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/race-error");

    const doomed = store.selectFileDiff("boom.txt");
    await store.selectFileDiff("ok.txt");
    failing.reject(new Error("too slow"));
    await doomed;
    await flushMicro();

    const state = get(store);
    expect(state.selectedFilePath).toBe("ok.txt");
    expect(state.error ?? "").not.toMatch(/too slow/);
  });

  it("keeps commit/file selections from clobbering each other across kinds", async () => {
    const slowCommit = deferred<string>();
    const invoke = makeInvoke({
      cmd_get_commit_diff: async () => slowCommit.promise as never,
      cmd_get_file_diff: async (_cmd, args) =>
        ({ text: `diff ${args?.filePath}`, truncated: false }) as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/race-mixed");

    const slowSelect = store.selectCommitDiff("slow-commit");
    await store.selectFileDiff("fresh.txt");
    slowCommit.resolve(multiFileCommitDiff as never);
    await slowSelect;
    await flushMicro();

    expect(get(store).selectedFilePath).toBe("fresh.txt");
    expect(get(store).selectedCommitId).toBeNull();
  });

  it("inspectCommitInHistory highlights the SHA on the graph tab without fetching a full diff", async () => {
    const invoke = makeInvoke({
      cmd_get_commit_diff: async () => {
        throw new Error("must not download the full commit");
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/inspect");
    store.inspectCommitInHistory("deadbeef");
    const state = get(store);
    expect(state.activeTab).toBe("history");
    expect(state.selectedCommitId).toBe("deadbeef");
    expect(state.selectedFilePath).toBeNull();
    expect(state.selectedDiff).toBeNull();
  });

  it("lands on History's commit graph or keeps the list Graph was left on, by how it was asked", async () => {
    // Reflog folded into Graph as the "HEAD moves" list. Naming Graph, or
    // inspecting a commit from elsewhere, asks for the commit graph; arriving
    // at History or switching its section does not change the list.
    const { store } = makeStore(makeInvoke());
    await store.openRepo("/r/lists");
    expect(get(store).historyList).toBe("commits");

    store.setActiveTab("history", "graph");
    store.setHistoryList("moves");
    expect(get(store).historyList).toBe("moves");

    store.setViewSection("history", "diff");
    store.setViewSection("history", "graph");
    expect(get(store).historyList).toBe("moves");
    store.setActiveTab("work");
    store.setActiveTab("history");
    expect(get(store).historyList).toBe("moves");

    store.setActiveTab("history", "graph");
    expect(get(store).historyList).toBe("commits");

    store.setHistoryList("moves");
    store.inspectCommitInHistory("deadbeef");
    expect(get(store).historyList).toBe("commits");

    store.setHistoryList("moves");
    store.setActiveTab("history", "diff");
    expect(get(store).historyList).toBe("moves");
  });

  it("stageSelectivePatch routes staging and unstaging to the matching commands", async () => {
    const calls: string[] = [];
    const patch = {
      old_path: "a.ts",
      new_path: "a.ts",
      hunks: [],
    };
    const invoke = makeInvoke({
      cmd_stage_selective_patch: async (_cmd, args) => {
        calls.push(`stage ${args?.indexId}`);
        return undefined as never;
      },
      cmd_unstage_selective_patch: async (_cmd, args) => {
        calls.push(`unstage ${args?.indexId}`);
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/patch");
    await store.stageSelectivePatch(patch, true, "422c2b7");
    await store.stageSelectivePatch(patch, false, "19ad5dd");
    expect(calls).toEqual(["stage 422c2b7", "unstage 19ad5dd"]);
  });

  it.each([false, true])("bulk staging stays on its originating repository (staged=%s)", async (is_staged) => {
    const first = deferred<unknown>();
    const paths: string[] = [];
    const mutate: InvokeFn = async (_cmd, args) => {
      paths.push(String(args?.repoPath));
      if (paths.length === 1) await first.promise;
      return undefined as never;
    };
    const { store } = makeStore(makeInvoke({
      cmd_get_status: async () => ["a.ts", "b.ts"].map((path) => ({
        path, status_code: "M", is_staged, is_conflicted: false, additions: 1, deletions: 0,
      })) as never,
      cmd_change_index: mutate,
    }));
    await store.openRepo("/r/origin");
    const batch = is_staged ? store.unstageAll() : store.stageAll();
    await store.openRepo("/r/other");
    first.resolve(undefined);
    expect((await batch).ok).toBe(true);
    expect(paths).toEqual(["/r/origin"]);
  });

  it("stageAll and unstageAll send the exact current selection in one native request", async () => {
    const staged: string[] = [];
    const unstaged: string[] = [];
    const invoke = makeInvoke({
      cmd_get_status: async () =>
        [
          { path: "a.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
          { path: "b.ts", status_code: "M", is_staged: true, is_conflicted: false, additions: 1, deletions: 0 },
        ] as never,
      cmd_change_index: async (_cmd, args) => {
        const selected = args?.filePaths;
        if (!Array.isArray(selected) || !selected.every((p: unknown) => typeof p === "string")) throw new Error("Invalid selection");
        (args?.action === "stage" ? staged : unstaged).push(...selected);
        return selected.length as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/batch");
    await store.stageAll();
    expect(staged).toEqual(["a.ts"]);
    await store.unstageAll();
    expect(unstaged).toEqual(["b.ts"]);
  });

  it.each([false, true])("unstaging a rename includes both index paths (all=%s)", async (all) => {
    const calls: unknown[] = [];
    const { store } = makeStore(makeInvoke({
      cmd_get_status: async () => [{ path: "new.txt", old_path: "old.txt", status_code: "R ", is_staged: true, is_conflicted: false, additions: 0, deletions: 0 }] as never,
      cmd_unstage_file: async (_cmd, args) => { calls.push(args); return undefined as never; },
      cmd_change_index: async (_cmd, args) => { calls.push(args); return undefined as never; },
    }));
    await store.openRepo("/r/rename");
    expect((await (all ? store.unstageAll() : store.unstageFile("new.txt"))).ok).toBe(true);
    expect(calls).toEqual([{ repoPath: "/r/rename", filePaths: ["new.txt", "old.txt"], action: "unstage" }]);
  });

  it("failed bulk activity lasts through recovery refresh and preserves the failure", async () => {
    const refreshed = deferred<unknown>();
    const refreshStarted = deferred<unknown>();
    let mutated = false;
    const { store } = makeStore(makeInvoke({
      cmd_change_index: async () => { mutated = true; throw new Error("Index update stopped after 128 of 129 selected paths: index.lock"); },
      cmd_get_status: async () => {
        if (mutated) { refreshStarted.resolve(undefined); await refreshed.promise; }
        return snapshotFor("/r/batch").statuses as never;
      },
    }));
    await store.openRepo("/r/batch");
    const work = store.stageAll();
    await refreshStarted.promise;
    expect(get(store.mutationActivity)).toEqual({ "/r/batch": ["stage-all"] });
    refreshed.resolve(undefined);
    expect(await work).toMatchObject({ ok: false, error: expect.stringContaining("128 of 129") });
    expect(get(store).errorNotice?.message).toContain("128 of 129");
    expect(get(store).error).toBeNull();
    expect(get(store.mutationActivity)).toEqual({});
  });

  it("stageAll includes remaining working edits of a partially staged file", async () => {
    const calls: unknown[] = [];
    const { store } = makeStore(makeInvoke({
      cmd_get_status: async () => [{ path: "mixed.txt", status_code: "MM", is_staged: true, is_conflicted: false, additions: 3, deletions: 2 }] as never,
      cmd_change_index: async (_cmd, args) => { calls.push(args); return undefined as never; },
    }));
    await store.openRepo("/r/partial");
    expect((await store.stageAll()).ok).toBe(true);
    expect(calls).toEqual([{ repoPath: "/r/partial", filePaths: ["mixed.txt"], action: "stage" }]);
  });

  it("an empty bulk selection succeeds without invoking a mutation", async () => {
    const mutation = vi.fn(async () => undefined as never);
    const { store } = makeStore(makeInvoke({ cmd_get_status: async () => [] as never, cmd_change_index: mutation }));
    await store.openRepo("/r/empty");
    expect(await store.stageAll()).toEqual({ ok: true });
    expect(await store.unstageAll()).toEqual({ ok: true });
    expect(mutation).not.toHaveBeenCalled();
  });

  it("bulk activity lasts through the final refresh and is counted once", async () => {
    const refreshed = deferred<unknown>();
    let mutated = false;
    const { store } = makeStore(makeInvoke({
      cmd_change_index: async () => { mutated = true; return undefined as never; },
      cmd_get_status: async () => {
        if (mutated) await refreshed.promise;
        return snapshotFor("/r/batch").statuses as never;
      },
    }));
    await store.openRepo("/r/batch");
    const work = store.stageAll();
    await vi.waitFor(() => expect(mutated).toBe(true));
    expect(get(store.mutationActivity)).toEqual({ "/r/batch": ["stage-all"] });
    refreshed.resolve(undefined); await work;
    expect(get(store.mutationActivity)).toEqual({});
  });

  it("stageFiles and unstageFiles touch only the files named, and refuse a named conflict", async () => {
    const calls: unknown[] = [];
    const row = (path: string, status_code: string, is_staged: boolean, more = {}) => ({
      path, status_code, is_staged, is_conflicted: false, additions: 1, deletions: 0, ...more,
    });
    const { store } = makeStore(makeInvoke({
      cmd_get_status: async () => [
        row("a.ts", " M", false),
        row("b.ts", " M", false),
        row("conflict.ts", "UU", false, { is_conflicted: true }),
        row("s1.ts", "M ", true),
        row("new.ts", "R ", true, { old_path: "old.ts" }),
      ] as never,
      cmd_change_index: async (_cmd, args) => {
        calls.push(args);
        return undefined as never;
      },
    }));
    await store.openRepo("/r/named");

    // A conflict elsewhere does not stop the named files; a named one does.
    expect((await store.stageFiles(["a.ts"])).ok).toBe(true);
    const refused = await store.stageFiles(["a.ts", "conflict.ts"]);
    expect(refused).toMatchObject({ ok: false });
    expect(refused.error).toContain("conflicts");
    // A staged rename is undone on both of its paths.
    expect((await store.unstageFiles(["new.ts"])).ok).toBe(true);
    // Nothing named, or nothing to do for it, is not "everything".
    expect(await store.stageFiles([])).toEqual({ ok: true });
    expect(await store.unstageFiles(["a.ts", "gone.ts"])).toEqual({ ok: true });
    expect(calls).toEqual([
      { repoPath: "/r/named", filePaths: ["a.ts"], action: "stage" },
      { repoPath: "/r/named", filePaths: ["new.ts", "old.ts"], action: "unstage" },
    ]);
    expect(get(store.mutationActivity)).toEqual({});
  });

  it("listRebaseCommits invokes cmd_list_rebase_commits for the active repository without mutating activity", async () => {
    const calls: Array<{ repoPath: unknown; ontoCommit: unknown }> = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_list_rebase_commits: async (_cmd, args) => {
          calls.push({ repoPath: args?.repoPath, ontoCommit: args?.ontoCommit });
          return [
            { id: "1".repeat(40), summary: "first" },
            { id: "2".repeat(40), summary: "second" },
          ] as never;
        },
      }),
    );
    expect(await store.listRebaseCommits("main")).toEqual([]);
    await store.openRepo("/r/rebase");
    const commits = await store.listRebaseCommits("main");
    expect(commits).toEqual([
      { id: "1".repeat(40), summary: "first" },
      { id: "2".repeat(40), summary: "second" },
    ]);
    expect(calls).toEqual([{ repoPath: "/r/rebase", ontoCommit: "main" }]);
    expect(get(store.mutationActivity)).toEqual({});
  });

  it("a rebase that stopped is a success that carries what it stopped in", async () => {
    const output = {
      status: "paused",
      operation: { kind: "Rebase", pause_reason: "Edit" },
      detail: null,
    };
    const calls: unknown[] = [];
    const { store } = makeStore(makeInvoke({
      cmd_rebase_interactive: async (_cmd, args) => { calls.push(args); return { policy: null, output } as never; },
    }));
    await store.openRepo("/r/rebase");
    const steps = [{ commit_id: "a".repeat(40), action: "Edit" as const }];
    expect(await store.rebaseInteractive("main", steps)).toMatchObject({ ok: true, output });
    expect(calls).toEqual([{ repoPath: "/r/rebase", ontoCommit: "main", steps }]);
  });

  it("interactive rebase uses the same policy outcome and activity owner", async () => {
    const result = deferred<unknown>();
    const { store } = makeStore(makeInvoke({ cmd_rebase_interactive: async () => { await result.promise; throw new Error("Rebase blocked"); } }));
    await store.openRepo("/r/rebase");
    const work = store.rebaseInteractive("main", [{ commit_id: "a".repeat(40), action: "Pick" }]);
    expect(get(store.mutationActivity)).toEqual({ "/r/rebase": ["rebase"] });
    result.resolve(undefined);
    expect(await work).toMatchObject({ ok: false, error: "Rebase blocked" });
    expect(get(store.mutationActivity)).toEqual({});
  });

  it("clear recents persists the empty list while retaining open and recently closed tabs", async () => {
    const storage = memoryStorage();
    const store = createRepoStore({ invoke: makeInvoke(), storage, graph: makeGraph().api, filter: makeFilter() });
    await store.openRepo("/r/a"); await store.openRepo("/r/b");
    await store.closeActiveTab();
    const before = get(store);
    store.clearRecents();
    expect(get(store).recentRepos).toEqual([]);
    expect(get(store).openTabs).toEqual(before.openTabs);
    expect(get(store).lastClosed).toEqual(before.lastClosed);
    expect(JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}").recents).toEqual([]);
  });

  it("quickCommit invokes cmd_quick_commit rather than stage-then-commit", async () => {
    const calls: Array<{ cmd: string; message?: string }> = [];
    const invoke = makeInvoke({
      cmd_quick_commit: async (_cmd, args) => {
        calls.push({ cmd: "cmd_quick_commit", message: String(args?.message) });
        return undefined as never;
      },
      cmd_commit: async (_cmd, args) => {
        calls.push({ cmd: "cmd_commit", message: String(args?.message) });
        return undefined as never;
      },
      cmd_stage_file: async () => {
        calls.push({ cmd: "cmd_stage_file" });
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/quick");
    const outcome = await store.quickCommit("feat: all\n\nbody");
    expect(outcome.ok).toBe(true);
    expect(calls).toEqual([{ cmd: "cmd_quick_commit", message: "feat: all\n\nbody" }]);
  });

  it("quickCommit surfaces a backend refusal without calling cmd_commit", async () => {
    const invoke = makeInvoke({
      cmd_quick_commit: async () => {
        throw new Error("Resolve merge conflicts before committing.");
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/conflicted");
    const outcome = await store.quickCommit("feat: nope");
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("conflict");
    expect(get(store).errorNotice?.message).toContain("conflict");
    expect(get(store).error).toBeNull();
  });

  it("commit and quickCommit forward optional sessionContext when provided", async () => {
    const payloads: Array<{ cmd: string; args: Record<string, unknown> | undefined }> = [];
    const invoke = makeInvoke({
      cmd_commit: async (_cmd, args) => {
        payloads.push({ cmd: "cmd_commit", args });
        return undefined as never;
      },
      cmd_quick_commit: async (_cmd, args) => {
        payloads.push({ cmd: "cmd_quick_commit", args });
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/provenance");

    const sessionContext = {
      sessionId: "desktop-session-42",
      actorKind: "human",
      transcriptPath: "/tmp/transcript.jsonl",
      summary: "desktop staged commit",
    };
    await store.commit("feat: with session", false, null, false, sessionContext);
    await store.commit("feat: without session", false, null);
    await store.quickCommit("feat: quick with session", null, false, sessionContext);
    await store.quickCommit("feat: quick without session", null);

    expect(payloads[0]).toEqual({
      cmd: "cmd_commit",
      args: {
        repoPath: "/r/provenance",
        message: "feat: with session",
        amend: false,
        noVerify: false,
        sessionContext,
      },
    });
    expect(payloads[1]).toEqual({
      cmd: "cmd_commit",
      args: {
        repoPath: "/r/provenance",
        message: "feat: without session",
        amend: false,
        noVerify: false,
      },
    });
    expect(payloads[2]).toEqual({
      cmd: "cmd_quick_commit",
      args: {
        repoPath: "/r/provenance",
        message: "feat: quick with session",
        noVerify: false,
        sessionContext,
      },
    });
    expect(payloads[3]).toEqual({
      cmd: "cmd_quick_commit",
      args: {
        repoPath: "/r/provenance",
        message: "feat: quick without session",
        noVerify: false,
      },
    });
  });

  it("forwards fixupMode amend and reword to cmd_commit and omits it for bare fixup", async () => {
    const payloads: Array<{ cmd: string; args: Record<string, unknown> | undefined }> = [];
    const invoke = makeInvoke({
      cmd_commit: async (_cmd, args) => {
        payloads.push({ cmd: "cmd_commit", args });
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/fixup-modes");

    await store.commit("feat: amended", false, null, false, null, {
      fixupTarget: "deadbeef",
      fixupMode: "amend",
    });
    await store.commit("feat: reworded", false, null, false, null, {
      fixupTarget: "deadbeef",
      fixupMode: "reword",
    });
    await store.commit("", false, null, false, null, {
      fixupTarget: "deadbeef",
    });

    expect(payloads[0]).toEqual({
      cmd: "cmd_commit",
      args: {
        repoPath: "/r/fixup-modes",
        message: "feat: amended",
        amend: false,
        noVerify: false,
        fixupTarget: "deadbeef",
        fixupMode: "amend",
      },
    });
    expect(payloads[1]).toEqual({
      cmd: "cmd_commit",
      args: {
        repoPath: "/r/fixup-modes",
        message: "feat: reworded",
        amend: false,
        noVerify: false,
        fixupTarget: "deadbeef",
        fixupMode: "reword",
      },
    });
    expect(payloads[2]).toEqual({
      cmd: "cmd_commit",
      args: {
        repoPath: "/r/fixup-modes",
        message: "",
        amend: false,
        noVerify: false,
        fixupTarget: "deadbeef",
      },
    });
  });

  it("sends sign-off and a signing choice only when they were asked for", async () => {
    const calls: Array<Record<string, unknown> | undefined> = [];
    const record = async (_cmd: string, args?: Record<string, unknown>) => {
      calls.push(args);
      return undefined as never;
    };
    const { store } = makeStore(makeInvoke({ cmd_commit: record, cmd_quick_commit: record }));
    await store.openRepo("/r/signoff");

    await store.commit("feat: a", false, null, false, null, null, { signoff: true, sign: false });
    await store.quickCommit("feat: b", null, false, null, { signoff: true, sign: true });
    await store.commit("feat: c", false, null, false, null, null, { signoff: false, sign: null });

    const base = { repoPath: "/r/signoff", noVerify: false };
    expect(calls).toEqual([
      { ...base, message: "feat: a", amend: false, signoff: true, sign: false },
      { ...base, message: "feat: b", signoff: true, sign: true },
      { ...base, message: "feat: c", amend: false },
    ]);
  });

  it("forwards noVerify to cmd_commit and cmd_quick_commit and labels empty amend as amend (--no-edit)", async () => {
    const calls: Array<{ cmd: string; args: Record<string, unknown> | undefined }> = [];
    const invoke = makeInvoke({
      cmd_commit: async (_cmd, args) => {
        calls.push({ cmd: "cmd_commit", args });
        return undefined as never;
      },
      cmd_quick_commit: async (_cmd, args) => {
        calls.push({ cmd: "cmd_quick_commit", args });
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/noverify");

    const amendRes = await store.commit("", true, null, true);
    expect(amendRes.ok).toBe(true);
    const quickRes = await store.quickCommit("feat: skip", null, true);
    expect(quickRes.ok).toBe(true);

    expect(calls).toEqual([
      {
        cmd: "cmd_commit",
        args: {
          repoPath: "/r/noverify",
          message: "",
          amend: true,
          noVerify: true,
        },
      },
      {
        cmd: "cmd_quick_commit",
        args: {
          repoPath: "/r/noverify",
          message: "feat: skip",
          noVerify: true,
        },
      },
    ]);
  });
});

describe("repoStore snapshot hydration ordering", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  function statusProbe(statuses: Array<{ path: string }>) {
    return statuses.map((item) => ({
      path: item.path,
      status_code: "M",
      is_staged: false,
      is_conflicted: false,
      additions: 1,
      deletions: 0,
    }));
  }

  it("reads once behind a running snapshot instead of beside it, and the later read wins", async () => {
    // activateTab starts a hydrate at generation N; refresh() asks for more at
    // the SAME N. They used to run side by side and the older answer, landing
    // last, had to be discarded by a run token (F2). They no longer overlap:
    // the second waits for the first and reads once more, so the answer that
    // lands last is also the one read last (hydrateFlight.ts).
    const staleStatus = deferred<unknown>();
    let call = 0;
    let armedAt = Number.POSITIVE_INFINITY;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        if (call === armedAt) return staleStatus.promise as never;
        return statusProbe([{ path: `probe-${call}` }]) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/snapshot-race");

    armedAt = call + 1; // the NEXT status fetch hangs
    const staleLoad = store.refresh();
    const freshLoad = store.refresh();
    await flushMicro();
    // Calls so far: 1 = initial hydration, 2 = the hung load. The second
    // refresh has not started a read beside it.
    expect(call).toBe(armedAt);

    staleStatus.resolve(statusProbe([{ path: "probe-stale" }]));
    await staleLoad;
    await freshLoad;
    await flushMicro();

    // 3 = the read owed behind the first; it landed last and is what shows.
    expect(call).toBe(armedAt + 1);
    const state = get(store);
    expect(state.statuses[0]?.path).toBe("probe-3");
    expect(state.error).toBeNull();
    expect(state.isLoading).toBe(false);
  });

  it("ignores a pre-close hydration that lands after the repo is reopened", async () => {
    const staleStatus = deferred<unknown>();
    let call = 0;
    let armedAt = Number.POSITIVE_INFINITY;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        if (call === armedAt) return staleStatus.promise as never;
        return statusProbe([{ path: `fresh-${call}` }]) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/reincarnated");
    const generationBeforeClose = get(store).generation;

    armedAt = call + 1;
    const hungRefresh = store.refresh();
    await store.closeActiveTab();
    await store.reopenLastClosed();
    expect(get(store).generation).toBeGreaterThan(generationBeforeClose);

    staleStatus.resolve(statusProbe([{ path: "stale-incarnation" }]));
    await hungRefresh;
    await flushMicro();

    const state = get(store);
    expect(state.currentPath).toBe("/r/reincarnated");
    // Calls: 1 = first incarnation, 2 = hung pre-close fetch, 3 = reopen.
    expect(state.statuses[0]?.path).toBe("fresh-3");
    expect(state.error).toBeNull();
  });
});

describe("repoStore status poll publish gating", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("does not republish when a poll returns byte-identical statuses", async () => {
    vi.useFakeTimers();
    let mutate = false;
    const stable = snapshotFor("/r/gate").statuses;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        // Fresh object identities every call; only field values may differ.
        const copy = stable.map((item) => ({ ...item }));
        if (mutate) copy[0] = { ...copy[0], additions: copy[0].additions + 5 };
        return copy as never;
      },
    });
    const { store } = makeStore(invoke);
    let publishes = 0;
    const unsub = store.subscribe(() => {
      publishes += 1;
    });
    await store.openRepo("/r/gate");
    await vi.advanceTimersByTimeAsync(1);
    const baseline = publishes;

    // Two full ticks of identical payloads: neither may reach subscribers.
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS);
    expect(publishes).toBe(baseline);
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS);
    expect(publishes).toBe(baseline);

    // A real change still publishes exactly once per tick.
    mutate = true;
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS);
    expect(publishes).toBe(baseline + 1);

    unsub();
  });

  it("keeps the statuses array identity stable across gated ticks", async () => {
    vi.useFakeTimers();
    const stable = snapshotFor("/r/gate-identity").statuses;
    const invoke = makeInvoke({
      cmd_get_status: async () => stable.map((item) => ({ ...item })) as never,
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/gate-identity");
    await vi.advanceTimersByTimeAsync(1);
    const before = get(store).statuses;

    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS * 2);
    expect(get(store).statuses).toBe(before);
  });
});

describe("repoStore ignore-whitespace preference", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  function diffRecordingInvoke(): { invoke: InvokeFn; calls: Array<Record<string, unknown>> } {
    const calls: Array<Record<string, unknown>> = [];
    const invoke = makeInvoke({
      cmd_get_file_diff: async (_cmd, args) => {
        calls.push({ ...(args as Record<string, unknown>) });
        return { text: `diff ${String(args?.filePath)}`, truncated: false } as never;
      },
    });
    return { invoke, calls };
  }

  it("refetches an open worktree diff exactly once carrying ignoreWhitespace", async () => {
    const { invoke, calls } = diffRecordingInvoke();
    const { store } = makeStore(invoke);
    await store.openRepo("/r/ws-file");
    await store.selectFileDiff("README.md");
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({ filePath: "README.md", isStaged: false, ignoreWhitespace: false });

    calls.length = 0;
    await store.setIgnoreWhitespace(true);
    expect(get(store).selectedIgnoreWhitespace).toBe(true);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({ filePath: "README.md", isStaged: false, ignoreWhitespace: true });

    // Same-value toggle is a no-op: no refetch, no state churn.
    await store.setIgnoreWhitespace(true);
    expect(calls).toHaveLength(1);

    // The recorded preference rides along on later file clicks.
    await store.selectFileDiff("next.txt", true);
    expect(calls).toHaveLength(2);
    expect(calls[1]).toMatchObject({ filePath: "next.txt", isStaged: true, ignoreWhitespace: true });

    await flushMicro();
    expect(get(store).selectedFilePath).toBe("next.txt");
  });

  it("refetches commit, commit-file, range, and compare diffs when ignoreWhitespace toggles", async () => {
    const recorded: Array<[string, Record<string, unknown>]> = [];
    const invoke = makeInvoke({
      cmd_get_commit_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "commit diff", truncated: false, truncation_reason: null } as never;
      },
      cmd_get_commit_file_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "commit file diff", truncated: false, truncation_reason: null } as never;
      },
      cmd_get_range_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "range diff", truncated: false, truncation_reason: null } as never;
      },
      cmd_get_compare_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "compare diff", truncated: false, truncation_reason: null } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/ws-all-kinds");

    // 1. Whole commit diff
    await store.selectCommitDiff("c1");
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_diff",
      { repoPath: "/r/ws-all-kinds", commitId: "c1", ignoreWhitespace: false },
    ]);
    await store.setIgnoreWhitespace(true);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_diff",
      { repoPath: "/r/ws-all-kinds", commitId: "c1", ignoreWhitespace: true },
    ]);

    // 2. Single-file commit diff
    await store.selectCommitFileDiff("c1", "src/a.ts");
    await store.setIgnoreWhitespace(false);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_file_diff",
      { repoPath: "/r/ws-all-kinds", commitId: "c1", filePath: "src/a.ts", ignoreWhitespace: false },
    ]);

    // 3. Range diff
    await store.selectRangeDiff("main", "feat/ws");
    await store.setIgnoreWhitespace(true);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_range_diff",
      { repoPath: "/r/ws-all-kinds", from: "main", to: "feat/ws", filePath: null, ignoreWhitespace: true },
    ]);
    await store.selectRangeFileDiff("main", "feat/ws", "src/r.ts");
    await store.setIgnoreWhitespace(false);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_range_diff",
      { repoPath: "/r/ws-all-kinds", from: "main", to: "feat/ws", filePath: "src/r.ts", ignoreWhitespace: false },
    ]);
    await store.setIgnoreWhitespace(true);
    await flushMicro();

    // 4. Compare diff (whole and single-file)
    await store.selectCompareDiff("base1", "head2");
    await store.setIgnoreWhitespace(false);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_compare_diff",
      { repoPath: "/r/ws-all-kinds", from: "base1", to: "head2", filePath: null, ignoreWhitespace: false },
    ]);

    await store.selectCompareFileDiff("base1", "head2", "src/b.ts");
    await store.setIgnoreWhitespace(true);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_compare_diff",
      { repoPath: "/r/ws-all-kinds", from: "base1", to: "head2", filePath: "src/b.ts", ignoreWhitespace: true },
    ]);
  });

  it("switches merge commit parent index, reloads details, preserves parent on file click/whitespace toggle, and resets on commit change", async () => {
    const recorded: Array<[string, Record<string, unknown>]> = [];
    const detailReloads: Array<[string, number | null, string | undefined]> = [];
    const invoke = makeInvoke({
      cmd_get_commit_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "merge diff", truncated: false, truncation_reason: null } as never;
      },
      cmd_get_commit_file_diff: async (cmd, args) => {
        recorded.push([cmd, { ...(args as Record<string, unknown>) }]);
        return { text: "merge file diff", truncated: false, truncation_reason: null } as never;
      },
    });
    const store = createRepoStore({
      invoke,
      storage: null,
      graph: {
        showRepo: () => {},
        loadGraph: async () => {},
        evict: () => {},
        reloadDetailsForParent: async (commitId, parentIndex, repoPath) => {
          detailReloads.push([commitId, parentIndex, repoPath]);
        },
      },
    });
    await store.openRepo("/r/merge-parent");
    await store.selectCommitDiff("m1");
    expect(get(store).selectedCommitParentIndex).toBeNull();

    // Switch to Parent 2
    store.setCommitParentIndex(2);
    await flushMicro();
    expect(get(store).selectedCommitParentIndex).toBe(2);
    expect(detailReloads).toEqual([["m1", 2, "/r/merge-parent"]]);
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_diff",
      { repoPath: "/r/merge-parent", commitId: "m1", ignoreWhitespace: false, parentIndex: 2 },
    ]);

    // Selecting a file within the same merge commit preserves parentIndex: 2
    await store.selectCommitFileDiff("m1", "main_only.txt");
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_file_diff",
      {
        repoPath: "/r/merge-parent",
        commitId: "m1",
        filePath: "main_only.txt",
        ignoreWhitespace: false,
        parentIndex: 2,
      },
    ]);

    // Toggling ignoreWhitespace preserves parentIndex: 2
    store.setIgnoreWhitespace(true);
    await flushMicro();
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_file_diff",
      {
        repoPath: "/r/merge-parent",
        commitId: "m1",
        filePath: "main_only.txt",
        ignoreWhitespace: true,
        parentIndex: 2,
      },
    ]);

    // Switching back to Parent 1 normalizes to null and omits parentIndex
    store.setCommitParentIndex(1);
    await flushMicro();
    expect(get(store).selectedCommitParentIndex).toBeNull();
    expect(detailReloads.at(-1)).toEqual(["m1", null, "/r/merge-parent"]);
    expect(recorded.at(-1)).toEqual([
      "cmd_get_commit_file_diff",
      {
        repoPath: "/r/merge-parent",
        commitId: "m1",
        filePath: "main_only.txt",
        ignoreWhitespace: true,
      },
    ]);

    // Selecting a different commit resets parentIndex to null
    store.setCommitParentIndex(2);
    await flushMicro();
    expect(get(store).selectedCommitParentIndex).toBe(2);
    await store.selectCommitDiff("c2");
    expect(get(store).selectedCommitParentIndex).toBeNull();
  });

  it("persists selectedIgnoreWhitespace through selectFileDiff without a third argument", async () => {
    const { invoke, calls } = diffRecordingInvoke();
    const { store } = makeStore(invoke);
    await store.openRepo("/r/ws-persist");
    await store.setIgnoreWhitespace(true);
    // One refetch from arming the flag with no selection open yet? None —
    // there was no file-kind selection to refresh.
    expect(calls).toHaveLength(0);

    await store.selectFileDiff("kept.txt", false);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({ filePath: "kept.txt", ignoreWhitespace: true });
    expect(get(store).selectedIgnoreWhitespace).toBe(true);
  });
});

describe("repoStore openTabs identity", () => {
  async function twoTabs() {
    const { store } = makeStore();
    await store.openRepo("/r/tabs-a");
    await store.openRepo("/r/tabs-b");
    return store;
  }

  it("keeps the array when a publish changed no tab entry", async () => {
    const store = await twoTabs();
    const before = get(store).openTabs;
    expect(before).toHaveLength(2);
    // Replaces the active session without touching anything a tab row reads.
    store.selectFilePath("README.md");
    const after = get(store).openTabs;
    expect(get(store).selectedFilePath).toBe("README.md");
    expect(after).toBe(before);
    expect(after[0]).toBe(before[0]);
  });

  it("returns a new array when a tab entry changes", async () => {
    const store = await twoTabs();
    const before = get(store).openTabs;
    await store.activateTab(before[0].id);
    const after = get(store).openTabs;
    expect(after).not.toBe(before);
    expect(after.map((tab) => tab.isActive)).toEqual([true, false]);
  });

  it("returns a new array when tabs are reordered although every row is reused", async () => {
    const store = await twoTabs();
    const before = get(store).openTabs;
    expect(store.moveTabBy(before[1].id, -1)).toBe(true);
    const after = get(store).openTabs;
    expect(after).not.toBe(before);
    expect(after.map((tab) => tab.path)).toEqual(["/r/tabs-b", "/r/tabs-a"]);
    expect(after[0]).toBe(before[1]);
    expect(after[1]).toBe(before[0]);
  });
});

describe("repoStore field stores", () => {
  const file = (path: string, extra: Record<string, unknown> = {}) => ({
    path, status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0, ...extra,
  });

  async function open(statuses: unknown[]) {
    let current = statuses;
    const { store } = makeStore(makeInvoke({ cmd_get_status: async () => current as never }));
    await store.openRepo("/r/fields");
    return { store, set: (next: unknown[]) => { current = next; } };
  }

  function watch<T>(readable: { subscribe: (run: (value: T) => void) => () => void }) {
    const seen: T[] = [];
    const stop = readable.subscribe((value) => seen.push(value));
    return { seen, stop };
  }

  it("statuses, branches and openTabs notify only when their array is replaced", async () => {
    const { store, set } = await open([file("a.ts")]);
    const statuses = watch(store.statuses);
    const branches = watch(store.branches);
    const tabs = watch(store.openTabs);
    expect([statuses.seen.length, branches.seen.length, tabs.seen.length]).toEqual([1, 1, 1]);

    store.selectFilePath("a.ts"); // a publish that touches none of the three
    expect([statuses.seen.length, branches.seen.length, tabs.seen.length]).toEqual([1, 1, 1]);

    set([file("a.ts"), file("b.ts")]);
    await store.refresh("/r/fields", "status");
    expect(statuses.seen).toHaveLength(2);
    expect(statuses.seen[1]).toHaveLength(2);
    expect(branches.seen).toHaveLength(1);
    statuses.stop(); branches.stop(); tabs.stop();
  });

  it("with no repository open, a publish wakes no field-store subscriber", () => {
    const { store } = makeStore();
    const statuses = watch(store.statuses);
    const branches = watch(store.branches);
    const tabs = watch(store.openTabs);
    const conflicts = watch(store.conflictedCount);
    store.setError("first"); // the first projection replaces the constructor's placeholder arrays, once
    const settled = [statuses.seen.length, branches.seen.length, tabs.seen.length, conflicts.seen.length];
    store.setError("second");
    store.setError(null);
    store.setError("third");
    expect([statuses.seen.length, branches.seen.length, tabs.seen.length, conflicts.seen.length]).toEqual(settled);
    // The same shared empty array every time, and one nobody can push into.
    expect(Object.isFrozen(get(store.statuses))).toBe(true);
    expect(get(store.statuses)).toBe(get(store.branches));
    statuses.stop(); branches.stop(); tabs.stop(); conflicts.stop();
  });

  it("counts conflicted and staged files once per statuses array", async () => {
    const { store, set } = await open([file("a.ts", { is_conflicted: true }), file("b.ts", { is_staged: true }), file("c.ts", { is_staged: true })]);
    expect(get(store.conflictedCount)).toBe(1);
    expect(get(store.stagedCount)).toBe(2);
    expect(get(store).conflictedCount).toBe(1);
    const conflicts = watch(store.conflictedCount);
    store.selectFilePath("b.ts");
    expect(conflicts.seen).toEqual([1]);
    set([file("a.ts")]);
    await store.refresh("/r/fields", "status");
    expect(conflicts.seen).toEqual([1, 0]);
    expect(get(store.stagedCount)).toBe(0);
    conflicts.stop();
  });
});

describe("repoStore index and worktree mutations refresh the status facet only", () => {
  const patch = { old_path: "a.ts", new_path: "a.ts", hunks: [] };
  const unit = async () => undefined as never;
  const mixed = [
    { path: "a.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
    { path: "b.ts", status_code: "M", is_staged: true, is_conflicted: false, additions: 1, deletions: 0 },
  ];
  type Store = ReturnType<typeof makeStore>["store"];

  async function afterMutation(mutate: (store: Store) => Promise<unknown>, extra: Partial<Record<string, InvokeFn>> = {}) {
    let recording = false;
    const calls: string[] = [];
    const base = makeInvoke({
      cmd_get_status: async () => mixed as never,
      cmd_stage_file: unit,
      cmd_unstage_file: unit,
      cmd_intent_to_add: unit,
      cmd_set_executable_mode: unit,
      cmd_change_index: unit,
      cmd_stage_selective_patch: unit,
      cmd_unstage_selective_patch: unit,
      cmd_discard_changes: unit,
      cmd_checkout_branch: unit,
      ...extra,
    });
    const invoke: InvokeFn = async (cmd, args) => {
      if (recording) calls.push(cmd);
      return base(cmd, args);
    };
    const { store, graph } = makeStore(invoke);
    await store.openRepo("/r/status-only");
    const loadedBefore = graph.loaded.length;
    const revisionBefore = get(store.contentRevisions)["/r/status-only"];
    recording = true;
    await mutate(store);
    return {
      calls,
      graphLoads: graph.loaded.length - loadedBefore,
      revisionMoved: get(store.contentRevisions)["/r/status-only"] !== revisionBefore,
    };
  }

  const merge = {
    kind: "Merge", current_step: null, total_steps: null, head_ref: "main", incoming_ref: "feature",
    conflicted_paths: ["a.ts"], conflicted_total: 1, available: ["abort"],
  };

  it("with no operation in progress, staging re-reads neither the operation, the branches nor the revision", async () => {
    const { calls, revisionMoved } = await afterMutation((s) => s.stageFile("a.ts"));
    expect(calls).not.toContain("cmd_repo_operation");
    expect(calls).not.toContain("cmd_list_branches");
    expect(revisionMoved).toBe(false);
  });

  it.each([
    ["stageFile", (s: Store) => s.stageFile("a.ts")],
    ["unstageFile", (s: Store) => s.unstageFile("b.ts")],
    ["stage patch", (s: Store) => s.stageSelectivePatch(patch, true, "422c2b7")],
    ["stageAll", (s: Store) => s.stageAll()],
    ["discard", (s: Store) => s.discardChanges("a.ts")],
  ])("mid-merge, %s re-reads the operation and moves the review revision", async (_name, mutate) => {
    const { calls, revisionMoved } = await afterMutation(mutate, { cmd_repo_operation: async () => merge as never });
    expect(calls).toContain("cmd_repo_operation");
    expect(revisionMoved).toBe(true);
  });

  it("intentToAddFile and setExecutableMode invoke their guarded IPC commands with the active repo path", async () => {
    const seen: Array<{ cmd: string; args: unknown }> = [];
    const invoke = makeInvoke({
      cmd_get_status: async () => mixed as never,
      cmd_intent_to_add: async (cmd, args) => { seen.push({ cmd, args }); return undefined as never; },
      cmd_set_executable_mode: async (cmd, args) => { seen.push({ cmd, args }); return undefined as never; },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/staging-modes");

    expect((await store.intentToAddFile("new.ts")).ok).toBe(true);
    expect((await store.setExecutableMode("run.sh", true)).ok).toBe(true);
    expect((await store.setExecutableMode("run.sh", false)).ok).toBe(true);

    expect(seen).toEqual([
      { cmd: "cmd_intent_to_add", args: { repoPath: "/r/staging-modes", filePath: "new.ts" } },
      { cmd: "cmd_set_executable_mode", args: { repoPath: "/r/staging-modes", filePath: "run.sh", executable: true } },
      { cmd: "cmd_set_executable_mode", args: { repoPath: "/r/staging-modes", filePath: "run.sh", executable: false } },
    ]);
  });

  it("an operation probe that failed is not taken for an idle repository", async () => {
    const { calls } = await afterMutation((s) => s.stageFile("a.ts"), {
      cmd_repo_operation: async () => { throw new Error("probe failed"); },
    });
    // The failed probe at open leaves `probeFailed`; the mutation re-asks.
    expect(calls).toContain("cmd_repo_operation");
  });

  it.each([
    ["stageFile", (s: Store) => s.stageFile("a.ts")],
    ["unstageFile", (s: Store) => s.unstageFile("b.ts")],
    ["intentToAddFile", (s: Store) => s.intentToAddFile("a.ts")],
    ["setExecutableMode (+x)", (s: Store) => s.setExecutableMode("b.ts", true)],
    ["setExecutableMode (-x)", (s: Store) => s.setExecutableMode("b.ts", false)],
    ["stage patch", (s: Store) => s.stageSelectivePatch(patch, true, "422c2b7")],
    ["unstage patch", (s: Store) => s.stageSelectivePatch(patch, false, "19ad5dd")],
    ["stageAll", (s: Store) => s.stageAll()],
    ["unstageAll", (s: Store) => s.unstageAll()],
    ["discard", (s: Store) => s.discardChanges("a.ts")],
  ])("%s reloads statuses but neither branches nor the graph window", async (_name, mutate) => {
    const { calls, graphLoads } = await afterMutation(mutate);
    expect(calls).toContain("cmd_get_status");
    expect(calls).not.toContain("cmd_list_branches");
    expect(graphLoads).toBe(0);
  });

  it("a mutation that can move a ref still reloads branches and the graph window", async () => {
    const { calls, graphLoads } = await afterMutation((s) => s.checkoutBranch("feature"));
    expect(calls).toContain("cmd_list_branches");
    expect(graphLoads).toBe(1);
  });

  it("a failed bulk index change recovers with the status facet only", async () => {
    const { calls, graphLoads } = await afterMutation((s) => s.stageAll(), {
      cmd_change_index: async () => { throw new Error("Index update stopped: index.lock"); },
    });
    expect(calls).toContain("cmd_get_status");
    expect(calls).not.toContain("cmd_list_branches");
    expect(graphLoads).toBe(0);
  });
});

describe("repoStore post-mutation selection refetch", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
  const patch = { old_path: "a.ts", new_path: "a.ts", hunks: [] };

  it("refetches the open file diff after a stage-patch mutation lands", async () => {
    const diffPaths: string[] = [];
    const invoke = makeInvoke({
      cmd_stage_selective_patch: async () => undefined as never,
      cmd_get_file_diff: async (_cmd, args) => {
        diffPaths.push(String(args?.filePath));
        return { text: `diff ${String(args?.filePath)}`, truncated: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/refetch-stage");
    await store.selectFileDiff("a.ts");
    expect(diffPaths).toEqual(["a.ts"]);

    await store.stageSelectivePatch(patch, true, "422c2b7");
    // selectFileDiff after refresh is fire-and-forget inside runMutating.
    await flushMicro();
    expect(diffPaths).toEqual(["a.ts", "a.ts"]);
    expect(get(store).selectedDiff).toContain("diff a.ts");
  });

  it("refetches the open file diff after a selective discard and after its undo", async () => {
    const diffPaths: string[] = [];
    const policy = { status: "allowed", checked: true };
    const invoke = makeInvoke({
      cmd_discard_selective_patch: async () => ({ policy, output: "t:1" }) as never,
      cmd_undo_selective_discard: async () => ({ policy, output: null }) as never,
      cmd_get_file_diff: async (_cmd, args) => {
        diffPaths.push(String(args?.filePath));
        return { text: `diff read ${diffPaths.length}`, truncated: false } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/refetch-discard-patch");
    await store.selectFileDiff("a.ts");
    expect(diffPaths).toEqual(["a.ts"]);

    await store.discardSelectivePatch(patch, "814f4a4");
    await flushMicro();
    expect(diffPaths).toEqual(["a.ts", "a.ts"]);
    expect(get(store).selectedDiff).toContain("diff read 2");

    await store.undoSelectiveDiscard("t:1");
    await flushMicro();
    expect(diffPaths).toEqual(["a.ts", "a.ts", "a.ts"]);
    expect(get(store).selectedDiff).toContain("diff read 3");
  });

  it("does not refetch a diff after discard when no file selection is open", async () => {
    let diffCalls = 0;
    const invoke = makeInvoke({
      cmd_discard_changes: async () => undefined as never,
      cmd_get_file_diff: async () => {
        diffCalls += 1;
        return "" as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/refetch-none");
    await store.discardChanges("gone.txt");
    await flushMicro();
    expect(diffCalls).toBe(0);
    expect(get(store).selectedFilePath).toBeNull();
  });

  it("does not refetch for mutations outside the refetch set (checkout)", async () => {
    const diffPaths: string[] = [];
    const invoke = makeInvoke({
      cmd_checkout_branch: async () => undefined as never,
      cmd_get_file_diff: async (_cmd, args) => {
        diffPaths.push(String(args?.filePath));
        return "" as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/refetch-checkout");
    await store.selectFileDiff("a.ts");
    expect(diffPaths).toEqual(["a.ts"]);

    await store.checkoutBranch("feature");
    await flushMicro();
    expect(diffPaths).toEqual(["a.ts"]);
  });

  it("detaching goes through its own command, never cmd_checkout_branch", async () => {
    const seen: Array<[string, unknown]> = [];
    const invoke = makeInvoke({
      cmd_checkout_branch: async (cmd, args) => {
        seen.push([cmd, args?.branchName]);
        return undefined as never;
      },
      cmd_checkout_detached: async (cmd, args) => {
        seen.push([cmd, args?.revision]);
        return undefined as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/detach");
    const outcome = await store.checkoutDetached("v1.0");
    expect(outcome.ok).toBe(true);
    await store.checkoutBranch("feature");
    expect(seen).toEqual([
      ["cmd_checkout_detached", "v1.0"],
      ["cmd_checkout_branch", "feature"],
    ]);
  });
});

describe("repoStore watcher echo suppression", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function countingLoads(loaded: Record<string, number>): InvokeFn {
    return makeInvoke({
      cmd_list_branches: async (_cmd, args) => {
        const path = String(args?.repoPath);
        loaded[path] = (loaded[path] ?? 0) + 1;
        return [] as never;
      },
      cmd_commit: async () => undefined as never,
    });
  }

  it("drops watcher events inside the post-mutation window and refreshes after it expires", async () => {
    vi.useFakeTimers();
    const loaded: Record<string, number> = {};
    const { store } = makeStore(countingLoads(loaded));
    await store.openRepo("/r/echo");
    await store.commit("feat: echo");
    loaded["/r/echo"] = 0;

    // Echo arrives immediately after the mutation: suppressed entirely — no
    // debounce timer armed, so even waiting past the debounce fires nothing.
    await store.handleRepoChanged("/r/echo");
    await vi.advanceTimersByTimeAsync(400);
    expect(loaded["/r/echo"]).toBe(0);

    // Still inside the 2500ms window.
    await vi.advanceTimersByTimeAsync(2000);
    await store.handleRepoChanged("/r/echo");
    await vi.advanceTimersByTimeAsync(400);
    expect(loaded["/r/echo"]).toBe(0);

    // Window has expired: a genuine external event refreshes again.
    await vi.advanceTimersByTimeAsync(300);
    await store.handleRepoChanged("/r/echo");
    await vi.advanceTimersByTimeAsync(199);
    expect(loaded["/r/echo"]).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(loaded["/r/echo"]).toBe(1);

    // One-shot window: nothing further without new events.
    await vi.advanceTimersByTimeAsync(1000);
    expect(loaded["/r/echo"]).toBe(1);
  });
});

describe("repoStore background-refresh flicker hardening", () => {
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  // The poll-race test below installs fake timers; without this teardown a
  // shuffled run can leak them into unrelated async tests (their setTimeout
  // flushes never fire → 5s hangs).
  afterEach(() => {
    vi.useRealTimers();
  });

  it("does not raise isLoading on a refresh of an already-hydrated session", async () => {
    const hung = deferred<unknown>();
    let call = 0;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        if (call === 2) return hung.promise as never; // the background refresh hangs
        return snapshotFor("/r/quiet").statuses as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/quiet");
    expect(get(store).isLoading).toBe(false);

    const settled = store.refresh();
    // While the background refresh is still in flight, the header spinner
    // must stay still: content is already rendered from the first hydrate.
    expect(get(store).isLoading).toBe(false);

    hung.resolve(snapshotFor("/r/quiet").statuses as never);
    await settled;
    await flushMicro();
    expect(get(store).isLoading).toBe(false);
  });

  it("still shows isLoading for a session that never hydrated", async () => {
    const hung = deferred<unknown>();
    let call = 0;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        if (call === 1) return hung.promise as never;
        return snapshotFor("/r/first").statuses as never;
      },
    });
    const { store } = makeStore(invoke);
    void store.openRepo("/r/first");
    await flushMicro();
    expect(get(store).isLoading).toBe(true);
    hung.resolve(snapshotFor("/r/first").statuses as never);
    await flushMicro();
    expect(get(store).isLoading).toBe(false);
  });

  it("does not raise isLoading when activating a cached tab", async () => {
    const hung = deferred<unknown>();
    let call = 0;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        // Calls: 1 = /r/a hydration, 2 = /r/b hydration, 3 = /r/a's
        // ACTIVATION hydrate — hang that one so the assertion lands
        // mid-activation.
        if (call === 3) return hung.promise as never;
        const path = call === 2 ? "/r/b" : "/r/a";
        return snapshotFor(path).statuses as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    const activation = store.activateTab(get(store).openTabs[0].id);
    await flushMicro();
    expect(get(store).currentPath).toBe("/r/a");
    expect(get(store).isLoading).toBe(false); // rows are cached; spinner must stay still
    hung.resolve(snapshotFor("/r/a").statuses as never);
    await activation;
  });

  it("stageAll runs exactly one refresh cycle regardless of file count", async () => {
    let branchListings = 0;
    let statusReads = 0;
    const invoke = makeInvoke({
      cmd_list_branches: async () => {
        branchListings += 1;
        return snapshotFor("/r/bulk").branches as never;
      },
      cmd_get_status: async () => {
        statusReads += 1;
        return [1, 2, 3].map((n) => ({
          path: `f${n}.ts`,
          status_code: "M",
          is_staged: false,
          is_conflicted: false,
          additions: 1,
          deletions: 0,
        })) as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/bulk"); // hydration: status read #1, branch listing #1
    await store.stageAll();
    // Pre-fix this was 1 + N (one full refresh per staged file): each cycle
    // flipped the spinner and re-rendered the sidebar N times in a row. Now
    // one status refresh and no branch listing: the index cannot move a ref.
    expect(statusReads).toBe(2);
    expect(branchListings).toBe(1);
  });

  it("settles a no-change stats drain without extra publishes", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/noop-stats");
    await flushMicro(); // let the unawaited first stats drain fully settle

    let publishes = 0;
    const unsub = store.subscribe(() => {
      publishes += 1;
    });
    await flushMicro(); // writable fires the subscriber once on subscribe
    const baseline = publishes;
    await store.refresh();
    await flushMicro();
    unsub();

    // Zero delta: the opening patch, hydrate snapshot (churn carried
    // forward), an unchanged stats drain and its settle are ALL no-ops
    // against identical live state — a quiet watcher refresh is invisible.
    expect(publishes - baseline).toBe(0);
  });

  it("discards a poll result that lands after a newer hydration started", async () => {
    vi.useFakeTimers();
    const stalePoll = deferred<unknown>();
    let call = 0;
    let armedAt = Number.POSITIVE_INFINITY;
    const invoke = makeInvoke({
      cmd_get_status: async () => {
        call += 1;
        if (call === armedAt) return stalePoll.promise as never;
        return [{ path: `probe-${call}`, status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }] as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/poll-race");
    await vi.advanceTimersByTimeAsync(1);

    armedAt = call + 1; // the NEXT status fetch hangs — that one is the poll tick
    await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS);
    const refreshSettled = store.refresh(); // watcher-driven refresh supersedes mid-flight poll
    await vi.advanceTimersByTimeAsync(1);
    await refreshSettled;
    expect(get(store).statuses[0]?.path).not.toBe("probe-stale");

    stalePoll.resolve([{ path: "probe-stale", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }] as never);
    await vi.advanceTimersByTimeAsync(1);
    await vi.advanceTimersByTimeAsync(1);

    expect(get(store).statuses[0]?.path).not.toBe("probe-stale");
    expect(get(store).isLoading).toBe(false);
  });
});

describe("repoStore refresh query forwarding", () => {
  interface RecordedLoad {
    path: string;
    query: string;
    revision: string | null;
  }
  function makeRecordingGraph() {
    const loads: RecordedLoad[] = [];
    return {
      loads,
      api: {
        showRepo: (_path: string | null) => {},
        loadGraph: async (path: string, query = "", revision: string | null = null) => {
          loads.push({ path, query, revision });
        },
        evict: (_path: string) => {},
      },
    };
  }

  it("forwards the visible query verbatim to the backend on refresh", async () => {
    const graph = makeRecordingGraph();
    const filter = makeFilter();
    const store = createRepoStore({
      invoke: makeInvoke(),
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: graph.api,
      filter,
    });
    await store.openRepo("/r/launder");

    // Every query term runs in the backend now, and the scheduler keys on
    // the same normalized query the store caches under, so a refresh must
    // reload exactly the view on screen — blanking the query here used to
    // be the only way to keep filtered rows from being laundered into the
    // cache, and that hazard is gone with the client-side filter path.
    filter.setSearch("author:x");
    await store.refresh();
    const authorLoad = graph.loads[graph.loads.length - 1];
    expect(authorLoad).toEqual({ path: "/r/launder", query: "author:x", revision: null });

    filter.selectBranch("feature");
    await store.refresh();
    const branchLoad = graph.loads[graph.loads.length - 1];
    expect(branchLoad?.revision).toBe("feature");

    filter.setSearch("path:src");
    await store.refresh();
    const pathLoad = graph.loads[graph.loads.length - 1];
    expect(pathLoad).toEqual({ path: "/r/launder", query: "path:src", revision: "feature" });
  });
});

describe("repoStore parked operations", () => {
  const mergeOp = {
    kind: "Merge" as const,
    current_step: null,
    total_steps: null,
    head_ref: "main",
    incoming_ref: "Merge branch 'side'",
    conflicted_paths: ["f.txt"],
    conflicted_total: 1,
    available: ["abort" as const],
    warnings: [],
  };

  it("carries the parked operation onto the active session", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async () => mergeOp as never,
      }),
    );
    await store.openRepo("/r/merging");
    const state = get(store);
    expect(state.operation.probeFailed).toBe(false);
    expect(state.operation.operation?.kind).toBe("Merge");
    expect(state.operation.operation?.conflicted_total).toBe(1);
  });

  it("records a failed probe as unknown rather than as an idle repository", async () => {
    // The dangerous failure: the probe throws, the UI renders a clean repo,
    // and the user acts on a state that was never actually checked.
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async () => {
          throw new Error("git exploded");
        },
      }),
    );
    await store.openRepo("/r/broken-probe");
    const state = get(store);
    expect(state.operation.probeFailed).toBe(true);
    expect(state.operation.operation).toBeNull();
    // And it must not fail the whole snapshot: branches still rendered.
    expect(state.branches.length).toBeGreaterThan(0);
    expect(state.error).toBeNull();
  });

  it("keeps each repository's operation on its own tab", async () => {
    // A merge parked in one repo must never bleed into another tab's banner.
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async (_cmd, args) =>
          (String(args?.repoPath) === "/r/parked" ? mergeOp : null) as never,
      }),
    );
    await store.openRepo("/r/parked");
    expect(get(store).operation.operation?.kind).toBe("Merge");

    await store.openRepo("/r/idle");
    expect(get(store).operation.operation).toBeNull();

    await store.activateTab(get(store).openTabs[0].id);
    expect(get(store).operation.operation?.kind).toBe("Merge");
  });

  it("does not republish when an unchanged operation is refetched", async () => {
    // The regression this guards: the snapshot rebuilds the operation object
    // every poll, so reference equality would republish the whole store to
    // every subscriber every six seconds on a repository where nothing moved.
    const { store } = makeStore(
      makeInvoke({
        // A fresh object each call, deliberately — same content, new identity.
        cmd_repo_operation: async () => ({ ...mergeOp, conflicted_paths: ["f.txt"] }) as never,
      }),
    );
    await store.openRepo("/r/quiet");
    let publishes = 0;
    const stop = store.subscribe(() => {
      publishes += 1;
    });
    const baseline = publishes;
    await store.refresh("/r/quiet");
    expect(publishes - baseline).toBe(0);
    stop();
  });

  it("republishes when the operation actually changes", async () => {
    let conflicts = 2;
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async () =>
          ({ ...mergeOp, conflicted_total: conflicts }) as never,
      }),
    );
    await store.openRepo("/r/moving");
    expect(get(store).operation.operation?.conflicted_total).toBe(2);
    conflicts = 0;
    await store.refresh("/r/moving");
    expect(get(store).operation.operation?.conflicted_total).toBe(0);
  });

  it("sends the action without a kind and refreshes afterwards", async () => {
    // The kind is re-detected by the backend under its lock. Sending a
    // client-side kind would let a stale banner abort the wrong operation.
    const calls: Record<string, unknown>[] = [];
    let parked: unknown = mergeOp;
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async () => parked as never,
        cmd_repo_operation_action: async (_cmd, args) => {
          calls.push(args ?? {});
          parked = null;
          return { policy: null, output: "aborted" } as never;
        },
      }),
    );
    await store.openRepo("/r/act");
    const outcome = await store.operationAction("abort");
    expect(outcome.ok).toBe(true);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({ repoPath: "/r/act", action: "abort" });
    expect(calls[0]).not.toHaveProperty("kind");
    // The post-action refresh is what clears the banner.
    expect(get(store).operation.operation).toBeNull();
  });

  it("reports a refused action instead of pretending it ran", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async () => mergeOp as never,
        cmd_repo_operation_action: async () => {
          throw new Error("Cannot continue this merge while 1 file still has conflict markers");
        },
      }),
    );
    await store.openRepo("/r/refused");
    const outcome = await store.operationAction("continue");
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("conflict markers");
    // The operation is untouched — a refusal is not a state change.
    expect(get(store).operation.operation?.kind).toBe("Merge");
  });
});

describe("repoStore workspace-wide operations", () => {
  const parkedMerge = {
    kind: "Merge" as const,
    current_step: null,
    total_steps: null,
    head_ref: "main",
    incoming_ref: null,
    conflicted_paths: ["f.txt"],
    conflicted_total: 1,
    available: ["abort" as const],
    warnings: [],
  };

  async function openAll(store: ReturnType<typeof makeStore>["store"], paths: string[]) {
    for (const path of paths) await store.openRepo(path);
  }

  it("fetches every open repository and reports a clean sweep", async () => {
    const fetched: string[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_fetch: async (_cmd, args) => {
          fetched.push(String(args?.repoPath));
          return "ok" as never;
        },
      }),
    );
    await openAll(store, ["/r/a", "/r/b", "/r/c"]);

    const report = await store.runAcrossOpenRepos("fetch");
    expect(fetched.sort()).toEqual(["/r/a", "/r/b", "/r/c"]);
    expect(report.succeeded).toBe(3);
    expect(report.failed).toBe(0);
    expect(report.skipped).toBe(0);
  });

  it("skips a parked repository and says so rather than counting it fetched", async () => {
    // The honesty property: a repository that was NOT fetched must never be
    // indistinguishable from one that was.
    const fetched: string[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_repo_operation: async (_cmd, args) =>
          (String(args?.repoPath) === "/r/parked" ? parkedMerge : null) as never,
        cmd_fetch: async (_cmd, args) => {
          fetched.push(String(args?.repoPath));
          return "ok" as never;
        },
      }),
    );
    await openAll(store, ["/r/clean", "/r/parked"]);

    const report = await store.runAcrossOpenRepos("fetch");
    expect(fetched).toEqual(["/r/clean"]);
    expect(report.succeeded).toBe(1);
    expect(report.skipped).toBe(1);
    const skipped = report.results.find((r) => r.status === "skipped");
    expect(skipped?.path).toBe("/r/parked");
    expect(skipped?.reason).toContain("merge is in progress");
  });

  it("keeps going when one repository's fetch fails", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_fetch: async (_cmd, args) => {
          if (String(args?.repoPath) === "/r/b") throw new Error("remote unreachable");
          return "ok" as never;
        },
      }),
    );
    await openAll(store, ["/r/a", "/r/b", "/r/c"]);

    const report = await store.runAcrossOpenRepos("fetch");
    expect(report.succeeded).toBe(2);
    expect(report.failed).toBe(1);
    expect(report.results.find((r) => r.status === "failed")?.error).toContain(
      "remote unreachable",
    );
  });

  it("pulls rather than fetches when asked", async () => {
    const calls: string[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_pull: async () => {
          calls.push("pull");
          return { policy: null, output: "ok" } as never;
        },
        cmd_fetch: async () => {
          calls.push("fetch");
          return "ok" as never;
        },
      }),
    );
    await openAll(store, ["/r/a"]);
    await store.runAcrossOpenRepos("pull");
    expect(calls).toEqual(["pull"]);
  });

  it("reports nothing to do for an empty workspace", async () => {
    const { store } = makeStore();
    const report = await store.runAcrossOpenRepos("fetch");
    expect(report.results).toEqual([]);
  });
});

describe("repoStore workspace work-in-progress", () => {
  it("reports a clean workspace as all clear", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_get_status: async () => [] as never,
      }),
    );
    await store.openRepo("/r/clean");
    const wip = store.workspaceWip();
    expect(wip.examined).toBe(1);
    expect(wip.allClear).toBe(true);
  });

  it("counts uncommitted changes from the live session", async () => {
    // The default mock snapshot carries one modified file.
    const { store } = makeStore();
    await store.openRepo("/r/dirty");
    const wip = store.workspaceWip();
    expect(wip.allClear).toBe(false);
    expect(wip.repos[0].reasons.some((r) => r.kind === "uncommitted")).toBe(true);
  });

  it("counts a stash as work in progress", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_get_status: async () => [] as never,
        cmd_stash_list: async () =>
          ({ entries: [
            {
              index: 0,
              selector: "stash@{0}",
              oid: "abc123",
              subject: "On main: wip",
              message: "wip",
              branch: "main",
              timestamp: 1,
            },
          ], truncated: false }) as never,
      }),
    );
    await store.openRepo("/r/stashed");
    const wip = store.workspaceWip();
    expect(wip.repos[0].reasons.some((r) => r.kind === "stash")).toBe(true);
  });

  it("treats a repository whose stash probe failed as unknown, not clean", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_get_status: async () => [] as never,
        cmd_stash_list: async () => {
          throw new Error("git exploded");
        },
      }),
    );
    await store.openRepo("/r/broken");
    const wip = store.workspaceWip();
    expect(wip.allClear).toBe(false);
    expect(wip.unknown).toBe(1);
  });

  it("separates each repository's work", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_get_status: async (_cmd, args) =>
          (String(args?.repoPath) === "/r/dirty"
            ? [
                {
                  path: "a.txt",
                  status_code: "M",
                  is_staged: false,
                  is_conflicted: false,
                  additions: 1,
                  deletions: 0,
                },
              ]
            : []) as never,
      }),
    );
    await store.openRepo("/r/clean");
    await store.openRepo("/r/dirty");
    const wip = store.workspaceWip();
    expect(wip.examined).toBe(2);
    expect(wip.repos).toHaveLength(1);
    expect(wip.repos[0].path).toBe("/r/dirty");
  });
});

describe("repoStore tag list honesty", () => {
  it("records truncation from TagList instead of looking like the whole history", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_list_tags: async () =>
          ({
            tags: [{ name: "v400", commit_id: "abc" }],
            truncated: true,
          }) as never,
      }),
    );
    await store.openRepo("/r/many-tags");
    const state = get(store);
    expect(state.tags).toEqual([
      {
        name: "v400",
        commit_id: "abc",
        message: null,
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        compared_to: null,
      },
    ]);
    expect(state.tagsTruncated).toBe(true);
    expect(state.tagsFailed).toBe(false);
  });

  it("treats a thrown probe as failed, not as an empty tag list", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_list_tags: async () => {
          throw new Error("git dir is locked");
        },
      }),
    );
    await store.openRepo("/r/locked-tags");
    const state = get(store);
    expect(state.tags).toEqual([]);
    expect(state.tagsFailed).toBe(true);
    expect(state.tagsTruncated).toBe(false);
  });

  it("treats a bare array payload as a failed read, not 'no tags'", async () => {
    // Pre-TagList cmd_list_tags returned Vec<TagInfo>. Accepting that shape
    // as success would revive the silent-empty path the wrapper exists to close.
    const { store } = makeStore(
      makeInvoke({
        cmd_list_tags: async () => [] as never,
      }),
    );
    await store.openRepo("/r/legacy-tags");
    const state = get(store);
    expect(state.tags).toEqual([]);
    expect(state.tagsFailed).toBe(true);
  });
});

describe("repoStore tag actions", () => {
  it("creates a tag through cmd_create_tag with the name and optional commit", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_create_tag: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: null } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.createTag("v1.0.0", "abc123", "release");
    expect(outcome.ok).toBe(true);
    expect(calls[0]).toEqual({
      repoPath: "/r/a",
      tagName: "v1.0.0",
      commitId: "abc123",
      message: "release",
    });
  });

  it("deletes a tag through cmd_delete_tag", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_delete_tag: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: null } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.deleteTag("v1.0.0");
    expect(outcome.ok).toBe(true);
    expect(calls[0]).toEqual({ repoPath: "/r/a", tagName: "v1.0.0" });
  });

  it("passes sign and signingKey through cmd_create_tag when signing is requested", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_create_tag: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: null } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.createTag("v2.0.0", "abc123", "Signed release", undefined, {
      sign: true,
      signingKey: "KEY123",
    });
    expect(outcome.ok).toBe(true);
    expect(calls[0]).toEqual({
      repoPath: "/r/a",
      tagName: "v2.0.0",
      commitId: "abc123",
      message: "Signed release",
      sign: true,
      signingKey: "KEY123",
    });
  });

  it("passes sign and signingKey through cmd_publish_release when signing is requested", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_publish_release: async (_cmd, args) => {
          calls.push(args ?? {});
          return {
            policy: null,
            output: { tag: "v2.1.0", remote: "origin", created_tag: true, tag_policy: null, output: "" },
          } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.publishRelease("v2.1.0", "Release v2.1.0", null, {
      sign: true,
      signingKey: "SSHKEY",
    });
    expect(outcome.ok).toBe(true);
    expect(calls[0]).toEqual({
      repoPath: "/r/a",
      tag: "v2.1.0",
      message: "Release v2.1.0",
      sign: true,
      signingKey: "SSHKEY",
    });
  });

  it("verifies a tag signature through cmd_verify_tag_signature and caches the verdict in tagSignatures", async () => {
    const calls: Record<string, unknown>[] = [];
    const verdict = {
      signature: "ssh",
      status: "good",
      key: "SHA256:abc123",
      signer: "dev@example.com",
    };
    const { store } = makeStore(
      makeInvoke({
        cmd_verify_tag_signature: async (_cmd, args) => {
          calls.push(args ?? {});
          return verdict as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const check = await store.verifyTagSignature("v2.0.0");
    expect(check).toEqual(verdict);
    expect(calls[0]).toEqual({ repoPath: "/r/a", tagName: "v2.0.0" });
    expect(get(store.tagSignatures)["v2.0.0"]).toEqual(verdict);
    expect(get(store.verifyingTags)["v2.0.0"]).toBeUndefined();
  });
});

describe("repoStore stash actions", () => {
  const entry = {
    index: 2,
    selector: "stash@{2}",
    oid: "deadbeef",
    subject: "On main: wip",
    message: "wip",
    branch: "main",
    timestamp: 1,
  };

  it("always sends the object id beside the index", async () => {
    // Sending the index alone is what lets a stale list drop the wrong entry.
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_action: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: "dropped" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.stashAction("drop", entry);
    expect(outcome.ok).toBe(true);
    expect(calls[0]).toEqual({
      repoPath: "/r/a",
      action: "drop",
      index: 2,
      expectedOid: "deadbeef",
    });
  });

  it("sends the staged-state option and the branch name, and neither unasked", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_action: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: "ok" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.stashAction("apply", entry);
    await store.stashAction("pop", entry, { restoreIndex: true });
    await store.stashAction("branch", entry, { branchName: "feat/from-stash" });
    const sent = { repoPath: "/r/a", index: 2, expectedOid: "deadbeef" };
    expect(calls).toEqual([
      { ...sent, action: "apply" },
      { ...sent, action: "pop", restoreIndex: true },
      { ...sent, action: "branch", branchName: "feat/from-stash" },
    ]);
  });

  it("pops the listed top entry by object id, never stash@{0} sight-unseen", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_list: async () =>
          ({ entries: [
            {
              index: 0,
              selector: "stash@{0}",
              oid: "abc123",
              subject: "On main: wip",
              message: "wip",
              branch: "main",
              timestamp: 1,
            },
          ], truncated: false }) as never,
        cmd_stash_action: async (_cmd, args) => {
          calls.push(args ?? {});
          return { policy: null, output: "Dropped refs/stash@{0}" } as never;
        },
      }),
    );
    await store.openRepo("/r/stashed");
    const outcome = await store.stashPop();
    expect(outcome.ok).toBe(true);
    expect(calls).toEqual([
      { repoPath: "/r/stashed", action: "pop", index: 0, expectedOid: "abc123" },
    ]);
  });

  it("refuses to pop when the stash list could not be read", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_list: async () => {
          throw new Error("git exploded");
        },
        cmd_stash_action: async () => {
          throw new Error("should not be called");
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.stashPop();
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("couldn't be read");
  });

  it("refuses to pop an empty stash rather than targeting stash@{0}", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/a");
    const outcome = await store.stashPop();
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("Nothing is stashed");
  });

  it("surfaces the backend's stale-stack refusal instead of swallowing it", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_action: async () => {
          throw new Error(
            "Stash entry 2 changed since it was listed. Refresh the stash list and try again.",
          );
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.stashAction("drop", entry);
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("Refresh the stash list");
  });

  it("clears the list as it was shown and brings back one backup", async () => {
    const calls: unknown[] = [];
    const answer = (output: unknown) =>
      (async (cmd: string, args?: Record<string, unknown>) => {
        calls.push([cmd, args]);
        return { policy: null, output };
      }) as InvokeFn;
    const { store } = makeStore(
      makeInvoke({
        cmd_stash_clear: answer({ count: 2, backup: "refs/b" }),
        cmd_stash_bring_back: answer({ count: 2 }),
      }),
    );
    await store.openRepo("/r/a");
    const entries = ["aaaa", "bbbb"].map((oid, index) => ({ ...entry, oid, index }));
    expect((await store.stashClear(entries)).output).toEqual({ count: 2, backup: "refs/b" });
    expect((await store.stashBringBack("refs/b")).output).toEqual({ count: 2 });
    expect(calls).toEqual([
      ["cmd_stash_clear", { repoPath: "/r/a", expectedOids: ["aaaa", "bbbb"] }],
      ["cmd_stash_bring_back", { repoPath: "/r/a", reference: "refs/b" }],
    ]);
  });
});

describe("repoStore live-update health", () => {
  it("records a working watcher as live", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/live");
    expect(get(store).watch.status).toBe("watching");
    expect(get(store).watch.reason).toBeNull();
  });

  it("records a failed watch as degraded instead of swallowing it", async () => {
    // The pre-fix behaviour: cmd_watch_repo threw, the catch discarded it, and
    // the repository was indistinguishable from a watched one while its
    // branches, graph and operation state went stale.
    const { store } = makeStore(
      makeInvoke({
        cmd_watch_repo: async () => {
          throw new Error("Too many watched repositories (max 24)");
        },
      }),
    );
    await store.openRepo("/r/unwatched");
    const state = get(store).watch;
    expect(state.status).toBe("degraded");
    expect(state.reason).toContain("Too many watched repositories");
  });

  it("still opens the repository when the watch fails", async () => {
    // A watcher failure must degrade the experience, never block the work.
    const { store } = makeStore(
      makeInvoke({
        cmd_watch_repo: async () => {
          throw new Error("inotify limit reached");
        },
      }),
    );
    const opened = await store.openRepo("/r/unwatched");
    expect(opened).toBe(true);
    expect(get(store).error).toBeNull();
    expect(get(store).branches.length).toBeGreaterThan(0);
  });

  it("polls statuses only while the watcher is healthy", async () => {
    vi.useFakeTimers();
    try {
      const calls: string[] = [];
      const { store } = makeStore(
        makeInvoke({
          cmd_get_status: async (_cmd, args) => {
            calls.push("status");
            return snapshotFor(String(args?.repoPath)).statuses as never;
          },
          cmd_list_branches: async (_cmd, args) => {
            calls.push("branches");
            return snapshotFor(String(args?.repoPath)).branches as never;
          },
        }),
      );
      await store.openRepo("/r/live");
      calls.length = 0;

      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS + 10);
      expect(calls).toContain("status");
      expect(calls).not.toContain("branches");
    } finally {
      vi.useRealTimers();
    }
  });

  it("upgrades the poll to a full refresh when the watcher is degraded", async () => {
    // The functional half of the fix. Without it the indicator would announce
    // staleness and do nothing about it: the watcher is what refreshes
    // branches, the graph, the operation banner and the stash on an open tab.
    vi.useFakeTimers();
    try {
      const calls: string[] = [];
      const { store } = makeStore(
        makeInvoke({
          cmd_watch_repo: async () => {
            throw new Error("Too many watched repositories (max 24)");
          },
          cmd_get_status: async (_cmd, args) => {
            calls.push("status");
            return snapshotFor(String(args?.repoPath)).statuses as never;
          },
          cmd_list_branches: async (_cmd, args) => {
            calls.push("branches");
            return snapshotFor(String(args?.repoPath)).branches as never;
          },
          cmd_repo_operation: async () => {
            calls.push("operation");
            return null as never;
          },
        }),
      );
      await store.openRepo("/r/unwatched");
      calls.length = 0;

      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS + 10);
      // A full snapshot: the facets the watcher would have refreshed.
      expect(calls).toContain("branches");
      expect(calls).toContain("operation");
      expect(calls).toContain("status");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("repoStore watch self-healing", () => {
  it("re-asserts the watch periodically so a reaped watcher recovers", async () => {
    // The backend reaps a watch whose event stream closes or whose thread
    // panics, and nothing tells the frontend. Re-asserting repairs it:
    // cmd_watch_repo returns immediately when still registered, and creates a
    // fresh watcher when it was reaped.
    vi.useFakeTimers();
    try {
      let watchCalls = 0;
      const { store } = makeStore(
        makeInvoke({
          cmd_watch_repo: async (_cmd, args) => {
            watchCalls += 1;
            return String(args?.repoPath) as never;
          },
        }),
      );
      await store.openRepo("/r/live");
      expect(watchCalls).toBe(1);

      // Nine ticks: no re-assert yet, so the 6s path stays subprocess-free.
      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS * 9 + 10);
      expect(watchCalls).toBe(1);

      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS + 10);
      expect(watchCalls).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("downgrades to degraded when a re-assert reveals the watch is gone", async () => {
    vi.useFakeTimers();
    try {
      let healthy = true;
      const { store } = makeStore(
        makeInvoke({
          cmd_watch_repo: async (_cmd, args) => {
            if (!healthy) throw new Error("watch session was reaped");
            return String(args?.repoPath) as never;
          },
        }),
      );
      await store.openRepo("/r/live");
      expect(get(store).watch.status).toBe("watching");

      // The watcher dies out from under us.
      healthy = false;
      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS * 10 + 50);

      const state = get(store).watch;
      expect(state.status).toBe("degraded");
      expect(state.reason).toContain("reaped");
    } finally {
      vi.useRealTimers();
    }
  });

  it("recovers back to live when a later re-assert succeeds", async () => {
    vi.useFakeTimers();
    try {
      let healthy = false;
      const { store } = makeStore(
        makeInvoke({
          cmd_watch_repo: async (_cmd, args) => {
            if (!healthy) throw new Error("watch table full");
            return String(args?.repoPath) as never;
          },
        }),
      );
      await store.openRepo("/r/flaky");
      expect(get(store).watch.status).toBe("degraded");

      healthy = true;
      await vi.advanceTimersByTimeAsync(STATUS_POLL_INTERVAL_MS * 10 + 50);
      expect(get(store).watch.status).toBe("watching");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("repoStore.removeRepo", () => {
  it("removes a closed repository from recents", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    await store.openRepo("/r/beta");
    // Close alpha tab so it becomes recent
    const alphaTab = get(store).openTabs.find((t) => t.path === "/r/alpha");
    expect(alphaTab).toBeDefined();
    await store.closeTab(alphaTab!.id);

    expect(get(store).recentRepos).toContain("/r/alpha");
    expect(get(store).openTabs.map((t) => t.path)).not.toContain("/r/alpha");

    await store.removeRepo("/r/alpha");

    expect(get(store).recentRepos).not.toContain("/r/alpha");
    expect(get(store).openTabs.map((t) => t.path)).not.toContain("/r/alpha");
  });

  it("closes an open tab and removes it from recents and lastClosed", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    await store.openRepo("/r/beta");

    expect(get(store).openTabs).toHaveLength(2);
    expect(get(store).recentRepos).toContain("/r/beta");

    await store.removeRepo("/r/beta");

    const state = get(store);
    expect(state.openTabs.map((t) => t.path)).toEqual(["/r/alpha"]);
    expect(state.recentRepos).not.toContain("/r/beta");
    expect(state.lastClosed).not.toContain("/r/beta");
    expect(state.currentPath).toBe("/r/alpha");
  });

  it("is a no-op for a path not in tabs or recents", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    const countBefore = get(store).openTabs.length;

    await store.removeRepo("/r/non-existent");

    expect(get(store).openTabs).toHaveLength(countBefore);
  });
});



describe("repoStore seeds the whitespace default from the preference", () => {
  afterEach(() => interfaceStore.reset());

  it("opens a repository with whitespace-only changes shown, by default", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    expect(get(store).selectedIgnoreWhitespace).toBe(false);
  });

  it("opens a repository already ignoring whitespace when the preference says so", async () => {
    // The point of the preference: before it, the toolbar checkbox reset to
    // off for every repository opened, every session.
    interfaceStore.setDiffIgnoreWhitespace(true);
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    expect(get(store).selectedIgnoreWhitespace).toBe(true);
  });

  it("reads the preference per repository, so a change needs no restart", async () => {
    const { store } = makeStore();
    await store.openRepo("/r/alpha");
    interfaceStore.setDiffIgnoreWhitespace(true);
    await store.openRepo("/r/beta");
    expect(get(store).selectedIgnoreWhitespace).toBe(true);

    // And the already-open tab keeps whatever it was opened with: the
    // preference is a starting point, not a retroactive edit.
    store.activateTab(get(store).openTabs[0].id);
    expect(get(store).selectedIgnoreWhitespace).toBe(false);
  });
});

describe("Overview repository-open destinations", () => {
  it("runs the destination only after successful canonical hydration", async () => {
    const { store } = makeStore(makeInvoke({ cmd_resolve_repo: async () => ({ path: "/real", name: "real", is_bare: false }) as never }));
    const ready = vi.fn(() => store.setActiveTab("work", "resolve"));
    const options = { activate: true, onReady: ready };
    await store.openRepo("/alias", options);
    expect(ready).toHaveBeenCalledWith("/real");
    expect(get(store).activeTab).toBe("work");
    // Resolve retired into Overview, which leads with the conflict editor.
    expect(get(store).viewSections.work).toBe("overview");
    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });

  it("does not run a destination after resolution or hydration fails", async () => {
    for (const command of ["cmd_resolve_repo", "cmd_get_status"]) {
      const { store } = makeStore(makeInvoke({ [command]: async () => { throw new Error("denied"); } }));
      const ready = vi.fn();
      await store.openRepo("/failed", { activate: true, onReady: ready });
      expect(ready).not.toHaveBeenCalled();
      for (const tab of get(store).openTabs) await store.closeTab(tab.id);
    }
  });

  it("lets a newer open win over an older hydration", async () => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_status: async (_cmd, args) => args?.repoPath === "/slow" ? pending.promise : snapshotFor("/fast").statuses as never }));
    const ready = vi.fn();
    const slow = store.openRepo("/slow", { activate: true, onReady: ready });
    await vi.waitFor(() => expect(get(store).currentPath).toBe("/slow"));
    await store.openRepo("/fast");
    pending.resolve(snapshotFor("/slow").statuses as never);
    await slow;
    expect(ready).not.toHaveBeenCalled();
    expect(get(store).currentPath).toBe("/fast");
    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });

  /**
   * A background open is not navigation.
   *
   * A task agent's checkout is opened with `activate: false` so its terminal
   * can start without taking the reader off the task sheet. It used to bump
   * the navigation epoch all the same, so the repository the reader was
   * opening at that moment lost both its activation and its destination.
   */
  it("lets a background open finish without cancelling the reader's own open", async () => {
    const resolving = deferred<{ path: string; name: string; is_bare: boolean }>();
    const hydrating = deferred<never>();
    const { store } = makeStore(makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => args?.repoPath === "/mine" ? resolving.promise as never : { path: args?.repoPath, name: "agent", is_bare: false } as never,
      cmd_get_status: async (_cmd, args) => args?.repoPath === "/mine" ? hydrating.promise : snapshotFor("/agent").statuses as never,
    }));
    const ready = vi.fn();
    const mine = store.openRepo("/mine", { onReady: ready });
    // The agent's checkout opens while the reader's is still resolving…
    await store.openRepo("/agent", { activate: false });
    resolving.resolve({ path: "/mine", name: "mine", is_bare: false });
    await vi.waitFor(() => expect(get(store).currentPath).toBe("/mine"));
    // …and again while it is hydrating.
    await store.openRepo("/agent-2", { activate: false });
    hydrating.resolve(snapshotFor("/mine").statuses as never);
    expect(await mine).toBe(true);
    expect(ready).toHaveBeenCalledWith("/mine");
    expect(get(store).currentPath).toBe("/mine");
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/agent", "/mine", "/agent-2"]);
    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });

  it("lets the reader's newest open win however background opens interleave with it", { timeout: 30_000 }, async () => {
    // Task launches open checkouts in the background while the reader opens
    // repositories of their own. Randomized arrival and resolution order;
    // the reader's newest open must end up in front with its destination
    // run, and no background checkout may ever take the screen.
    for (let seed = 1; seed <= 30; seed += 1) {
      let state = seed;
      const random = () => { state = (state * 1103515245 + 12345) % 2147483648; return state / 2147483648; };
      const settle = () => new Promise<void>((resolve) => setTimeout(resolve, Math.floor(random() * 3)));
      const { store } = makeStore(makeInvoke({
        cmd_resolve_repo: async (_cmd, args) => { await settle(); const path = String(args?.repoPath); return { path, name: path, is_bare: false } as never; },
        cmd_get_status: async (_cmd, args) => { await settle(); return snapshotFor(String(args?.repoPath)).statuses as never; },
      }));
      const opens: Promise<boolean>[] = [];
      let newest: { path: string; ready: ReturnType<typeof vi.fn> } | null = null;
      const background: string[] = [];
      for (let i = 0; i < 10; i += 1) {
        if (random() < 0.5) {
          const path = `/agent-${seed}-${i}`;
          background.push(path);
          opens.push(store.openRepo(path, { activate: false }));
        } else {
          const ready = vi.fn();
          newest = { path: `/mine-${seed}-${i}`, ready };
          opens.push(store.openRepo(newest.path, { onReady: ready }));
        }
        if (random() < 0.6) await settle();
      }
      await Promise.all(opens);
      const where = `seed ${seed}`;
      if (newest) {
        expect(get(store).currentPath, where).toBe(newest.path);
        expect(newest.ready, where).toHaveBeenCalledWith(newest.path);
      } else {
        expect(get(store).currentPath, where).toBeNull();
      }
      for (const path of background) expect(get(store).openTabs.some((tab) => tab.path === path), where).toBe(true);
      expect(background, where).not.toContain(get(store).currentPath);
      for (const tab of get(store).openTabs) await store.closeTab(tab.id);
    }
  });

  it("never activates a background open, even when nothing else is open", async () => {
    const { store } = makeStore();
    const ready = vi.fn();
    expect(await store.openRepo("/agent", { activate: false, onReady: ready })).toBe(true);
    expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/agent"]);
    expect(ready).not.toHaveBeenCalled();
    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });

  it("does not override a view chosen while the worktree is loading", async () => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_status: () => pending.promise }));
    const ready = vi.fn();
    const opened = store.openRepo("/slow", { activate: true, onReady: ready });
    await vi.waitFor(() => expect(get(store).currentPath).toBe("/slow"));
    store.setActiveTab("code", "explorer");
    pending.resolve(snapshotFor("/slow").statuses as never);
    await opened;
    expect(ready).not.toHaveBeenCalled();
    expect(get(store).activeTab).toBe("code");
    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });
});

describe("uncommitted previews", () => {
  it("keeps the current preview when an older repository resolution finishes", async () => {
    const resolving = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_resolve_repo: async (_cmd, args) => args?.repoPath === "/slow" ? resolving.promise : { path: args?.repoPath, name: "current", is_bare: false } as never }));
    await store.openRepo("/current");
    const olderOpen = store.openRepo("/slow");
    await store.previewUncommitted();
    resolving.resolve({ path: "/slow", name: "slow", is_bare: false } as never);
    await olderOpen;
    expect(get(store).currentPath).toBe("/current");
    expect(get(store).selectedDiff).toBe("diff README.md");
  });
  it("does not pull the reader back after they leave a loading diff", async () => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_file_diff: () => pending.promise }));
    await store.openRepo("/r");
    const preview = store.previewUncommitted();
    store.setActiveTab("code", "explorer");
    pending.resolve({ text: "working modifications", truncated: false } as never);
    await preview;
    expect(get(store).activeTab).toBe("code");
  });
  it("replaces an old commit immediately with a file list and a pending working diff", async () => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_file_diff: () => pending.promise }));
    await store.openRepo("/r/alpha");
    await store.selectCommitDiff("old");
    const preview = store.previewUncommitted();
    expect(get(store)).toMatchObject({ selectedCommitId: null, selectedFilePath: "README.md", selectedDiff: null, selectedDiffPending: true, activeTab: "history", viewSections: { history: "diff" } });
    pending.resolve({ text: "working modifications", truncated: false } as never);
    await preview;
    expect(get(store).selectedDiff).toBe("working modifications");
  });

  it.each([true, false])("opens the requested index side (%s) for a partially staged file", async (isStaged) => {
    const calls: unknown[] = [];
    const { store } = makeStore(makeInvoke({
      cmd_get_status: async () => [true, false].map(staged => ({ ...snapshotFor("/r").statuses[0], is_staged: staged })) as never,
      cmd_get_file_diff: async (_cmd, args) => { calls.push(args); return { text: "patch", truncated: false } as never; },
    }));
    await store.openRepo("/r");
    await store.previewUncommitted(undefined, isStaged);
    expect(calls).toEqual([{ repoPath: "/r", filePath: "README.md", isStaged, ignoreWhitespace: false }]);
    expect(get(store).selectedIsStaged).toBe(isStaged);
  });

  it("clears a clean tree's old commit and ignores its late response", async () => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_status: async () => [] as never, cmd_get_commit_diff: () => pending.promise }));
    await store.openRepo("/clean");
    const old = store.selectCommitDiff("old");
    await store.previewUncommitted();
    pending.resolve({ text: "old commit", truncated: false } as never);
    await old;
    expect(get(store)).toMatchObject({ selectedDiff: null, selectedCommitId: null, selectedFilePath: null, selectedDiffPending: false, activeTab: "history" });
  });

  it("shows an error with the new file list instead of stale commit contents", async () => {
    const { store } = makeStore(makeInvoke({ cmd_get_file_diff: async () => { throw new Error("file disappeared"); } }));
    await store.openRepo("/r");
    await store.selectCommitDiff("old");
    await store.previewUncommitted();
    expect(get(store)).toMatchObject({ error: null, selectedDiffError: "file disappeared", selectedDiff: null, selectedCommitId: null, selectedDiffPending: false, selectedFilePath: "README.md" });
  });

  it("resolves another worktree and fetches its files, never the previous repository's", async () => {
    const calls: unknown[] = [];
    const { store } = makeStore(makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => ({ path: args?.repoPath === "/alias" ? "/real" : args?.repoPath, name: "repo", is_bare: false }) as never,
      cmd_get_file_diff: async (_cmd, args) => { calls.push(args); return { text: "patch", truncated: false } as never; },
    }));
    await store.openRepo("/previous");
    await store.previewUncommitted("/alias");
    expect(get(store).currentPath).toBe("/real");
    expect(calls).toEqual([{ repoPath: "/real", filePath: "README.md", isStaged: false, ignoreWhitespace: false }]);
  });

  it("does not navigate after failed hydration", async () => {
    const { store } = makeStore(makeInvoke({ cmd_get_status: async () => { throw new Error("status unavailable"); } }));
    await store.previewUncommitted("/failed");
    expect(get(store).error).toBe("status unavailable");
    expect(get(store).selectedFilePath).toBeNull();
  });

  it.each(["repository", "view", "file"])("does not override a newer %s choice during hydration", async (choice) => {
    const pending = deferred<never>();
    const { store } = makeStore(makeInvoke({ cmd_get_status: async (_cmd, args) => args?.repoPath === "/slow" ? pending.promise : snapshotFor("/fast").statuses as never }));
    const preview = store.previewUncommitted("/slow");
    await vi.waitFor(() => expect(get(store).currentPath).toBe("/slow"));
    if (choice === "repository") await store.openRepo("/fast");
    if (choice === "view") store.setActiveTab("code", "explorer");
    if (choice === "file") await store.selectFileDiff("chosen.ts");
    pending.resolve(snapshotFor("/slow").statuses as never);
    await preview;
    if (choice === "repository") expect(get(store).currentPath).toBe("/fast");
    if (choice === "view") expect(get(store).activeTab).toBe("code");
    expect(get(store).selectedFilePath).toBe(choice === "file" ? "chosen.ts" : null);
  });
});

it("does not replace a file chosen during repository hydration with an open destination", async () => {
  const pending = deferred<never>();
  const { store } = makeStore(makeInvoke({ cmd_get_status: () => pending.promise }));
  const ready = vi.fn();
  const opened = store.openRepo("/slow", { onReady: ready });
  await vi.waitFor(() => expect(get(store).currentPath).toBe("/slow"));
  await store.selectFileDiff("chosen.ts", false);
  pending.resolve(snapshotFor("/slow").statuses as never);
  await opened;
  expect(ready).not.toHaveBeenCalled();
  expect(get(store).selectedFilePath).toBe("chosen.ts");
  for (const tab of get(store).openTabs) await store.closeTab(tab.id);
});

describe("repoStore tab grouping", () => {
  it("assigns groups, groups by parent folder, collapses, renames, and closes groups", async () => {
    const { store } = makeStore();
    await store.openRepo("/projects/devtools/alpha");
    await store.openRepo("/projects/devtools/beta");
    await store.openRepo("/projects/web/gamma");

    expect(get(store).openTabs).toHaveLength(3);

    // Group by parent folder
    store.groupByParentFolder();
    expect(get(store).openTabs.find((t) => t.path === "/projects/devtools/alpha")?.group).toBe("devtools");
    expect(get(store).openTabs.find((t) => t.path === "/projects/devtools/beta")?.group).toBe("devtools");
    expect(get(store).openTabs.find((t) => t.path === "/projects/web/gamma")?.group).toBe("web");

    // Toggle collapse
    store.toggleGroupCollapsed("devtools");
    expect(get(store).collapsedGroups).toContain("devtools");
    expect(store.isGroupCollapsed("devtools")).toBe(true);

    store.setGroupCollapsed("devtools", false);
    expect(get(store).collapsedGroups).not.toContain("devtools");

    // Rename group
    store.renameGroup("devtools", "core");
    expect(get(store).openTabs.find((t) => t.path === "/projects/devtools/alpha")?.group).toBe("core");

    // Close group
    await store.closeGroup("core");
    expect(get(store).openTabs).toHaveLength(1);
    expect(get(store).openTabs[0].path).toBe("/projects/web/gamma");

    // Ungroup
    store.ungroupTabs();
    expect(get(store).openTabs[0].group).toBeNull();

    // Collapse all and expand all
    store.groupByParentFolder();
    store.collapseAllGroups();
    expect(get(store).collapsedGroups.length).toBeGreaterThan(0);
    store.expandAllGroups();
    expect(get(store).collapsedGroups).toEqual([]);

    // Collapse inactive groups
    store.collapseInactiveGroups();
    const active = get(store).openTabs.find((t) => t.isActive);
    if (active?.group) {
      expect(get(store).collapsedGroups).not.toContain(active.group);
    }
    store.expandAllGroups();

    for (const tab of get(store).openTabs) await store.closeTab(tab.id);
  });

  it("restores groups and collapsed groups, and a quit mid-restore cannot drop the unsaved half", async () => {
    const tabs = [
      { path: "/projects/devtools/alpha", pinned: false, group: "devtools", color: "blue", viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/projects/devtools/beta", pinned: true, group: "devtools", viewTab: "history", searchQuery: "", selectedBranch: null },
      { path: "/projects/web/gamma", pinned: false, group: "web", color: "orange", viewTab: "work", searchQuery: "", selectedBranch: null },
      { path: "/projects/web/delta", pinned: false, group: "web", viewTab: "code", searchQuery: "", selectedBranch: null },
    ];
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        epoch: 5,
        tabs,
        activePath: "/projects/devtools/alpha",
        recents: tabs.map((tab) => tab.path),
        lastClosed: [],
        collapsedGroups: ["web"],
        groupColors: [
          { group: "devtools", color: "teal" },
          { group: "web", color: "violet" },
        ],
      }),
    });
    const gate = deferred<void>();
    let resolves = 0;
    const invoke = makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        resolves += 1;
        if (resolves === 3) await gate.promise;
        const path = String(args?.repoPath ?? "");
        return { path, name: path.split("/").pop(), is_bare: false } as never;
      },
    });
    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: makeGraph().api,
      filter: makeFilter(),
    });
    const restoring = store.restoreWorkspace();
    await vi.waitFor(() => expect(resolves).toBe(3));
    store.flushPersistedWorkspace();
    const during = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}") as {
      tabs?: Array<{ path: string; group?: string; color?: string }>;
      collapsedGroups?: string[];
      groupColors?: Array<{ group: string; color: string }>;
    };
    expect(during.tabs?.map((tab) => tab.path)).toEqual(tabs.map((tab) => tab.path));
    expect(during.tabs?.map((tab) => tab.group)).toEqual(["devtools", "devtools", "web", "web"]);
    expect(during.tabs?.map((tab) => tab.color ?? null)).toEqual(["blue", null, "orange", null]);
    expect(during.collapsedGroups).toEqual(["web"]);
    expect(during.groupColors).toEqual([
      { group: "devtools", color: "teal" },
      { group: "web", color: "violet" },
    ]);

    gate.resolve();
    await restoring;
    const state = get(store);
    expect(state.openTabs.map((tab) => tab.path)).toEqual(tabs.map((tab) => tab.path));
    expect(state.openTabs.map((tab) => tab.group)).toEqual(["devtools", "devtools", "web", "web"]);
    expect(state.openTabs.find((tab) => tab.path.endsWith("beta"))?.pinned).toBe(true);
    expect(state.openTabs.map((tab) => tab.color ?? null)).toEqual(["blue", null, "orange", null]);
    expect(state.groupColors).toEqual([
      { group: "devtools", color: "teal" },
      { group: "web", color: "violet" },
    ]);
    expect(state.collapsedGroups).toEqual(["web"]);
    expect(state.currentPath).toBe("/projects/devtools/alpha");
  });

  it("keeps an untrusted repository in the restored workspace without prompting", async () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        epoch: 2,
        tabs: [
          { path: "/r/one", pinned: false, group: "devtools", viewTab: "work", searchQuery: "", selectedBranch: null },
          { path: "/r/two", pinned: false, group: "web", viewTab: "work", searchQuery: "", selectedBranch: null },
        ],
        activePath: "/r/one",
        recents: [],
        lastClosed: [],
        collapsedGroups: ["web"],
      }),
    });
    const calls: string[] = [];
    const invoke: InvokeFn = async (command) => {
      calls.push(command);
      if (command === "cmd_resolve_repo") {
        throw new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: explicit approval required");
      }
      throw new Error(`unexpected ${command}`);
    };
    const store = createRepoStore({
      invoke,
      storage,
      caseInsensitive: true,
      graph: makeGraph().api,
      filter: makeFilter(),
    });
    await store.restoreWorkspace();
    expect(get(promptState)).toBeNull();
    const gitCalls = calls.filter((command) => command !== "cmd_set_recent_menu");
    expect(gitCalls).toEqual(["cmd_resolve_repo", "cmd_resolve_repo"]);
    expect(get(store).openTabs.map((tab) => [tab.path, tab.group])).toEqual([
      ["/r/one", "devtools"],
      ["/r/two", "web"],
    ]);
    expect(get(store).collapsedGroups).toEqual(["web"]);
  });
});


describe("repoStore mutation targets", () => {
  afterEach(() => {
    vi.useRealTimers();
    cancelPrompt();
  });

  type Call = { cmd: string; repoPath: string };

  function recording(extra: Partial<Record<string, InvokeFn>> = {}) {
    const calls: Call[] = [];
    const track =
      (cmd: string): InvokeFn =>
      async (_c, args) => {
        calls.push({ cmd, repoPath: String(args?.repoPath) });
        return undefined as never;
      };
    const invoke = makeInvoke({
      cmd_discard_changes: track("cmd_discard_changes"),
      cmd_discard_changes_batch: track("cmd_discard_changes_batch"),
      cmd_preview_clean_untracked: async (_c, args) => {
        calls.push({ cmd: "cmd_preview_clean_untracked", repoPath: String(args?.repoPath) });
        return ["u1.txt", "u2.txt"] as never;
      },
      cmd_add_to_gitignore: track("cmd_add_to_gitignore"),
      cmd_restore_file_from_commit: track("cmd_restore_file_from_commit"),
      cmd_reset: track("cmd_reset"),
      cmd_delete_branch: track("cmd_delete_branch"),
      cmd_create_branch: track("cmd_create_branch"),
      cmd_rename_branch: track("cmd_rename_branch"),
      cmd_set_upstream: track("cmd_set_upstream"),
      cmd_create_tag: track("cmd_create_tag"),
      cmd_delete_tag: track("cmd_delete_tag"),
      cmd_push_tag: track("cmd_push_tag"),
      cmd_delete_remote_tag: track("cmd_delete_remote_tag"),
      ...extra,
    });
    return { calls, ...makeStore(invoke) };
  }

  async function openAB(store: ReturnType<typeof makeStore>["store"]) {
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    return { a, b: store.captureTarget()! };
  }

  it("undoDiscard pops the discard's own entry wherever it stands, in the repository it was made in", async () => {
    const actions: unknown[] = [];
    const { store } = recording({
      cmd_stash_list: async () =>
        ({
          entries: ["aaaa1111", "bbbb2222"].map((oid, index) => ({
            index,
            oid,
            selector: `stash@{${index}}`,
            subject: "",
            message: "",
            branch: null,
            timestamp: 0,
          })),
          truncated: false,
        }) as never,
      cmd_stash_action: async (_cmd, args) => {
        actions.push(args);
        return "" as never;
      },
    });
    const { a } = await openAB(store);
    expect((await store.undoDiscard("bbbb2222", a)).ok).toBe(true);
    expect(actions).toEqual([{ repoPath: "/r/a", action: "pop", index: 1, expectedOid: "bbbb2222" }]);

    const gone = await store.undoDiscard("cccc3333", a);
    expect(gone.ok).toBe(false);
    expect(gone.error).toContain("no longer in the Stash list");
    expect(actions).toHaveLength(1);
  });

  it("previewDiscard names a path only when one was asked about", async () => {
    const asked: unknown[] = [];
    const { store } = recording({
      cmd_preview_discard: async (_cmd, args) => {
        asked.push(args);
        return { checkout: "/r/a", files: [], left: [] } as never;
      },
    });
    const { a } = await openAB(store);
    await store.previewDiscard(false, a);
    await store.previewDiscard(false, a, "f.txt");
    expect(asked).toEqual([
      { repoPath: "/r/a", newOnly: false },
      { repoPath: "/r/a", newOnly: false, filePath: "f.txt" },
    ]);
  });

  it("captureTarget names the active tab and is null with none open", async () => {
    const { store } = recording();
    expect(store.captureTarget()).toBeNull();
    await store.openRepo("/r/a");
    expect(store.captureTarget()).toMatchObject({ path: "/r/a" });
  });

  it("runs a captured target against its own repository after another tab became active", async () => {
    const { store, calls } = recording();
    const { a } = await openAB(store);
    const outcome = await store.discardChanges("f.txt", a);
    expect(outcome.ok).toBe(true);
    expect(calls).toEqual([{ cmd: "cmd_discard_changes", repoPath: "/r/a" }]);
  });

  it("refuses a target whose tab was closed, running nothing", async () => {
    const { store, calls } = recording();
    const { a } = await openAB(store);
    await store.closeTab(a.tabId);
    const outcome = await store.discardChanges("f.txt", a);
    expect(outcome).toMatchObject({ ok: false, refused: true });
    expect(outcome.error).toMatch(/repository changed/);
    expect(calls).toEqual([]);
  });

  it("refuses a repo-gone target, running nothing", async () => {
    const { store, calls } = recording();
    const { a } = await openAB(store);
    store.markRepoGone("/r/a");
    const gone = await store.deleteBranch("x", false, a);
    expect(gone).toMatchObject({ ok: false, refused: true });
    expect(calls).toEqual([]);
  });

  it("refuses an explicit null target rather than falling back to whichever tab is active", async () => {
    const { store, calls } = recording();
    await store.openRepo("/r/a");
    const outcome = await store.discardChanges("f.txt", null);
    expect(outcome).toMatchObject({ ok: false, refused: true });
    expect(calls).toEqual([]);
  });

  it("a same-path reopen keeps the target valid", async () => {
    const { store, calls } = recording();
    const { a } = await openAB(store);
    await store.openRepo("/r/a");
    await store.createBranch("n", "abc", a);
    expect(calls).toEqual([{ cmd: "cmd_create_branch", repoPath: "/r/a" }]);
  });

  type Mutating = ReturnType<typeof makeStore>["store"];
  it.each([
    ["discardChanges", (s: Mutating, t: never) => s.discardChanges("f", t), "cmd_discard_changes"],
    [
      "discardChangesBatch",
      (s: Mutating, t: never) => s.discardChangesBatch([{ path: "f1", kind: "new", token: "1" }], t),
      "cmd_discard_changes_batch",
    ],
    ["addToGitignore", (s: Mutating, t: never) => s.addToGitignore("/f", t), "cmd_add_to_gitignore"],
    [
      "restoreFileFromCommit",
      (s: Mutating, t: never) => s.restoreFileFromCommit("a".repeat(40), "f", false, t),
      "cmd_restore_file_from_commit",
    ],
    ["resetTo", (s: Mutating, t: never) => s.resetTo("keep", "abc", t), "cmd_reset"],
    ["deleteBranch", (s: Mutating, t: never) => s.deleteBranch("x", false, t), "cmd_delete_branch"],
    ["renameBranch", (s: Mutating, t: never) => s.renameBranch("x", "y", t), "cmd_rename_branch"],
    ["setUpstream", (s: Mutating, t: never) => s.setUpstream("x", null, t), "cmd_set_upstream"],
    ["createTag", (s: Mutating, t: never) => s.createTag("v1", undefined, undefined, t), "cmd_create_tag"],
    ["deleteTag", (s: Mutating, t: never) => s.deleteTag("v1", t), "cmd_delete_tag"],
    ["pushTag", (s: Mutating, t: never) => s.pushTag("origin", "v1", t), "cmd_push_tag"],
    ["deleteRemoteTag", (s: Mutating, t: never) => s.deleteRemoteTag("origin", "v1", t), "cmd_delete_remote_tag"],
  ])("%s after a pending prompt and a tab switch hits the captured repo", async (_n, run, cmd) => {
    const { store, calls } = recording();
    await store.openRepo("/r/a");
    const target = store.captureTarget()!;
    const { askConfirm } = await import("../modalStore");
    const pending = askConfirm({ title: "t", message: "m" } as never);
    await store.openRepo("/r/b");
    completePrompt(true);
    expect(await pending).toBe(true);
    await run(store, target as never);
    expect(calls).toEqual([{ cmd, repoPath: "/r/a" }]);
  });

  it("previewDiscard and discardChangesBatch send the shown files to the captured checkout", async () => {
    const ipcCalls: Array<{ cmd: string; args: Record<string, unknown> | undefined }> = [];
    const file = { path: "a b.txt", kind: "new" as const, token: "1" };
    const invoke = makeInvoke({
      cmd_preview_discard: async (cmd, args) => {
        ipcCalls.push({ cmd, args });
        return { checkout: "/r/a", files: [file], left: [] } as never;
      },
      cmd_discard_changes_batch: async (cmd, args) => {
        ipcCalls.push({ cmd, args });
        return { policy: { status: "allowed", checked: true }, output: { discarded: 1 } } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/a");
    const target = store.captureTarget()!;
    await store.openRepo("/r/b");

    const plan = await store.previewDiscard(true, target);
    const outcome = await store.discardChangesBatch(plan.files, target);
    expect(outcome.output).toEqual({ discarded: 1 });
    expect(ipcCalls).toEqual([
      { cmd: "cmd_preview_discard", args: { repoPath: "/r/a", newOnly: true } },
      { cmd: "cmd_discard_changes_batch", args: { repoPath: "/r/a", files: [{ path: "a b.txt", token: "1" }] } },
    ]);
  });

  it("discardSelectivePatch sends the shown content id and answers a token that undoes it in the captured checkout", async () => {
    const ipcCalls: Array<{ cmd: string; args: Record<string, unknown> | undefined }> = [];
    const policy = { status: "allowed", checked: true };
    const invoke = makeInvoke({
      cmd_discard_selective_patch: async (cmd, args) => {
        ipcCalls.push({ cmd, args });
        return { policy, output: "t:1" } as never;
      },
      cmd_undo_selective_discard: async (cmd, args) => {
        ipcCalls.push({ cmd, args });
        return { policy, output: null } as never;
      },
    });
    const { store } = makeStore(invoke);
    await store.openRepo("/r/a");
    const target = store.captureTarget()!;
    const filePatch = { old_path: "f", new_path: "f", hunks: [] };
    const outcome = await store.discardSelectivePatch(filePatch, "814f4a4", target);
    expect(outcome.output).toBe("t:1");
    await store.openRepo("/r/b");
    expect((await store.undoSelectiveDiscard("t:1", target)).ok).toBe(true);
    expect(ipcCalls).toEqual([
      { cmd: "cmd_discard_selective_patch", args: { repoPath: "/r/a", filePatch, worktreeId: "814f4a4" } },
      { cmd: "cmd_undo_selective_discard", args: { repoPath: "/r/a", undoToken: "t:1" } },
    ]);
  });

  it("an Undo created after a delete restores into the originating repository", async () => {
    const { store, calls } = recording();
    const { a } = await openAB(store);
    await store.deleteBranch("x", false, a);
    await store.createBranch("x", "sha", a);
    expect(calls.map((c) => c.repoPath)).toEqual(["/r/a", "/r/a"]);
  });

  it("flags a failure as surfaced only when its repository is the active one", async () => {
    const { store } = recording({
      cmd_create_branch: async () => {
        throw new Error("exists");
      },
    });
    const { a, b } = await openAB(store);
    const background = await store.createBranch("x", "abc", a);
    expect(background).toMatchObject({ ok: false, surfaced: false });
    const active = await store.createBranch("x", "abc", b);
    expect(active).toMatchObject({ ok: false, surfaced: true });
  });

  it("a refusal is not surfaced", async () => {
    const { store } = recording();
    const { a } = await openAB(store);
    await store.closeTab(a.tabId);
    const outcome = await store.createBranch("x", "abc", a);
    expect(outcome.surfaced).toBe(false);
  });

  it("drops the watcher echo of a held mutation", async () => {
    vi.useFakeTimers();
    const loads = { n: 0 };
    const hold = deferred<unknown>();
    const { store } = recording({
      cmd_commit: async () => hold.promise as never,
      cmd_list_branches: async () => {
        loads.n += 1;
        return [] as never;
      },
    });
    await store.openRepo("/r/a");
    loads.n = 0;
    const running = store.commit("m");
    await vi.advanceTimersByTimeAsync(0);
    await store.handleRepoChanged("/r/a");
    await vi.advanceTimersByTimeAsync(400);
    expect(loads.n).toBe(0);
    hold.resolve(undefined);
    await running;
  });
});

describe("repoStore bulk operations go through runMutating", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("holds mutation activity for each repo and between queued repos", async () => {
    const holds: Record<string, ReturnType<typeof deferred<unknown>>> = {
      "/r/a": deferred(),
      "/r/b": deferred(),
    };
    const { store } = makeStore(
      makeInvoke({ cmd_pull: async (_c, args) => holds[String(args?.repoPath)].promise as never }),
    );
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    const seen: Record<string, string[]>[] = [];
    const stop = store.mutationActivity.subscribe((v) => seen.push(v));
    const run = store.runAcrossOpenRepos("pull", { concurrency: 1 });
    await new Promise((r) => setTimeout(r, 0));
    expect(get(store.mutationActivity)["/r/a"]).toContain("pull");
    holds["/r/a"].resolve({ policy: null, output: "ok" });
    await new Promise((r) => setTimeout(r, 0));
    expect(get(store.mutationActivity)["/r/b"]).toContain("pull");
    holds["/r/b"].resolve({ policy: null, output: "ok" });
    await run;
    stop();
    const busy = seen.map((v) => gitActionCount(v) > 0);
    const firstBusy = busy.indexOf(true);
    expect(firstBusy).toBeGreaterThanOrEqual(0);
    expect(busy.slice(firstBusy, busy.lastIndexOf(true) + 1).every(Boolean)).toBe(true);
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
  });

  it("records a verdict and an action per repo, ok:false for the failing one", async () => {
    const verdict = vi.spyOn(harnessStore, "recordVerdict");
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(
      makeInvoke({
        cmd_pull: async (_c, args) => {
          if (String(args?.repoPath) === "/r/b") throw new Error("diverged");
          return { policy: { status: "allow" }, output: "ok" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    verdict.mockClear();
    action.mockClear();
    const report = await store.runAcrossOpenRepos("pull");
    expect(report.failed).toBe(1);
    expect(report.succeeded).toBe(1);
    const byRepo = Object.fromEntries(action.mock.calls.map(([a]) => [a.repoPath, a]));
    expect(byRepo["/r/a"]).toMatchObject({ kind: "pull", ok: true });
    expect(byRepo["/r/b"]).toMatchObject({ kind: "pull", ok: false });
    expect(verdict.mock.calls.some(([, p]) => p === "/r/a")).toBe(true);
  });

  it("arms the echo window before the pull is invoked", async () => {
    vi.useFakeTimers();
    const loads = { n: 0 };
    const hold = deferred<unknown>();
    const { store } = makeStore(
      makeInvoke({
        cmd_pull: async () => hold.promise as never,
        cmd_list_branches: async () => {
          loads.n += 1;
          return [] as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    loads.n = 0;
    const run = store.runAcrossOpenRepos("pull");
    await vi.advanceTimersByTimeAsync(0);
    await store.handleRepoChanged("/r/a");
    await vi.advanceTimersByTimeAsync(400);
    expect(loads.n).toBe(0);
    hold.resolve({ policy: null, output: "ok" });
    await run;
  });

  it("skips a tab that closed before its turn", async () => {
    const pulled: string[] = [];
    const hold = deferred<unknown>();
    const { store } = makeStore(
      makeInvoke({
        cmd_pull: async (_c, args) => {
          pulled.push(String(args?.repoPath));
          if (String(args?.repoPath) === "/r/a") await hold.promise;
          return { policy: null, output: "ok" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    const b = store.captureTarget()!;
    const run = store.runAcrossOpenRepos("pull", { concurrency: 1 });
    await new Promise((r) => setTimeout(r, 0));
    await store.closeTab(b.tabId);
    hold.resolve({ policy: null, output: "ok" });
    const report = await run;
    expect(pulled).toEqual(["/r/a"]);
    expect(report.results.find((r) => r.path === "/r/b")?.status).toBe("skipped");
  });
});

describe("repoStore per-path mutation queue", () => {
  it("runs two mutations on one repository one after the other and counts the queued one", async () => {
    const order: string[] = [];
    const first = deferred<unknown>();
    const { store } = makeStore(
      makeInvoke({
        cmd_commit: async () => {
          order.push("commit:start");
          await first.promise;
          order.push("commit:end");
          return undefined as never;
        },
        cmd_push: async () => {
          order.push("push:start");
          return undefined as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const commit = store.commit("m");
    const push = store.push();
    await new Promise((r) => setTimeout(r, 0));
    expect(order).toEqual(["commit:start"]);
    expect(get(store.mutationActivity)["/r/a"]).toEqual(["commit", "push"]);
    first.resolve(undefined);
    await Promise.all([commit, push]);
    expect(order).toEqual(["commit:start", "commit:end", "push:start"]);
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
  });

  it("a hung mutation holds up its own repository only", async () => {
    const hang = deferred<unknown>();
    const { store } = makeStore(
      makeInvoke({
        cmd_commit: async () => hang.promise as never,
        cmd_create_branch: async () => undefined as never,
      }),
    );
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    const hung = store.commit("m");
    await new Promise((r) => setTimeout(r, 0));
    expect((await store.createBranch("n", "abc", a)).ok).toBe(true);
    hang.resolve(undefined);
    await hung;
  });

  it("refuses a queued mutation whose tab closed while it waited", async () => {
    const first = deferred<unknown>();
    const calls: string[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_commit: async () => first.promise as never,
        cmd_delete_branch: async (_c, args) => void calls.push(String(args?.repoPath)) as never,
      }),
    );
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    const running = store.commit("m");
    const queued = store.deleteBranch("x", false, a);
    await store.openRepo("/r/b");
    await store.closeTab(a.tabId);
    first.resolve(undefined);
    await running;
    expect(await queued).toMatchObject({ ok: false, refused: true });
    expect(calls).toEqual([]);
  });
});

describe("repoStore echo replay and queue release", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  function reloading(pull: InvokeFn, loads: { n: number }) {
    return makeStore(
      makeInvoke({
        cmd_pull: pull,
        cmd_list_branches: async () => {
          loads.n += 1;
          return [] as never;
        },
      }),
    );
  }

  it("replays a change made during a held pull that then fails", async () => {
    vi.useFakeTimers();
    const loads = { n: 0 };
    const hold = deferred<unknown>();
    const { store } = reloading(async () => {
      await hold.promise;
      throw new Error("conflict");
    }, loads);
    await store.openRepo("/r/a");
    loads.n = 0;
    const running = store.pull();
    await vi.advanceTimersByTimeAsync(0);
    await store.handleRepoChanged("/r/a");
    await vi.advanceTimersByTimeAsync(600);
    expect(loads.n).toBe(0);
    hold.resolve(undefined);
    await running;
    await vi.advanceTimersByTimeAsync(600);
    expect(loads.n).toBeGreaterThan(0);
  });

  it("replays a change dropped during a bulk pull, which skips its own refresh", async () => {
    vi.useFakeTimers();
    const loads = { n: 0 };
    const hold = deferred<unknown>();
    const { store } = reloading(async () => {
      await hold.promise;
      return { policy: null, output: "ok" } as never;
    }, loads);
    await store.openRepo("/r/a");
    const run = store.runAcrossOpenRepos("pull", { only: ["/r/a"] });
    await vi.advanceTimersByTimeAsync(0);
    await store.handleRepoChanged("/r/a");
    hold.resolve(undefined);
    await run;
    loads.n = 0;
    await vi.advanceTimersByTimeAsync(600);
    expect(loads.n).toBeGreaterThan(0);
  });

  it("does not replay when the mutation refreshed itself", async () => {
    vi.useFakeTimers();
    const loads = { n: 0 };
    const hold = deferred<unknown>();
    const { store } = reloading(async () => {
      await hold.promise;
      return { policy: null, output: "ok" } as never;
    }, loads);
    await store.openRepo("/r/a");
    const running = store.pull();
    await vi.advanceTimersByTimeAsync(0);
    await store.handleRepoChanged("/r/a");
    hold.resolve(undefined);
    await running;
    loads.n = 0;
    await vi.advanceTimersByTimeAsync(600);
    expect(loads.n).toBe(0);
  });
});

describe("file, worktree and branch-cleanup mutations (ft-d61584de)", () => {
  const guarded = (output: unknown) => ({ policy: null, output }) as never;
  const sent: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const record = (cmd: string, output: unknown = null) =>
    async (_c: string, args?: Record<string, unknown>) => {
      sent.push({ cmd, args: args ?? {} });
      return guarded(output);
    };
  afterEach(() => {
    sent.length = 0;
    vi.restoreAllMocks();
  });

  it("each is counted by the quit guard while it is pending, and journalled once it settles", async () => {
    const hold = deferred<unknown>();
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(makeInvoke({ cmd_prune_worktree: async () => hold.promise as never }));
    await store.openRepo("/r/a");
    const target = store.captureTarget();
    const pending = store.pruneWorktrees(target);
    await new Promise((r) => setTimeout(r, 0));
    expect(gitActionCount(get(store.mutationActivity))).toBe(1);
    expect(get(store.mutationActivity)["/r/a"]).toEqual(["worktree-prune"]);
    hold.resolve({ policy: null, output: null });
    expect((await pending).ok).toBe(true);
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
    expect(action).toHaveBeenCalledWith(expect.objectContaining({ repoPath: "/r/a", kind: "worktree-prune", ok: true }));
  });

  it("queue behind one another per repository", async () => {
    const holds = [deferred<unknown>(), deferred<unknown>()];
    let started = 0;
    const { store } = makeStore(makeInvoke({ cmd_prune_worktree: async () => holds[started++].promise as never }));
    await store.openRepo("/r/a");
    const target = store.captureTarget();
    const first = store.pruneWorktrees(target);
    const second = store.pruneWorktrees(target);
    await new Promise((r) => setTimeout(r, 0));
    expect(started).toBe(1);
    expect(gitActionCount(get(store.mutationActivity))).toBe(2);
    holds[0].resolve(guarded(null));
    await first;
    await new Promise((r) => setTimeout(r, 0));
    expect(started).toBe(2);
    holds[1].resolve(guarded(null));
    await second;
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
  });

  it("a worktree cache sync that fails is journalled as failed and returns the failure", async () => {
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(makeInvoke({ cmd_worktree_cow_sync: async () => { throw new Error("cow refused"); } }));
    await store.openRepo("/r/a");
    const outcome = await store.worktreeCowSync("/r/a/.claude/worktrees/x", store.captureTarget());
    expect(outcome).toMatchObject({ ok: false, error: expect.stringContaining("cow refused") });
    expect(action).toHaveBeenCalledWith(expect.objectContaining({ kind: "worktree-cow-sync", ok: false }));
  });

  it("move, delete and create send their arguments to the target's repository and return the delete outcome", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_move_path: record("cmd_move_path"),
      cmd_delete_path: record("cmd_delete_path", { left_behind: true }),
      cmd_create_file: record("cmd_create_file"),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    expect((await store.movePath("x.ts", "y.ts", a)).ok).toBe(true);
    const deleted = await store.deletePath("old.ts", a);
    expect(deleted).toMatchObject({ ok: true, output: { left_behind: true } });
    expect((await store.createFile("new.ts", a)).ok).toBe(true);
    expect(sent).toEqual([
      { cmd: "cmd_move_path", args: { repoPath: "/r/a", from: "x.ts", to: "y.ts" } },
      { cmd: "cmd_delete_path", args: { repoPath: "/r/a", path: "old.ts" } },
      { cmd: "cmd_create_file", args: { repoPath: "/r/a", filePath: "new.ts" } },
    ]);
  });

  it("move, delete and create given an explicit checkout run there, whatever tab is in front, and leave that tab's error alone", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_move_path: record("cmd_move_path"),
      cmd_delete_path: record("cmd_delete_path", { left_behind: false }),
      cmd_create_file: record("cmd_create_file"),
    }));
    await store.openRepo("/r/a");
    expect((await store.movePath("x.ts", "y.ts", null, "/r/a-wt")).ok).toBe(true);
    expect(await store.deletePath("old.ts", null, "/r/a-wt")).toMatchObject({ ok: true, output: { left_behind: false } });
    expect((await store.createFile("new.ts", store.captureTarget(), "/r/a-wt")).ok).toBe(true);
    expect(sent).toEqual([
      { cmd: "cmd_move_path", args: { repoPath: "/r/a-wt", from: "x.ts", to: "y.ts" } },
      { cmd: "cmd_delete_path", args: { repoPath: "/r/a-wt", path: "old.ts" } },
      { cmd: "cmd_create_file", args: { repoPath: "/r/a-wt", filePath: "new.ts" } },
    ]);
    expect(get(store).error).toBeNull();
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
  });

  it("add, remove, lock, unlock, merge-teardown and branch delete send to the target's repository, journalled by kind", async () => {
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(makeInvoke({
      cmd_add_worktree: record("cmd_add_worktree", { path: "/w" }),
      cmd_remove_worktree: record("cmd_remove_worktree", {}),
      cmd_lock_worktree: record("cmd_lock_worktree"),
      cmd_unlock_worktree: record("cmd_unlock_worktree"),
      cmd_worktree_merge_teardown: record("cmd_worktree_merge_teardown", { merged: true }),
      cmd_delete_branch: record("cmd_delete_branch"),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    const request = { targetPath: "/w", newBranch: "feat", startPoint: null, detach: false, cowCaches: true, runHooks: false };
    expect(await store.addWorktree(request, a)).toMatchObject({ ok: true, output: { path: "/w" } });
    expect((await store.removeWorktree("/w", true, a)).ok).toBe(true);
    expect((await store.lockWorktree("/w", a)).ok).toBe(true);
    expect((await store.unlockWorktree("/w", a)).ok).toBe(true);
    const merge = { worktreePath: "/w", targetBranch: null, squash: false, expectedTip: "abc" };
    expect(await store.worktreeMergeTeardown(merge, a)).toMatchObject({ ok: true, output: { merged: true } });
    expect((await store.deleteBranch("feat", false, a, true)).ok).toBe(true);
    expect(sent).toEqual([
      { cmd: "cmd_add_worktree", args: { repoPath: "/r/a", ...request } },
      { cmd: "cmd_remove_worktree", args: { repoPath: "/r/a", targetPath: "/w", force: true } },
      { cmd: "cmd_lock_worktree", args: { repoPath: "/r/a", targetPath: "/w", reason: null } },
      { cmd: "cmd_unlock_worktree", args: { repoPath: "/r/a", targetPath: "/w" } },
      { cmd: "cmd_worktree_merge_teardown", args: { repoPath: "/r/a", ...merge, requireWriteTree: false } },
      { cmd: "cmd_delete_branch", args: { repoPath: "/r/a", branchName: "feat", force: false } },
    ]);
    const kinds = action.mock.calls.map(([entry]) => entry.kind);
    expect(kinds).toEqual(expect.arrayContaining(["worktree", "worktree-remove", "worktree-lock", "worktree-unlock", "worktree-merge", "branch-delete"]));
    expect(action.mock.calls.every(([entry]) => entry.repoPath === "/r/a" && entry.ok === true)).toBe(true);
  });

  it("a worktree command for a repository whose tab is gone is refused and nothing is sent", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_remove_worktree: record("cmd_remove_worktree"),
      cmd_worktree_merge_teardown: record("cmd_worktree_merge_teardown"),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    await store.closeTab(a.tabId);
    expect(await store.removeWorktree("/w", false, a)).toMatchObject({ ok: false, refused: true });
    expect(await store.worktreeMergeTeardown({ worktreePath: "/w", targetBranch: null, squash: false, expectedTip: "x" }, a)).toMatchObject({ ok: false, refused: true });
    expect(await store.removeWorktree("/w", false, null)).toMatchObject({ ok: false, refused: true });
    expect(sent).toEqual([]);
  });

  it("moveWorktree and repairWorktree send to the target repository, journal by kind, and refuse closed tabs", async () => {
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(makeInvoke({
      cmd_move_worktree: record("cmd_move_worktree"),
      cmd_repair_worktree: record("cmd_repair_worktree"),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    expect((await store.moveWorktree("/w/old", "/w/new", a, true)).ok).toBe(true);
    const links = { moved: null, getsGitFile: ["/w/x"] };
    const byHand = { moved: { recorded: "/w/old", now_at: "/w/new" }, getsGitFile: [] };
    expect((await store.repairWorktree(links, a, true)).ok).toBe(true);
    expect((await store.repairWorktree(byHand, a, true)).ok).toBe(true);
    expect(sent).toEqual([
      { cmd: "cmd_move_worktree", args: { repoPath: "/r/a", sourcePath: "/w/old", destinationPath: "/w/new" } },
      { cmd: "cmd_repair_worktree", args: { repoPath: "/r/a", ...links } },
      { cmd: "cmd_repair_worktree", args: { repoPath: "/r/a", ...byHand } },
    ]);
    const kinds = action.mock.calls.map(([entry]) => entry.kind);
    expect(kinds).toEqual(expect.arrayContaining(["worktree-move", "worktree-repair"]));

    await store.closeTab(a.tabId);
    expect(await store.moveWorktree("/w/old", "/w/new", a, true)).toMatchObject({ ok: false, refused: true });
    expect(await store.repairWorktree(links, a, true)).toMatchObject({ ok: false, refused: true });
    expect(sent).toHaveLength(3);
  });

  it("auto-fetch follows a worktree to its new folder", async () => {
    const done = { policy: null, output: { moved: [{ from: "/w/old", to: "/w/new" }], not_followed: [] } };
    const answer = (async () => done) as InvokeFn;
    const { store } = makeStore(makeInvoke({ cmd_move_worktree: answer, cmd_repair_worktree: answer }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    for (const relocate of [
      () => store.moveWorktree("/w/old", "/w/new", a, true),
      () => store.repairWorktree({ moved: { recorded: "/w/old", now_at: "/w/new" }, getsGitFile: [] }, a, true),
    ]) {
      store.setAutoFetch("/w/old", { enabled: true, minutes: 15 });
      expect((await relocate()).ok).toBe(true);
      expect(store.autoFetchSetting("/w/old")).toBeNull();
      expect(store.autoFetchSetting("/w/new")).toEqual({ enabled: true, minutes: 15 });
    }
  });

  it("handled keeps a failure off the session's error banner, while it is still returned and journalled as failed", async () => {
    const action = vi.spyOn(harnessStore, "recordAction");
    const { store } = makeStore(makeInvoke({ cmd_add_worktree: async () => { throw new Error("add refused"); } }));
    await store.openRepo("/r/a");
    const request = { targetPath: "/w", newBranch: null, startPoint: null, detach: true, cowCaches: true, runHooks: false };
    const handled = await store.addWorktree(request, store.captureTarget(), true);
    expect(handled).toMatchObject({ ok: false, error: expect.stringContaining("add refused"), surfaced: false });
    expect(get(store).error).toBeNull();
    expect(action).toHaveBeenCalledWith(expect.objectContaining({ kind: "worktree", ok: false }));
    const unhandled = await store.addWorktree(request, store.captureTarget());
    expect(unhandled.ok).toBe(false);
    expect(get(store).errorNotice?.message).toContain("add refused");
    expect(get(store).error).toBeNull();
  });

  it("targetForPath names an open tab, opens a missing one without taking the screen, and is null when it cannot open", async () => {
    const { store } = makeStore(makeInvoke({}));
    await store.openRepo("/r/a");
    await store.openRepo("/r/b");
    const front = store.captureTarget()!;
    expect(await store.targetForPath("/r/b")).toEqual(front);
    const opened = await store.targetForPath("/r/c");
    expect(opened).toMatchObject({ path: "/r/c" });
    expect(store.captureTarget()).toEqual(front);
    expect(store.targetIsActive(opened)).toBe(false);
    expect(await store.targetForPath("")).toBeNull();
  });

  describe("targetForPath adversarial", () => {
    const resolving = (aliases: Record<string, string>) => makeInvoke({
      cmd_resolve_repo: async (_cmd, args) => {
        const raw = String(args?.repoPath ?? "");
        const path = aliases[raw] ?? raw;
        return { path, name: path.split("/").pop(), is_bare: false } as never;
      },
    });

    it("names the tab a symlinked or aliased spelling resolves to, opening it once and keeping the screen", async () => {
      const { store } = makeStore(resolving({ "/link/main": "/real/main" }));
      await store.openRepo("/r/front");
      const front = store.captureTarget()!;
      const target = await store.targetForPath("/link/main");
      expect(target).toMatchObject({ path: "/real/main" });
      expect(store.captureTarget()).toEqual(front);
      expect(get(store).openTabs.filter((tab) => tab.path === "/real/main")).toHaveLength(1);
      // Asked again, by either spelling, it names the same tab and opens no second one.
      expect(await store.targetForPath("/link/main")).toEqual(target);
      expect(await store.targetForPath("/real/main")).toEqual(target);
      expect(get(store).openTabs).toHaveLength(2);
    });

    it("a trailing slash names the open tab and opens nothing new", async () => {
      const { store } = makeStore(makeInvoke({}));
      await store.openRepo("/r/a");
      const a = store.captureTarget()!;
      await store.openRepo("/r/b");
      expect(await store.targetForPath("/r/a/")).toEqual(a);
      expect(get(store).openTabs).toHaveLength(2);
    });

    it("a linked worktree and its main checkout are two repositories: each path names its own tab", async () => {
      const { store } = makeStore(makeInvoke({}));
      await store.openRepo("/r/main");
      const main = store.captureTarget()!;
      await store.openRepo("/r/main/.claude/worktrees/lane");
      const lane = store.captureTarget()!;
      expect(await store.targetForPath("/r/main")).toEqual(main);
      expect(await store.targetForPath("/r/main/.claude/worktrees/lane")).toEqual(lane);
      expect(main.tabId).not.toBe(lane.tabId);
    });

    it("two asks for the same unopened checkout at once share one tab", async () => {
      const { store } = makeStore(makeInvoke({}));
      await store.openRepo("/r/front");
      const [one, two] = await Promise.all([store.targetForPath("/r/new"), store.targetForPath("/r/new")]);
      expect(one).not.toBeNull();
      expect(two).toEqual(one);
      expect(get(store).openTabs.filter((tab) => tab.path === "/r/new")).toHaveLength(1);
    });

    it("is null, not a target that will only be refused later, for a checkout that is gone", async () => {
      let gone = false;
      const { store } = makeStore(makeInvoke({ cmd_resolve_repo: async (_cmd, args) => {
        if (gone) throw new Error("not a git repository");
        return { path: String(args?.repoPath ?? ""), name: "r", is_bare: false } as never;
      } }));
      await store.openRepo("/r/a");
      await store.openRepo("/r/b");
      gone = true;
      store.markRepoGone("/r/a");
      expect(await store.targetForPath("/r/a")).toBeNull();
    });

    it("a path that cannot be opened is null and leaves no tab behind", async () => {
      const { store } = makeStore(makeInvoke({ cmd_resolve_repo: async () => { throw new Error("not a git repository"); } }));
      expect(await store.targetForPath("/nowhere")).toBeNull();
      expect(get(store).openTabs).toEqual([]);
    });

    it("looks an open tab up without opening one when asked not to", async () => {
      const { store } = makeStore(makeInvoke({}));
      await store.openRepo("/r/a");
      const a = store.captureTarget()!;
      await store.openRepo("/r/b");
      expect(await store.targetForPath("/r/a", { open: false })).toEqual(a);
      expect(await store.targetForPath("/r/never-opened", { open: false })).toBeNull();
      expect(get(store).openTabs.map((tab) => tab.path)).toEqual(["/r/a", "/r/b"]);
    });

    it("a merge-teardown armed on a tab that was closed and reopened at the same path runs there; one whose tab stayed closed is refused", async () => {
      // The rule: a target names a repository by its path (the tab id is the path's identity),
      // not a session instance. A same-path reopen is the same repository, so the run is not refused;
      // a repository whose tab is closed is, and nothing is sent.
      const sent: string[] = [];
      const { store } = makeStore(makeInvoke({ cmd_worktree_merge_teardown: async (cmd) => { sent.push(cmd); return { policy: null, output: { merged: true } } as never; } }));
      await store.openRepo("/r/a");
      const a = store.captureTarget()!;
      await store.openRepo("/r/b");
      await store.closeTab(a.tabId);
      const merge = { worktreePath: "/w", targetBranch: null, squash: false, expectedTip: "abc" };
      expect(await store.worktreeMergeTeardown(merge, a, true)).toMatchObject({ ok: false, refused: true });
      await store.openRepo("/r/a", { activate: false });
      expect(await store.worktreeMergeTeardown(merge, a, true)).toMatchObject({ ok: true });
      expect(sent).toEqual(["cmd_worktree_merge_teardown"]);
    });
  });

  it("an already-existing file comes back on cause and is not filed as the session's error", async () => {
    const refusal = { code: "already_exists", message: "'a.ts' already exists", path: "a.ts" };
    const { store } = makeStore(makeInvoke({ cmd_create_file: async () => { throw refusal; } }));
    await store.openRepo("/r/a");
    const outcome = await store.createFile("a.ts", store.captureTarget());
    expect(outcome).toMatchObject({ ok: false, cause: refusal, surfaced: false });
    expect(get(store).error).toBeNull();
  });

  it("an already_exists for a different path than the one created is not expected: it is filed", async () => {
    const refusal = { code: "already_exists", message: "'other.ts' already exists", path: "other.ts" };
    const { store } = makeStore(makeInvoke({ cmd_create_file: async () => { throw refusal; } }));
    await store.openRepo("/r/a");
    const outcome = await store.createFile("a.ts", store.captureTarget());
    expect(outcome.ok).toBe(false);
    expect(get(store).errorNotice?.message).toContain("other.ts");
    expect(get(store).error).toBeNull();
  });

  it("a refused or changed_on_disk create is filed, not treated as the name prompt's retry", async () => {
    for (const refusal of [
      { code: "refused", message: "outside the repository" },
      { code: "changed_on_disk", message: "changed", path: "a.ts", expected: "x", actual: "y" },
    ]) {
      const { store } = makeStore(makeInvoke({ cmd_create_file: async () => { throw refusal; } }));
      await store.openRepo("/r/a");
      await store.createFile("a.ts", store.captureTarget());
      expect(get(store).errorNotice?.message, refusal.code).toContain(refusal.message);
      expect(get(store).error, refusal.code).toBeNull();
    }
  });

  it("an exception thrown synchronously by the wrapped call, and a failed delete, release the quit guard", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_delete_path: () => { throw new Error("sync boom"); },
      cmd_move_path: async () => { throw new Error("async boom"); },
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget();
    expect(await store.deletePath("x", a)).toMatchObject({ ok: false });
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
    expect(await store.movePath("x", "y", a)).toMatchObject({ ok: false });
    expect(gitActionCount(get(store.mutationActivity))).toBe(0);
    // A later mutation on the same repository is not stranded behind the failed one.
    expect(await store.deletePath("z", a)).toMatchObject({ ok: false });
  });

  it("fetch, pull and push with no target pin the repository in front when they are CALLED, not when they finish", async () => {
    for (const run of [
      (s: ReturnType<typeof makeStore>["store"]) => s.fetch(),
      (s: ReturnType<typeof makeStore>["store"]) => s.pull(),
      (s: ReturnType<typeof makeStore>["store"]) => s.push(),
      (s: ReturnType<typeof makeStore>["store"]) => s.stashSave(),
    ]) {
      const hold = deferred<unknown>();
      const paths: unknown[] = [];
      const gate = async (_c: string, args?: Record<string, unknown>) => {
        paths.push(args?.repoPath);
        return hold.promise as never;
      };
      const { store } = makeStore(makeInvoke({ cmd_fetch: gate, cmd_pull: gate, cmd_push: gate, cmd_stash_save: gate }));
      await store.openRepo("/r/a");
      const pending = run(store);
      await store.openRepo("/r/b");
      hold.resolve(guarded(null));
      await pending;
      expect(paths).toEqual(["/r/a"]);
    }
  });

  it("any other create failure is filed as an error", async () => {
    const { store } = makeStore(makeInvoke({ cmd_create_file: async () => { throw new Error("disk full"); } }));
    await store.openRepo("/r/a");
    const outcome = await store.createFile("a.ts", store.captureTarget());
    expect(outcome.ok).toBe(false);
    expect(get(store).errorNotice?.message).toContain("disk full");
    expect(get(store).error).toBeNull();
  });

  it("deadbranch clean and restore send what the dialog had and unwrap the guarded result", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_deadbranch_clean: record("cmd_deadbranch_clean", { deleted: ["a"], failed: [], backup_path: null, message: "ok" }),
      cmd_deadbranch_restore: record("cmd_deadbranch_restore", { restored: ["a"], failed: [], message: "ok" }),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    const cleaned = await store.deadbranchClean(["a"], true, false, a);
    expect(cleaned.output?.deleted).toEqual(["a"]);
    const restored = await store.deadbranchRestore("/b/1.json", a);
    expect(restored.output?.restored).toEqual(["a"]);
    expect(sent).toEqual([
      { cmd: "cmd_deadbranch_clean", args: { repoPath: "/r/a", branches: ["a"], force: true, createBackup: false } },
      { cmd: "cmd_deadbranch_restore", args: { repoPath: "/r/a", backupPath: "/b/1.json", branches: null } },
    ]);
  });

  it("a failed deadbranch clean is not an empty success", async () => {
    const { store } = makeStore(makeInvoke({ cmd_deadbranch_clean: async () => { throw new Error("guard refused"); } }));
    await store.openRepo("/r/a");
    const outcome = await store.deadbranchClean(["a"], false, true, store.captureTarget());
    expect(outcome).toMatchObject({ ok: false, error: expect.stringContaining("guard refused") });
    expect(outcome.output).toBeUndefined();
  });

  it("a restore after the tab closed is refused in the repository left behind and runs nothing", async () => {
    const { store } = makeStore(makeInvoke({ cmd_deadbranch_restore: record("cmd_deadbranch_restore") }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    await store.closeTab(a.tabId);
    const outcome = await store.deadbranchRestore("/b/1.json", a);
    expect(outcome).toMatchObject({ ok: false, refused: true });
    expect(sent).toEqual([]);
  });

  it("targetIsActive is true only for the tab in front", async () => {
    const { store } = makeStore();
    expect(store.targetIsActive(null)).toBe(false);
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    expect(store.targetIsActive(a)).toBe(true);
    await store.openRepo("/r/b");
    expect(store.targetIsActive(a)).toBe(false);
    expect(store.targetIsActive(store.captureTarget())).toBe(true);
    await store.closeTab(a.tabId);
    expect(store.targetIsActive(a)).toBe(false);
  });

  it("the palette's commands run in the target's repository after another tab became active, or are refused", async () => {
    const { store } = makeStore(makeInvoke({
      cmd_fetch: record("cmd_fetch"),
      cmd_pull: record("cmd_pull"),
      cmd_push: record("cmd_push"),
      cmd_stash_save: record("cmd_stash_save"),
    }));
    await store.openRepo("/r/a");
    const a = store.captureTarget()!;
    await store.openRepo("/r/b");
    await store.fetch(undefined, a);
    await store.pull(undefined, undefined, undefined, a);
    await store.push(undefined, undefined, false, a);
    await store.stashSave(undefined, undefined, a);
    expect(sent.map((s) => s.args.repoPath)).toEqual(["/r/a", "/r/a", "/r/a", "/r/a"]);
    await store.closeTab(a.tabId);
    sent.length = 0;
    for (const outcome of [
      await store.fetch(undefined, a),
      await store.push(undefined, undefined, false, a),
      await store.stashPop(a),
    ]) {
      expect(outcome).toMatchObject({ ok: false, refused: true });
    }
    expect(sent).toEqual([]);
  });

  it("forwards FetchOptions to cmd_fetch when provided and omits them on default fetch", async () => {
    const calls: Array<Record<string, unknown> | undefined> = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_fetch: async (_cmd, args) => {
          calls.push(args);
          return { policy: null, output: "" } as never;
        },
      }),
    );
    await store.openRepo("/r/fetch-opts");

    // Default one-click fetch sends no options property.
    await store.fetch();
    expect(calls[0]).toEqual({ repoPath: "/r/fetch-opts", remote: undefined });
    expect("options" in (calls[0] ?? {})).toBe(false);

    // Explicit options are forwarded intact alongside the selected remote.
    const opts = {
      prune: true,
      tags: true,
      prune_tags: true,
      deepen: 10,
      unshallow: false,
    };
    await store.fetch("upstream", undefined, opts);
    expect(calls[1]).toEqual({
      repoPath: "/r/fetch-opts",
      remote: "upstream",
      options: opts,
    });

    // Unshallow with all remotes (remote = undefined) forwards options cleanly.
    const unshallowOpts = {
      prune: false,
      tags: false,
      prune_tags: false,
      deepen: null,
      unshallow: true,
    };
    await store.fetch(undefined, undefined, unshallowOpts);
    expect(calls[2]).toEqual({
      repoPath: "/r/fetch-opts",
      remote: undefined,
      options: unshallowOpts,
    });
  });

  it("reads the tags a pruning fetch would delete, and rejects an unreadable list", async () => {
    let answer: unknown = { remote: "origin", tags: ["mine"], total: 1, token: "t" };
    const calls: unknown[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_fetch_prune_tags_preview: async (_cmd, args) => {
          calls.push(args);
          return answer as never;
        },
      }),
    );
    await store.openRepo("/r/prune-tags");
    expect(await store.pruneTagsPreview("origin")).toEqual(answer);
    expect(calls).toEqual([{ repoPath: "/r/prune-tags", remote: "origin" }]);
    answer = null;
    await expect(store.pruneTagsPreview("origin")).rejects.toThrow("not readable");
  });
});

describe("repositoryTrustRefused reads the kind, never the wording", () => {
  const text = "REPOSITORY_TRUST_REQUIRED: Open /r in GitPulse and trust it";

  it("is true for the kind, however the message is worded or wrapped", () => {
    expect(repositoryTrustRefused(new IpcError("repository_trust_required", text))).toBe(true);
    expect(repositoryTrustRefused(new IpcError("repository_trust_required", `couldn't open: ${text}`))).toBe(true);
    expect(repositoryTrustRefused(new IpcError("repository_trust_required", "reworded"))).toBe(true);
  });

  it("is false for the same words without the kind", () => {
    expect(repositoryTrustRefused(text)).toBe(false);
    expect(repositoryTrustRefused(new Error(text))).toBe(false);
    expect(repositoryTrustRefused(new IpcError("unclassified", text))).toBe(false);
    expect(repositoryTrustRefused(undefined)).toBe(false);
  });
});

describe("a push the secret scan refused", () => {
  afterEach(() => toastStore.clear());

  it("a push the person confirmed carries the destination they agreed to", async () => {
    const pushes: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async (_cmd, args) => {
          pushes.push({ ...(args ?? {}) });
          return { policy: null, output: "pushed" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const to = { remote: "company", url: "https://github.com/acme/app.git" };
    expect((await store.push(to.remote, "feat/x", false, store.captureTarget(), to)).ok).toBe(true);
    expect(pushes).toEqual([{ repoPath: "/r/a", remote: "company", branch: "feat/x", force: false, confirmed: to }]);
  });

  it("offers Push anyway, which alone sends the override, to the repository that was refused", async () => {
    const pushes: Record<string, unknown>[] = [];
    const detail = {
      gate: "push",
      hits: [{ rule: "aws access key id", path: "0123456789ab:k.env", line: 1 }],
      hits_total: 1,
      skipped: [],
      skipped_total: 0,
      failure: null,
    };
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async (_cmd, args) => {
          pushes.push({ ...(args ?? {}) });
          if (!args?.shownFindings) {
            throw new IpcError(
              "secret_scan_blocked",
              "Push blocked by the secret scan. Nothing was pushed.\n1 added line looks like a credential:\n  aws access key id at 0123456789ab:k.env:1",
              detail,
            );
          }
          return { policy: null, output: "pushed" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.push();
    expect(outcome.ok).toBe(false);
    expect(outcome.surfaced).toBe(true);
    expect(pushes).toEqual([{ repoPath: "/r/a", remote: undefined, branch: undefined, force: false }]);
    const toast = get(toastStore).find((t) => t.action?.label === "Push anyway");
    expect(toast?.kind).toBe("error");
    expect(toast?.duration, "the findings stay until the person dismisses them").toBe(0);
    expect(toast?.message).toContain("0123456789ab:k.env:1");
    // The person moves to another repository before pressing the button.
    await store.openRepo("/r/b");
    expect(await toast!.action!.onClick()).toBe(true);
    expect(pushes[1]).toEqual({ repoPath: "/r/a", remote: undefined, branch: undefined, force: false, shownFindings: detail });
    expect(pushes).toHaveLength(2);
  });

  it("offers the same for a pushed tag, to the same remote and repository", async () => {
    const pushes: Record<string, unknown>[] = [];
    const detail = { gate: "push", hits_total: 1 };
    const { store } = makeStore(
      makeInvoke({
        cmd_push_tag: async (_cmd, args) => {
          pushes.push({ ...(args ?? {}) });
          if (!args?.shownFindings) throw new IpcError("secret_scan_blocked", "Push blocked by the secret scan.", detail);
          return { policy: null, output: "pushed" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.pushTag("origin", "v1");
    expect(outcome).toMatchObject({ ok: false, surfaced: true });
    expect(pushes).toEqual([{ repoPath: "/r/a", remote: "origin", tagName: "v1" }]);
    const toast = get(toastStore).find((t) => t.action?.label === "Push anyway");
    await store.openRepo("/r/b");
    expect(await toast!.action!.onClick()).toBe(true);
    expect(pushes[1]).toEqual({ repoPath: "/r/a", remote: "origin", tagName: "v1", shownFindings: detail });
  });

  it("offers the override again when the scan finds what the first refusal did not show", async () => {
    const found = [{ hits_total: 1 }, { hits_total: 2 }];
    const shown: unknown[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async (_cmd, args) => {
          shown.push(args?.shownFindings);
          const detail = found[shown.length - 1];
          if (detail) throw new IpcError("secret_scan_blocked", `Push blocked: ${detail.hits_total}`, detail);
          return { policy: null, output: "pushed" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.push();
    const offers = () => get(toastStore).filter((t) => t.action?.label === "Push anyway");
    const [first] = offers();
    // The first toast is done (it is dismissed); a second carries the new findings.
    expect(await first.action!.onClick()).toBe(true);
    expect(offers()).toHaveLength(2);
    expect(offers()[1].message).toContain("Push blocked: 2");
    expect(await offers()[1].action!.onClick()).toBe(true);
    expect(shown).toEqual([undefined, found[0], found[1]]);
  });

  it("raises no override for any other failure", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async () => {
          throw new IpcError("unclassified", "rejected: non-fast-forward");
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.push();
    expect(outcome.ok).toBe(false);
    expect(get(toastStore).some((t) => t.action?.label === "Push anyway")).toBe(false);
  });

  it("takes no override from a caller", () => {
    const source = readFileSync(new URL("../repoStore.ts", import.meta.url), "utf8");
    const push = source.slice(source.indexOf("    push: async ("), source.indexOf("    reportIssue: async ("));
    const signature = push.slice(0, push.indexOf("=> {"));
    expect(signature).not.toContain("shown");
    // `run(seen, …)` is the override; it is reached only through the toast's button.
    expect(push.match(/run\(seen/g)).toHaveLength(1);
    expect(push).toContain("(seen) => run(seen, refused))");
    expect(push).toContain("return run(null, target);");
    const offer = source.slice(source.indexOf("function offerPushPastSecretScan"), source.indexOf("function repoFacts"));
    expect(offer).toContain('label: "Push anyway"');
    expect(offer).toContain("await again(shown)");
  });
});

describe("repoStore.push options", () => {
  afterEach(() => toastStore.clear());

  it("omits options on default push and forwards follow_tags and atomic when provided", async () => {
    const calls: Record<string, unknown>[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async (_cmd, args) => {
          calls.push({ ...(args ?? {}) });
          return { policy: null, output: "" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.push();
    await store.push(undefined, undefined, false, undefined, undefined, { follow_tags: true, atomic: true });
    await store.push("origin", "main", true, undefined, undefined, { follow_tags: true, atomic: false });
    expect(calls).toEqual([
      { repoPath: "/r/a", remote: undefined, branch: undefined, force: false },
      {
        repoPath: "/r/a",
        remote: undefined,
        branch: undefined,
        force: false,
        options: { follow_tags: true, atomic: true },
      },
      {
        repoPath: "/r/a",
        remote: "origin",
        branch: "main",
        force: true,
        options: { follow_tags: true, atomic: false },
      },
    ]);
    expect("options" in calls[0]).toBe(false);
  });

  it("preserves push options on the secret-scan override retry", async () => {
    const calls: Record<string, unknown>[] = [];
    const detail = { gate: "push", hits_total: 1 };
    const { store } = makeStore(
      makeInvoke({
        cmd_push: async (_cmd, args) => {
          calls.push({ ...(args ?? {}) });
          if (!args?.shownFindings) {
            throw new IpcError("secret_scan_blocked", "Push blocked by the secret scan.", detail);
          }
          return { policy: null, output: "pushed" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    const outcome = await store.push(undefined, undefined, false, undefined, undefined, {
      follow_tags: true,
      atomic: true,
    });
    expect(outcome).toMatchObject({ ok: false, surfaced: true });
    const toast = get(toastStore).find((t) => t.action?.label === "Push anyway");
    expect(toast).toBeDefined();
    expect(await toast!.action!.onClick()).toBe(true);
    expect(calls).toEqual([
      {
        repoPath: "/r/a",
        remote: undefined,
        branch: undefined,
        force: false,
        options: { follow_tags: true, atomic: true },
      },
      {
        repoPath: "/r/a",
        remote: undefined,
        branch: undefined,
        force: false,
        options: { follow_tags: true, atomic: true },
        shownFindings: detail,
      },
    ]);
  });
});

describe("repoStore.pull options", () => {
  afterEach(() => toastStore.clear());

  it("sends only the flags that were asked for", async () => {
    const calls: unknown[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_pull: async (_cmd, args) => {
          calls.push(args);
          return { policy: null, output: "" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");
    await store.pull();
    await store.pull(undefined, undefined, undefined, undefined, { ffOnly: true });
    await store.pull(undefined, undefined, true, undefined, { autostash: true });
    expect(calls).toEqual([
      { repoPath: "/r/a" },
      { repoPath: "/r/a", ffOnly: true },
      { repoPath: "/r/a", rebase: true, autostash: true },
    ]);
  });

  it("says so when the changes an autostash set aside did not go back", async () => {
    let output = "Fast-forward\n";
    const { store } = makeStore(makeInvoke({ cmd_pull: async () => ({ policy: null, output }) as never }));
    await store.openRepo("/r/a");
    const pull = () => store.pull(undefined, undefined, undefined, undefined, { autostash: true });
    expect((await pull()).ok).toBe(true);
    expect(get(toastStore)).toEqual([]);

    output += AUTOSTASH_KEPT;
    expect((await pull()).ok).toBe(true);
    expect(get(toastStore).map((t) => [t.kind, t.message])).toEqual([["warning", AUTOSTASH_KEPT]]);
  });
});

describe("a fetch, pull or push the person stopped", () => {
  afterEach(() => toastStore.clear());

  const STOPPED =
    "Your uncommitted changes were not put back.\n\ngit pull was cancelled while running its post-merge hook.";

  it.each([
    ["Fetch", "cmd_fetch", (s: ReturnType<typeof makeStore>["store"]) => s.fetch()],
    ["Pull", "cmd_pull", (s: ReturnType<typeof makeStore>["store"]) => s.pull()],
    ["Push", "cmd_push", (s: ReturnType<typeof makeStore>["store"]) => s.push()],
  ])("shows what the backend said about a stopped %s, and files no error", async (_what, cmd, act) => {
    const { store } = makeStore(
      makeInvoke({
        [cmd]: async () => {
          throw new IpcError("remote_cancelled", STOPPED);
        },
      }),
    );
    await store.openRepo("/r/a");
    expect(await act(store)).toMatchObject({ ok: false, surfaced: true });
    expect(get(store).error).toBeNull();
    expect(get(toastStore).map((t) => [t.kind, t.message, t.duration])).toEqual([["info", STOPPED, 0]]);
  });

  it.each([
    ["fetch", "cmd_fetch"],
    ["pull", "cmd_pull"],
  ] as const)("a stopped %s in a sweep is skipped with the backend's reason", async (kind, cmd) => {
    const { store } = makeStore(
      makeInvoke({
        [cmd]: async () => {
          throw new IpcError("remote_cancelled", STOPPED);
        },
      }),
    );
    await store.openRepo("/r/a");
    const report = await store.runAcrossOpenRepos(kind);
    expect(report).toMatchObject({ succeeded: 0, failed: 0, skipped: 1 });
    expect(report.results[0]).toMatchObject({ status: "skipped", reason: STOPPED });
    expect(get(store).error).toBeNull();
  });

  it("still files any other failure as an error", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_fetch: async () => {
          throw new IpcError("unclassified", "git fetch was cancelled.");
        },
      }),
    );
    await store.openRepo("/r/a");
    expect((await store.fetch()).ok).toBe(false);
    expect(get(store).errorNotice?.message).toBe("git fetch was cancelled.");
    expect(get(store).error).toBeNull();
    expect(get(toastStore)).toEqual([]);
  });

  it("asks for remote commands only, so a commit's hook keeps running", async () => {
    const calls: unknown[] = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_cancel_git_hooks: async (_cmd, args) => {
          calls.push(args);
          return 1 as never;
        },
      }),
    );
    expect(await store.cancelRemote()).toBe(0);
    await store.openRepo("/r/a");
    expect(await store.cancelRemote()).toBe(1);
    await store.cancelHooks();
    expect(calls).toEqual([{ repoPath: "/r/a", remote: true }, { repoPath: "/r/a" }]);
  });
});

describe("repository config and local exclude store actions", () => {
  it("lists scoped config entries, writes and unsets local keys without refreshing status, and refreshes status after writing exclude", async () => {
    const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_list_repo_config: async (cmd, args) => {
          calls.push({ cmd, args });
          return [
            { key: "user.name", value: "Ada", scope: "local" },
            { key: "pull.rebase", value: "true", scope: "global" },
          ] as never;
        },
        cmd_set_repo_config: async (cmd, args) => {
          calls.push({ cmd, args });
          return { policy: null, output: null } as never;
        },
        cmd_unset_repo_config: async (cmd, args) => {
          calls.push({ cmd, args });
          return { policy: null, output: null } as never;
        },
        cmd_read_git_exclude: async (cmd, args) => {
          calls.push({ cmd, args });
          return "*.tmp\n" as never;
        },
        cmd_write_git_exclude: async (cmd, args) => {
          calls.push({ cmd, args });
          return null as never;
        },
        cmd_get_status: async (cmd, args) => {
          calls.push({ cmd, args });
          return [] as never;
        },
      }),
    );

    await store.openRepo("/r/cfg");
    calls.length = 0;

    const entries = await store.listRepoConfig();
    expect(entries).toEqual([
      { key: "user.name", value: "Ada", scope: "local" },
      { key: "pull.rebase", value: "true", scope: "global" },
    ]);

    const setRes = await store.setRepoConfig("pull.rebase", "true");
    expect(setRes.ok).toBe(true);
    const unsetRes = await store.unsetRepoConfig("pull.rebase");
    expect(unsetRes.ok).toBe(true);
    expect(calls.some((c) => c.cmd === "cmd_get_status")).toBe(false);

    const excludeText = await store.readGitExclude();
    expect(excludeText).toBe("*.tmp\n");

    const writeRes = await store.writeGitExclude("*.tmp\n.env.local\n");
    expect(writeRes.ok).toBe(true);
    expect(calls.some((c) => c.cmd === "cmd_write_git_exclude")).toBe(true);
    expect(calls.some((c) => c.cmd === "cmd_get_status")).toBe(true);
  });
});

describe("repoStore.cherryPick recordOrigin and batch replay forwarding", () => {
  it("names a merge commit's parent only when one was chosen", async () => {
    const calls: Array<Record<string, unknown> | undefined> = [];
    const record = async (_cmd: string, args?: Record<string, unknown>) => {
      calls.push(args);
      return { policy: null, output: "" } as never;
    };
    const { store } = makeStore(makeInvoke({ cmd_cherry_pick: record, cmd_revert: record }));
    await store.openRepo("/r/a");

    await store.cherryPick(["aaa1111"], false, true, 1);
    await store.revertCommits(["aaa1111"], false, 2);
    await store.revertCommits(["aaa1111"]);

    const base = { repoPath: "/r/a", commits: ["aaa1111"], noCommit: false };
    expect(calls).toEqual([
      { ...base, recordOrigin: true, mainline: 1 },
      { ...base, mainline: 2 },
      base,
    ]);
  });

  it("forwards recordOrigin=false by default and recordOrigin=true with multi-commit arrays to cmd_cherry_pick", async () => {
    const calls: Array<Record<string, unknown> | undefined> = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_cherry_pick: async (_cmd, args) => {
          calls.push(args);
          return { policy: null, output: "" } as never;
        },
      }),
    );
    await store.openRepo("/r/a");

    await store.cherryPick(["aaa1111"]);
    await store.cherryPick(["aaa1111", "bbb2222", "ccc3333"], false, true);

    expect(calls).toEqual([
      {
        repoPath: "/r/a",
        commits: ["aaa1111"],
        noCommit: false,
        recordOrigin: false,
      },
      {
        repoPath: "/r/a",
        commits: ["aaa1111", "bbb2222", "ccc3333"],
        noCommit: false,
        recordOrigin: true,
      },
    ]);
  });
});

describe("repoStore index flag controls (assume-unchanged / skip-worktree)", () => {
  it("listIndexFlaggedFiles invokes cmd_list_index_flagged_files and updates store.flaggedFiles", async () => {
    const flagged = [
      { path: "config.local.json", assume_unchanged: true, skip_worktree: false },
      { path: "env.dev", assume_unchanged: false, skip_worktree: true },
    ];
    const calls: Array<Record<string, unknown> | undefined> = [];
    const { store } = makeStore(
      makeInvoke({
        cmd_list_index_flagged_files: async (_cmd, args) => {
          calls.push(args);
          return flagged as never;
        },
      }),
    );
    await store.openRepo("/r/flags");

    const listed = await store.listIndexFlaggedFiles();
    expect(listed).toEqual(flagged);
    expect(calls).toEqual([{ repoPath: "/r/flags" }]);
    expect(get(store.flaggedFiles)).toEqual(flagged);
  });

  it("setIndexFlag invokes cmd_set_index_flag and refreshes both working-tree status and flaggedFiles", async () => {
    let statusReads = 0;
    let flagReads = 0;
    let currentFlags = [{ path: "local.env", assume_unchanged: true, skip_worktree: false }];
    const setCalls: Array<Record<string, unknown> | undefined> = [];

    const { store } = makeStore(
      makeInvoke({
        cmd_get_status: async () => {
          statusReads += 1;
          return (
            currentFlags.length === 0
              ? [
                  {
                    path: "local.env",
                    status_code: " M",
                    is_staged: false,
                    is_conflicted: false,
                    additions: 1,
                    deletions: 0,
                  },
                ]
              : []
          ) as never;
        },
        cmd_list_index_flagged_files: async () => {
          flagReads += 1;
          return currentFlags as never;
        },
        cmd_set_index_flag: async (_cmd, args) => {
          setCalls.push(args);
          if (args?.action === "no-assume-unchanged") {
            currentFlags = [];
          }
          return { policy: null, output: 1 } as never;
        },
      }),
    );

    await store.openRepo("/r/flags");
    await store.listIndexFlaggedFiles();
    const statusReadsBefore = statusReads;
    const flagReadsBefore = flagReads;

    const outcome = await store.setIndexFlag(["local.env"], "no-assume-unchanged");
    expect(outcome.ok).toBe(true);
    expect(outcome.output).toBe(1);
    expect(setCalls).toEqual([
      {
        repoPath: "/r/flags",
        filePaths: ["local.env"],
        action: "no-assume-unchanged",
      },
    ]);
    expect(statusReads).toBeGreaterThan(statusReadsBefore);
    expect(flagReads).toBeGreaterThan(flagReadsBefore);
    expect(get(store.flaggedFiles)).toEqual([]);
    expect(get(store.statuses).map((s) => s.path)).toEqual(["local.env"]);
  });

  it("setIndexFlag surfaces a Git error once and leaves the repository usable", async () => {
    const { store } = makeStore(
      makeInvoke({
        cmd_list_index_flagged_files: async () => [] as never,
        cmd_set_index_flag: async () => {
          throw new Error("fatal: Unable to mark file untracked.txt");
        },
      }),
    );
    await store.openRepo("/r/flags");
    const notices: string[] = [];
    let lastId: unknown = null;
    const stop = store.subscribe(({ errorNotice }) => {
      if (!errorNotice || errorNotice.id === lastId) return;
      lastId = errorNotice.id;
      notices.push(errorNotice.message);
    });

    const outcome = await store.setIndexFlag(["untracked.txt"], "assume-unchanged");
    expect(outcome.ok).toBe(false);
    expect(outcome.error).toContain("Unable to mark file untracked.txt");
    expect(outcome.surfaced).toBe(true);
    expect(notices).toEqual([expect.stringContaining("Unable to mark file untracked.txt")]);
    stop();
    // It would stay until the next refresh and disable what reads it.
    expect(get(store).error).toBeNull();
  });
});

