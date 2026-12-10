/**
 * Reactive frontend coordinator for two-way GitHub issue synchronization and
 * the durable outbox.
 *
 * Wraps `githubSync.ts` so every surface (TaskBoard toolbar badge, Sync &
 * Outbox drawer, TaskEditor detail panel, and issue filing) shares one cache
 * of `IssueSyncLink` and `OutboxEntry` records, refreshes on
 * `subscribeWorkbenchChanges`, and polls linked issues on a bounded cadence
 * strictly while the window is on screen (`liveOnScreen`).
 */

import { get, writable, type Readable } from "svelte/store";
import { createListenerTracker } from "../dom/listenerTracker";
import { isTauri } from "../platform";
import { bindForegroundChanges } from "../runtime/foreground";
import { explainError, newID, subscribeWorkbenchChanges, WorkbenchError } from "./client";
import {
  acceptGitHubProposal,
  cancelOutboxEntry,
  deliverOutboxEntry,
  dismissGitHubProposal,
  enqueueOutboxWrite,
  linkGitHubIssue,
  listGitHubIssueSync,
  listOutboxEntries,
  pollGitHubIssue,
  previewOutboxWrite,
  type IssueSnapshot,
  type IssueSyncLink,
  type OutboxEntry,
  type OutboxOp,
  type OutboxPreview,
  type SyncField,
} from "./githubSync";
import { createLiveLoader, createLiveReturn, liveOnScreen } from "./liveLoader";

export const DEFAULT_POLL_INTERVAL_MS = 60_000;
export const DEFAULT_POLL_CONCURRENCY = 2;
export const MAX_POLL_CONCURRENCY = 4;
const LIST_PAGE_LIMIT = 100;
const LIST_MAX_PAGES = 10;

export interface GitHubSyncState {
  links: IssueSyncLink[];
  pendingLinks: IssueSyncLink[];
  outbox: OutboxEntry[];
  loading: boolean;
  polling: boolean;
  error: string | null;
  lastRefreshedAt: number | null;
  lastPolledAt: number | null;
  busyIds: Record<string, boolean>;
}

export interface GitHubSyncStartOptions {
  /** Resolves a local checkout path for a linked issue, or null if none is known. */
  resolveRepoPath: (link: IssueSyncLink) => string | null;
  /** Periodic foreground poll cadence in ms (default 60s). */
  pollIntervalMs?: number;
  /** Max concurrent `github_sync.poll` calls (clamped to 1..4, default 2). */
  maxPollConcurrency?: number;
}

export interface GitHubSyncStoreDeps {
  listLinks?: typeof listGitHubIssueSync;
  listOutbox?: typeof listOutboxEntries;
  pollIssue?: typeof pollGitHubIssue;
  acceptProposal?: typeof acceptGitHubProposal;
  dismissProposal?: typeof dismissGitHubProposal;
  linkIssue?: typeof linkGitHubIssue;
  previewOutbox?: typeof previewOutboxWrite;
  enqueueOutbox?: typeof enqueueOutboxWrite;
  deliverOutbox?: typeof deliverOutboxEntry;
  cancelOutbox?: typeof cancelOutboxEntry;
  subscribeChanges?: typeof subscribeWorkbenchChanges;
  isTauriEnv?: typeof isTauri;
  isOnScreen?: typeof liveOnScreen;
  bindForeground?: typeof bindForegroundChanges;
}

const INITIAL_STATE: GitHubSyncState = {
  links: [],
  pendingLinks: [],
  outbox: [],
  loading: false,
  polling: false,
  error: null,
  lastRefreshedAt: null,
  lastPolledAt: null,
  busyIds: {},
};

/** Active outbox entries that still need delivery, reconciliation, or resolution. */
export function activeOutboxEntries(entries: readonly OutboxEntry[]): OutboxEntry[] {
  return entries.filter((entry) => entry.state !== "delivered" && entry.state !== "cancelled");
}

/** Outbox entries requiring explicit user attention (`outcome_unknown`, `conflict`, `failed`). */
export function attentionOutboxEntries(entries: readonly OutboxEntry[]): OutboxEntry[] {
  return entries.filter(
    (entry) =>
      entry.state === "outcome_unknown" ||
      entry.state === "conflict" ||
      entry.state === "failed",
  );
}

/** Number of startup-swept / interrupted `outcome_unknown` outbox entries. */
export function startupSweptOutboxCount(entries: readonly OutboxEntry[]): number {
  return entries.filter((entry) => entry.state === "outcome_unknown").length;
}

/** Total badge count for the TaskBoard Sync & Outbox toolbar button. */
export function syncAttentionCount(
  state: Pick<GitHubSyncState, "pendingLinks" | "outbox">,
): number {
  return state.pendingLinks.length + activeOutboxEntries(state.outbox).length;
}

function upsertById<T extends { id: string }>(items: readonly T[], updated: T): T[] {
  const index = items.findIndex((item) => item.id === updated.id);
  if (index === -1) return [updated, ...items];
  const next = [...items];
  next[index] = updated;
  return next;
}

function upsertPendingLink(items: readonly IssueSyncLink[], updated: IssueSyncLink): IssueSyncLink[] {
  const without = items.filter((item) => item.id !== updated.id);
  return updated.pending_proposal ? [updated, ...without] : without;
}

async function mapBounded<T>(
  items: readonly T[],
  limit: number,
  shouldContinue: () => boolean,
  worker: (item: T) => Promise<void>,
): Promise<void> {
  if (items.length === 0) return;
  let nextIndex = 0;
  const count = Math.min(Math.max(1, limit), items.length);
  await Promise.all(
    Array.from({ length: count }, async () => {
      while (nextIndex < items.length && shouldContinue()) {
        const index = nextIndex;
        nextIndex += 1;
        await worker(items[index]);
      }
    }),
  );
}

export interface GitHubSyncStore extends Readable<GitHubSyncState> {
  start(options: GitHubSyncStartOptions): () => void;
  stop(): void;
  refresh(): Promise<void>;
  pollAll(): Promise<void>;
  pollLink(linkId: string, repoPath: string): Promise<IssueSyncLink>;
  acceptProposal(link: IssueSyncLink, fields?: readonly SyncField[]): Promise<IssueSyncLink>;
  dismissProposal(link: IssueSyncLink): Promise<IssueSyncLink>;
  setOutboundOptIn(link: IssueSyncLink, enabled: boolean): Promise<IssueSyncLink>;
  previewOutbound(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    fields?: readonly SyncField[];
    remote?: IssueSnapshot;
  }): Promise<OutboxPreview>;
  enqueueAndDeliver(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    repo_path: string;
    fields?: readonly SyncField[];
    outbound_opt_in: boolean;
    confirmed: boolean;
    confirm_payload_digest: string;
    idempotency_key: string;
    max_attempts?: number;
  }): Promise<OutboxEntry>;
  deliverEntry(entryId: string, repoPath: string): Promise<OutboxEntry>;
  cancelEntry(entry: OutboxEntry, reason?: string): Promise<OutboxEntry>;
  getLinkForTask(taskId: string): IssueSyncLink | null;
  getOutboxForTask(taskId: string): OutboxEntry[];
  reset(): void;
}

export function createGitHubSyncStore(deps: GitHubSyncStoreDeps = {}): GitHubSyncStore {
  const io = {
    listLinks: deps.listLinks ?? listGitHubIssueSync,
    listOutbox: deps.listOutbox ?? listOutboxEntries,
    pollIssue: deps.pollIssue ?? pollGitHubIssue,
    acceptProposal: deps.acceptProposal ?? acceptGitHubProposal,
    dismissProposal: deps.dismissProposal ?? dismissGitHubProposal,
    linkIssue: deps.linkIssue ?? linkGitHubIssue,
    previewOutbox: deps.previewOutbox ?? previewOutboxWrite,
    enqueueOutbox: deps.enqueueOutbox ?? enqueueOutboxWrite,
    deliverOutbox: deps.deliverOutbox ?? deliverOutboxEntry,
    cancelOutbox: deps.cancelOutbox ?? cancelOutboxEntry,
    subscribeChanges: deps.subscribeChanges ?? subscribeWorkbenchChanges,
    isTauriEnv: deps.isTauriEnv ?? isTauri,
    isOnScreen: deps.isOnScreen ?? liveOnScreen,
    bindForeground: deps.bindForeground ?? bindForegroundChanges,
  };

  const store = writable<GitHubSyncState>({ ...INITIAL_STATE });

  let started = false;
  let pollTimer: ReturnType<typeof setTimeout> | undefined;
  let pollIntervalMs = DEFAULT_POLL_INTERVAL_MS;
  let maxPollConcurrency = DEFAULT_POLL_CONCURRENCY;
  let resolveRepoPath: ((link: IssueSyncLink) => string | null) | null = null;
  let listeners: ReturnType<typeof createListenerTracker> | null = null;
  let refreshPromise: Promise<void> | null = null;
  let pollInFlight = false;

  const setBusy = (id: string, busy: boolean) => {
    store.update((s) => {
      const next = { ...s.busyIds };
      if (busy) next[id] = true;
      else delete next[id];
      return { ...s, busyIds: next };
    });
  };

  async function listAllLinks(onlyPending?: boolean): Promise<IssueSyncLink[]> {
    const all: IssueSyncLink[] = [];
    const seen = new Set<string>();
    let cursor: string | null = null;
    for (let page = 0; page < LIST_MAX_PAGES; page += 1) {
      const res = await io.listLinks({
        limit: LIST_PAGE_LIMIT,
        cursor,
        ...(onlyPending ? { only_pending: true } : {}),
      });
      for (const item of res.items) {
        if (!seen.has(item.id)) {
          seen.add(item.id);
          all.push(item);
        }
      }
      if (!res.has_more || !res.next_cursor || res.items.length === 0) break;
      cursor = res.next_cursor;
    }
    return all;
  }

  async function listAllOutbox(): Promise<OutboxEntry[]> {
    const all: OutboxEntry[] = [];
    const seen = new Set<string>();
    let cursor: string | null = null;
    for (let page = 0; page < LIST_MAX_PAGES; page += 1) {
      const res = await io.listOutbox({
        limit: LIST_PAGE_LIMIT,
        cursor,
      });
      for (const item of res.items) {
        if (!seen.has(item.id)) {
          seen.add(item.id);
          all.push(item);
        }
      }
      if (!res.has_more || !res.next_cursor || res.items.length === 0) break;
      cursor = res.next_cursor;
    }
    return all;
  }

  async function refresh(): Promise<void> {
    if (refreshPromise) return refreshPromise;
    store.update((s) => ({ ...s, loading: true }));
    refreshPromise = (async () => {
      try {
        const [links, pendingLinks, outbox] = await Promise.all([
          listAllLinks(false),
          listAllLinks(true),
          listAllOutbox(),
        ]);
        store.update((s) => ({
          ...s,
          links,
          pendingLinks,
          outbox,
          loading: false,
          error: null,
          lastRefreshedAt: Date.now(),
        }));
      } catch (cause) {
        store.update((s) => ({
          ...s,
          loading: false,
          error: explainError(cause),
        }));
      } finally {
        refreshPromise = null;
      }
    })();
    return refreshPromise;
  }

  const changeLoader = createLiveLoader({
    canRun: () => started && io.isOnScreen(),
    read: async () => {
      await refresh();
    },
    onError: (cause) => {
      store.update((s) => ({ ...s, error: explainError(cause) }));
    },
  });

  function clearPollTimer(): void {
    if (pollTimer !== undefined) {
      clearTimeout(pollTimer);
      pollTimer = undefined;
    }
  }

  function scheduleNextPoll(): void {
    clearPollTimer();
    if (!started || !io.isOnScreen()) return;
    pollTimer = setTimeout(() => {
      pollTimer = undefined;
      if (!started || !io.isOnScreen()) return;
      void pollAll().finally(() => {
        if (started && io.isOnScreen()) scheduleNextPoll();
      });
    }, pollIntervalMs);
  }

  async function pollLink(linkId: string, repoPath: string): Promise<IssueSyncLink> {
    setBusy(linkId, true);
    try {
      const updated = await io.pollIssue({
        id: linkId,
        repo_path: repoPath,
        request_id: newID(),
      });
      store.update((s) => ({
        ...s,
        links: upsertById(s.links, updated),
        pendingLinks: upsertPendingLink(s.pendingLinks, updated),
        error: null,
        lastPolledAt: Date.now(),
      }));
      return updated;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(linkId, false);
    }
  }

  async function pollAll(): Promise<void> {
    if (pollInFlight || !io.isOnScreen()) return;
    const resolver = resolveRepoPath;
    if (!resolver) return;

    const currentLinks = get(store).links;
    const targets: Array<{ link: IssueSyncLink; repoPath: string }> = [];
    for (const link of currentLinks) {
      const repoPath = resolver(link);
      if (repoPath) targets.push({ link, repoPath });
    }
    if (targets.length === 0) {
      store.update((s) => ({ ...s, lastPolledAt: Date.now() }));
      return;
    }

    pollInFlight = true;
    store.update((s) => ({ ...s, polling: true }));
    let firstError: string | null = null;
    try {
      await mapBounded(
        targets,
        maxPollConcurrency,
        () => started && io.isOnScreen(),
        async ({ link, repoPath }) => {
          try {
            const updated = await io.pollIssue({
              id: link.id,
              repo_path: repoPath,
              request_id: newID(),
            });
            store.update((s) => ({
              ...s,
              links: upsertById(s.links, updated),
              pendingLinks: upsertPendingLink(s.pendingLinks, updated),
            }));
          } catch (cause) {
            if (!firstError) firstError = explainError(cause);
          }
        },
      );
      store.update((s) => ({
        ...s,
        polling: false,
        lastPolledAt: Date.now(),
        ...(firstError ? { error: firstError } : { error: null }),
      }));
    } finally {
      pollInFlight = false;
      store.update((s) => (s.polling ? { ...s, polling: false } : s));
    }
  }

  async function acceptProposal(
    link: IssueSyncLink,
    fields?: readonly SyncField[],
  ): Promise<IssueSyncLink> {
    setBusy(link.id, true);
    try {
      const updated = await io.acceptProposal({
        id: link.id,
        expected_revision: link.revision,
        fields,
      });
      store.update((s) => ({
        ...s,
        links: upsertById(s.links, updated),
        pendingLinks: upsertPendingLink(s.pendingLinks, updated),
        error: null,
      }));
      return updated;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(link.id, false);
    }
  }

  async function dismissProposal(link: IssueSyncLink): Promise<IssueSyncLink> {
    setBusy(link.id, true);
    try {
      const updated = await io.dismissProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      store.update((s) => ({
        ...s,
        links: upsertById(s.links, updated),
        pendingLinks: upsertPendingLink(s.pendingLinks, updated),
        error: null,
      }));
      return updated;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(link.id, false);
    }
  }

  async function setOutboundOptIn(
    link: IssueSyncLink,
    enabled: boolean,
  ): Promise<IssueSyncLink> {
    setBusy(link.id, true);
    try {
      const updated = await io.linkIssue({
        id: link.id,
        expected_revision: link.revision,
        task_id: link.task_id,
        repo_slug: link.repo_slug,
        issue_number: link.issue_number,
        issue_url: link.issue_url ?? undefined,
        outbound_opt_in: enabled,
        last_seen: link.last_seen ?? undefined,
      });
      store.update((s) => ({
        ...s,
        links: upsertById(s.links, updated),
        pendingLinks: upsertPendingLink(s.pendingLinks, updated),
        error: null,
      }));
      return updated;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(link.id, false);
    }
  }

  async function previewOutbound(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    fields?: readonly SyncField[];
    remote?: IssueSnapshot;
  }): Promise<OutboxPreview> {
    return io.previewOutbox(input);
  }

  async function enqueueAndDeliver(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    repo_path: string;
    fields?: readonly SyncField[];
    outbound_opt_in: boolean;
    confirmed: boolean;
    confirm_payload_digest: string;
    idempotency_key: string;
    max_attempts?: number;
  }): Promise<OutboxEntry> {
    if (input.outbound_opt_in !== true) {
      throw new WorkbenchError(
        "outbound_disabled",
        "Outbound GitHub writes require explicit opt-in.",
      );
    }
    if (input.confirmed !== true || !input.confirm_payload_digest.trim()) {
      throw new WorkbenchError(
        "confirmation_required",
        "Outbound GitHub writes require explicit confirmation and a previewed payload digest.",
      );
    }

    const enqueued = await io.enqueueOutbox({
      task_id: input.task_id,
      op: input.op,
      repo_slug: input.repo_slug,
      fields: input.fields,
      outbound_opt_in: true,
      confirmed: true,
      confirm_payload_digest: input.confirm_payload_digest,
      idempotency_key: input.idempotency_key,
      max_attempts: input.max_attempts,
    });

    store.update((s) => ({
      ...s,
      outbox: upsertById(s.outbox, enqueued),
      error: null,
    }));

    return deliverEntry(enqueued.id, input.repo_path);
  }

  async function deliverEntry(entryId: string, repoPath: string): Promise<OutboxEntry> {
    setBusy(entryId, true);
    try {
      const delivered = await io.deliverOutbox({
        id: entryId,
        repo_path: repoPath,
        request_id: newID(),
      });
      store.update((s) => ({
        ...s,
        outbox: upsertById(s.outbox, delivered),
        error: null,
      }));
      if (delivered.state === "delivered") {
        // Delivery may have created or updated a `work_issue_sync` link in the store.
        void refresh();
      }
      return delivered;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(entryId, false);
    }
  }

  async function cancelEntry(entry: OutboxEntry, reason?: string): Promise<OutboxEntry> {
    setBusy(entry.id, true);
    try {
      const cancelled = await io.cancelOutbox({
        id: entry.id,
        expected_revision: entry.revision,
        reason,
      });
      store.update((s) => ({
        ...s,
        outbox: upsertById(s.outbox, cancelled),
        error: null,
      }));
      return cancelled;
    } catch (cause) {
      store.update((s) => ({ ...s, error: explainError(cause) }));
      throw cause;
    } finally {
      setBusy(entry.id, false);
    }
  }

  function start(options: GitHubSyncStartOptions): () => void {
    stop();
    started = true;
    resolveRepoPath = options.resolveRepoPath;
    pollIntervalMs = Math.max(5_000, options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS);
    maxPollConcurrency = Math.max(
      1,
      Math.min(
        MAX_POLL_CONCURRENCY,
        Math.floor(options.maxPollConcurrency ?? DEFAULT_POLL_CONCURRENCY),
      ),
    );

    listeners = createListenerTracker();
    if (io.isTauriEnv()) {
      listeners.track(
        io.subscribeChanges({
          changed: () => changeLoader.schedule(),
          unavailable: () => {
            // Fall back cleanly to foreground polling and manual refresh.
          },
        }),
      );
    }

    if (typeof document !== "undefined") {
      const returned = createLiveReturn();
      const onForeground = () => {
        const visible = io.isOnScreen();
        const back = returned(visible);
        if (!visible) {
          clearPollTimer();
          changeLoader.reset();
          return;
        }
        if (back) {
          changeLoader.schedule();
        }
        if (pollTimer === undefined) {
          scheduleNextPoll();
        }
      };
      listeners.track(
        io.bindForeground(
          document,
          typeof window === "undefined" ? null : window,
          onForeground,
        ),
      );
    }

    // Load immediately so startup-swept `outcome_unknown` entries surface in the badge on launch.
    void refresh().finally(() => {
      if (started && io.isOnScreen()) scheduleNextPoll();
    });

    return () => stop();
  }

  function stop(): void {
    started = false;
    clearPollTimer();
    changeLoader.reset();
    listeners?.dispose();
    listeners = null;
    resolveRepoPath = null;
  }

  function getLinkForTask(taskId: string): IssueSyncLink | null {
    return get(store).links.find((link) => link.task_id === taskId) ?? null;
  }

  function getOutboxForTask(taskId: string): OutboxEntry[] {
    return get(store).outbox.filter((entry) => entry.task_id === taskId);
  }

  function reset(): void {
    stop();
    store.set({ ...INITIAL_STATE });
  }

  return {
    subscribe: store.subscribe,
    start,
    stop,
    refresh,
    pollAll,
    pollLink,
    acceptProposal,
    dismissProposal,
    setOutboundOptIn,
    previewOutbound,
    enqueueAndDeliver,
    deliverEntry,
    cancelEntry,
    getLinkForTask,
    getOutboxForTask,
    reset,
  };
}

export const githubSyncStore = createGitHubSyncStore();
