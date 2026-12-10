/**
 * Shared reactive store for two-way GitHub issue synchronization and the
 * confirmed outbound write queue.
 *
 * Wraps `src/lib/workbench/githubSync.ts`, caches `IssueSyncLink` and
 * `OutboxEntry` records by task and repository, listens to
 * `subscribeWorkbenchChanges`, and coordinates the foreground-only adaptive
 * poller.
 */

import { derived, get, writable, type Readable } from "svelte/store";
import { explainError, subscribeWorkbenchChanges } from "../workbench/client";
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
  type OutboxState,
  type SyncField,
} from "../workbench/githubSync";
import {
  createGitHubSyncPoller,
  parseGitHubRepoSlug,
  type PollRepoResult,
  type SyncPollTarget,
} from "../workbench/githubSyncPoller";
import { liveOnScreen } from "../workbench/liveLoader";

export type SyncHubTab = "inbound" | "outbound";

export const ACTIVE_OUTBOX_STATES: readonly OutboxState[] = [
  "conflict",
  "outcome_unknown",
  "failed",
  "pending",
  "delivering",
] as const;

export interface OutboxStateGroups {
  conflict: OutboxEntry[];
  outcome_unknown: OutboxEntry[];
  failed: OutboxEntry[];
  pending: OutboxEntry[];
  delivering: OutboxEntry[];
}

export interface DeliveryProgress {
  active: boolean;
  current: number;
  total: number;
  currentEntryId: string | null;
}

export interface BatchOutcome {
  succeeded: number;
  failed: Array<{ id: string; label: string; error: string }>;
}

export interface GitHubSyncState {
  links: IssueSyncLink[];
  linksById: Record<string, IssueSyncLink>;
  linksByTaskId: Record<string, IssueSyncLink>;
  linksByRepo: Record<string, IssueSyncLink[]>;
  outbox: OutboxEntry[];
  outboxById: Record<string, OutboxEntry>;
  outboxByTaskId: Record<string, OutboxEntry[]>;
  outboxByRepo: Record<string, OutboxEntry[]>;
  loading: boolean;
  error: string | null;
  lastRefreshedAt: number | null;
  pollingRepos: Record<string, boolean>;
  rateLimitUntilByRepo: Record<string, number>;
  lastPolledAtByRepo: Record<string, number>;
  deliveryProgress: DeliveryProgress | null;
  // Drawer UI coordination
  drawerOpen: boolean;
  activeTab: SyncHubTab;
  scopeRepoSlug: string | null;
  scopeRepoPath: string | null;
  focusedOutboxId: string | null;
  focusedTaskId: string | null;
}

function emptyState(): GitHubSyncState {
  return {
    links: [],
    linksById: {},
    linksByTaskId: {},
    linksByRepo: {},
    outbox: [],
    outboxById: {},
    outboxByTaskId: {},
    outboxByRepo: {},
    loading: false,
    error: null,
    lastRefreshedAt: null,
    pollingRepos: {},
    rateLimitUntilByRepo: {},
    lastPolledAtByRepo: {},
    deliveryProgress: null,
    drawerOpen: false,
    activeTab: "inbound",
    scopeRepoSlug: null,
    scopeRepoPath: null,
    focusedOutboxId: null,
    focusedTaskId: null,
  };
}

function indexLinks(links: readonly IssueSyncLink[]) {
  const linksById: Record<string, IssueSyncLink> = {};
  const linksByTaskId: Record<string, IssueSyncLink> = {};
  const linksByRepo: Record<string, IssueSyncLink[]> = {};

  for (const link of links) {
    linksById[link.id] = link;
    linksByTaskId[link.task_id] = link;
    const key = link.repo_slug.toLowerCase();
    if (!linksByRepo[key]) linksByRepo[key] = [];
    linksByRepo[key].push(link);
  }

  return { links: [...links], linksById, linksByTaskId, linksByRepo };
}

function indexOutbox(entries: readonly OutboxEntry[]) {
  const outboxById: Record<string, OutboxEntry> = {};
  const outboxByTaskId: Record<string, OutboxEntry[]> = {};
  const outboxByRepo: Record<string, OutboxEntry[]> = {};

  for (const entry of entries) {
    outboxById[entry.id] = entry;
    if (!outboxByTaskId[entry.task_id]) outboxByTaskId[entry.task_id] = [];
    outboxByTaskId[entry.task_id].push(entry);
    const key = entry.repo_slug.toLowerCase();
    if (!outboxByRepo[key]) outboxByRepo[key] = [];
    outboxByRepo[key].push(entry);
  }

  return { outbox: [...entries], outboxById, outboxByTaskId, outboxByRepo };
}

export function isActiveOutboxState(state: OutboxState): boolean {
  return state !== "delivered" && state !== "cancelled";
}

export function groupActiveOutboxEntries(entries: readonly OutboxEntry[]): OutboxStateGroups {
  const groups: OutboxStateGroups = {
    conflict: [],
    outcome_unknown: [],
    failed: [],
    pending: [],
    delivering: [],
  };
  for (const entry of entries) {
    switch (entry.state) {
      case "conflict":
        groups.conflict.push(entry);
        break;
      case "outcome_unknown":
        groups.outcome_unknown.push(entry);
        break;
      case "failed":
        groups.failed.push(entry);
        break;
      case "pending":
        groups.pending.push(entry);
        break;
      case "delivering":
        groups.delivering.push(entry);
        break;
      default:
        break;
    }
  }
  return groups;
}

export interface GitHubSyncStoreIO {
  listLinks: typeof listGitHubIssueSync;
  listOutbox: typeof listOutboxEntries;
  pollIssue: typeof pollGitHubIssue;
  acceptProposal: typeof acceptGitHubProposal;
  dismissProposal: typeof dismissGitHubProposal;
  linkIssue: typeof linkGitHubIssue;
  previewOutbox: typeof previewOutboxWrite;
  enqueueOutbox: typeof enqueueOutboxWrite;
  deliverOutbox: typeof deliverOutboxEntry;
  cancelOutbox: typeof cancelOutboxEntry;
  subscribeChanges: typeof subscribeWorkbenchChanges;
  isVisible: () => boolean;
}

const DEFAULT_IO: GitHubSyncStoreIO = {
  listLinks: listGitHubIssueSync,
  listOutbox: listOutboxEntries,
  pollIssue: pollGitHubIssue,
  acceptProposal: acceptGitHubProposal,
  dismissProposal: dismissGitHubProposal,
  linkIssue: linkGitHubIssue,
  previewOutbox: previewOutboxWrite,
  enqueueOutbox: enqueueOutboxWrite,
  deliverOutbox: deliverOutboxEntry,
  cancelOutbox: cancelOutboxEntry,
  subscribeChanges: subscribeWorkbenchChanges,
  isVisible: liveOnScreen,
};

async function fetchAllLinks(io: GitHubSyncStoreIO, maxPages = 10): Promise<IssueSyncLink[]> {
  const all: IssueSyncLink[] = [];
  let cursor: string | null = null;
  for (let i = 0; i < maxPages; i += 1) {
    const page = await io.listLinks({ limit: 200, cursor });
    all.push(...page.items);
    if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
    cursor = page.next_cursor;
  }
  return all;
}

async function fetchAllOutbox(io: GitHubSyncStoreIO, maxPages = 10): Promise<OutboxEntry[]> {
  const all: OutboxEntry[] = [];
  let cursor: string | null = null;
  for (let i = 0; i < maxPages; i += 1) {
    const page = await io.listOutbox({ limit: 200, cursor });
    all.push(...page.items);
    if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
    cursor = page.next_cursor;
  }
  return all;
}

export function createGitHubSyncStore(customIO: Partial<GitHubSyncStoreIO> = {}) {
  const io: GitHubSyncStoreIO = { ...DEFAULT_IO, ...customIO };
  const store = writable<GitHubSyncState>(emptyState());
  const { subscribe, update, set } = store;

  let refreshInFlight: Promise<void> | null = null;
  let refreshQueued = false;
  let changeDebounce: ReturnType<typeof setTimeout> | null = null;
  let changeUnsubscribe: (() => void) | null = null;
  let watchCount = 0;

  function upsertLink(link: IssueSyncLink) {
    update((state) => {
      const nextLinks = [
        link,
        ...state.links.filter((existing) => existing.id !== link.id),
      ].sort((a, b) => b.updated_at - a.updated_at);
      return {
        ...state,
        ...indexLinks(nextLinks),
      };
    });
  }

  function upsertOutbox(entry: OutboxEntry) {
    update((state) => {
      const nextOutbox = [
        entry,
        ...state.outbox.filter((existing) => existing.id !== entry.id),
      ].sort((a, b) => b.updated_at - a.updated_at);
      return {
        ...state,
        ...indexOutbox(nextOutbox),
      };
    });
  }

  const poller = createGitHubSyncPoller({
    getLinksForRepo(repoSlug) {
      const state = get(store);
      if (!repoSlug) return state.links;
      return state.linksByRepo[repoSlug.toLowerCase()] ?? [];
    },
    pollLink(link, repoPath) {
      return io.pollIssue({ id: link.id, repo_path: repoPath });
    },
    onLinkUpdated(link) {
      upsertLink(link);
    },
    onPollingStateChange(repoKey, polling) {
      update((state) => {
        const pollingRepos = { ...state.pollingRepos };
        if (polling) pollingRepos[repoKey] = true;
        else delete pollingRepos[repoKey];
        const lastPolledAtByRepo = polling
          ? state.lastPolledAtByRepo
          : { ...state.lastPolledAtByRepo, [repoKey]: Date.now() };
        return { ...state, pollingRepos, lastPolledAtByRepo };
      });
    },
    onRateLimitChange(repoKey, retryAt) {
      update((state) => {
        const rateLimitUntilByRepo = { ...state.rateLimitUntilByRepo };
        if (retryAt === null) delete rateLimitUntilByRepo[repoKey];
        else rateLimitUntilByRepo[repoKey] = retryAt;
        return { ...state, rateLimitUntilByRepo };
      });
    },
    isVisible: io.isVisible,
  });

  async function refresh(): Promise<void> {
    if (refreshInFlight) {
      refreshQueued = true;
      return refreshInFlight;
    }

    update((s) => ({ ...s, loading: true }));
    const run = (async () => {
      try {
        const [links, outbox] = await Promise.all([fetchAllLinks(io), fetchAllOutbox(io)]);
        update((s) => ({
          ...s,
          ...indexLinks(links),
          ...indexOutbox(outbox),
          loading: false,
          error: null,
          lastRefreshedAt: Date.now(),
        }));
      } catch (cause) {
        update((s) => ({
          ...s,
          loading: false,
          error: explainError(cause),
        }));
      } finally {
        refreshInFlight = null;
        if (refreshQueued) {
          refreshQueued = false;
          void refresh();
        }
      }
    })();

    refreshInFlight = run;
    return run;
  }

  function scheduleRefresh() {
    if (!io.isVisible()) return;
    if (changeDebounce !== null) return;
    changeDebounce = setTimeout(() => {
      changeDebounce = null;
      if (io.isVisible()) void refresh();
    }, 250);
  }

  function ensureChangeSubscription() {
    if (changeUnsubscribe) return;
    changeUnsubscribe = io.subscribeChanges({
      changed: () => scheduleRefresh(),
      unavailable: () => {
        // Explicit Refresh / Poll now remains available when live events are absent.
      },
    });
  }

  function releaseChangeSubscription() {
    if (changeDebounce !== null) {
      clearTimeout(changeDebounce);
      changeDebounce = null;
    }
    if (changeUnsubscribe) {
      changeUnsubscribe();
      changeUnsubscribe = null;
    }
  }

  function retainWatch(target?: SyncPollTarget | null): () => void {
    watchCount += 1;
    ensureChangeSubscription();
    if (target) {
      poller.setTarget(target);
      poller.start();
    }
    void refresh();

    let released = false;
    return () => {
      if (released) return;
      released = true;
      watchCount = Math.max(0, watchCount - 1);
      if (watchCount === 0) {
        poller.stop();
        releaseChangeSubscription();
      }
    };
  }

  function setPollTarget(target: SyncPollTarget | null) {
    poller.setTarget(target);
    if (target && watchCount > 0) {
      poller.start();
    } else if (!target) {
      poller.stop();
    }
  }

  async function pollRepository(
    repoPath: string,
    repoSlug?: string | null,
    options: { force?: boolean } = {},
  ): Promise<PollRepoResult> {
    // Refresh cached links first when manually polling so newly linked tasks are included.
    if (options.force) {
      await refresh();
    }
    const result = await poller.pollRepository(repoPath, repoSlug ?? null, options);
    if (result.updated > 0) {
      await refresh();
    }
    return result;
  }

  async function linkTask(input: {
    task_id: string;
    repo_slug: string;
    issue_number: number;
    issue_url?: string;
    outbound_opt_in?: boolean;
    last_seen?: IssueSnapshot;
  }): Promise<IssueSyncLink> {
    const link = await io.linkIssue(input);
    upsertLink(link);
    return link;
  }

  async function acceptProposal(
    link: IssueSyncLink,
    fields?: readonly SyncField[],
  ): Promise<IssueSyncLink> {
    const updated = await io.acceptProposal({
      id: link.id,
      expected_revision: link.revision,
      fields,
    });
    upsertLink(updated);
    return updated;
  }

  async function acceptProposalsBatch(links: readonly IssueSyncLink[]): Promise<BatchOutcome> {
    const outcome: BatchOutcome = { succeeded: 0, failed: [] };
    for (const link of links) {
      try {
        const fields = link.pending_proposal?.applicable_fields;
        await acceptProposal(link, fields && fields.length > 0 ? fields : undefined);
        outcome.succeeded += 1;
      } catch (cause) {
        outcome.failed.push({
          id: link.id,
          label: `#${link.issue_number}`,
          error: explainError(cause),
        });
      }
    }
    return outcome;
  }

  async function dismissProposal(link: IssueSyncLink): Promise<IssueSyncLink> {
    const updated = await io.dismissProposal({
      id: link.id,
      expected_revision: link.revision,
    });
    upsertLink(updated);
    return updated;
  }

  async function dismissProposalsBatch(links: readonly IssueSyncLink[]): Promise<BatchOutcome> {
    const outcome: BatchOutcome = { succeeded: 0, failed: [] };
    for (const link of links) {
      try {
        await dismissProposal(link);
        outcome.succeeded += 1;
      } catch (cause) {
        outcome.failed.push({
          id: link.id,
          label: `#${link.issue_number}`,
          error: explainError(cause),
        });
      }
    }
    return outcome;
  }

  async function previewWrite(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    fields?: readonly SyncField[];
  }): Promise<OutboxPreview> {
    return io.previewOutbox(input);
  }

  async function confirmAndEnqueue(input: {
    task_id: string;
    op: OutboxOp;
    repo_slug?: string;
    fields?: readonly SyncField[];
    outbound_opt_in: boolean;
    confirmed: boolean;
    confirm_payload_digest: string;
    idempotency_key: string;
    max_attempts?: number;
  }): Promise<OutboxEntry> {
    const entry = await io.enqueueOutbox(input);
    upsertOutbox(entry);
    return entry;
  }

  async function deliverEntry(entry: OutboxEntry, repoPath: string): Promise<OutboxEntry> {
    const updated = await io.deliverOutbox({ id: entry.id, repo_path: repoPath });
    upsertOutbox(updated);
    return updated;
  }

  async function deliverEntriesSequential(
    entries: readonly OutboxEntry[],
    resolveRepoPath: (entry: OutboxEntry) => string | null,
  ): Promise<BatchOutcome> {
    const outcome: BatchOutcome = { succeeded: 0, failed: [] };
    if (entries.length === 0) return outcome;

    update((s) => ({
      ...s,
      deliveryProgress: { active: true, current: 0, total: entries.length, currentEntryId: null },
    }));

    try {
      for (const [index, entry] of entries.entries()) {
        update((s) => ({
          ...s,
          deliveryProgress: {
            active: true,
            current: index + 1,
            total: entries.length,
            currentEntryId: entry.id,
          },
        }));
        const repoPath = resolveRepoPath(entry);
        if (!repoPath) {
          outcome.failed.push({
            id: entry.id,
            label: entry.issue_number ? `#${entry.issue_number}` : entry.payload.title,
            error: `No local checkout path is available for ${entry.repo_slug}.`,
          });
          continue;
        }
        try {
          const result = await deliverEntry(entry, repoPath);
          if (result.state === "delivered") {
            outcome.succeeded += 1;
          } else {
            outcome.failed.push({
              id: entry.id,
              label: entry.issue_number ? `#${entry.issue_number}` : entry.payload.title,
              error: result.last_error ?? `Delivery ended in state: ${result.state}`,
            });
          }
        } catch (cause) {
          outcome.failed.push({
            id: entry.id,
            label: entry.issue_number ? `#${entry.issue_number}` : entry.payload.title,
            error: explainError(cause),
          });
        }
      }
    } finally {
      update((s) => ({ ...s, deliveryProgress: null }));
    }
    return outcome;
  }

  async function cancelEntry(entry: OutboxEntry, reason?: string): Promise<OutboxEntry> {
    const updated = await io.cancelOutbox({
      id: entry.id,
      expected_revision: entry.revision,
      reason,
    });
    upsertOutbox(updated);
    return updated;
  }

  function openHub(options: {
    tab?: SyncHubTab;
    repoSlug?: string | null;
    repoPath?: string | null;
    focusOutboxId?: string | null;
    focusTaskId?: string | null;
  } = {}) {
    update((s) => ({
      ...s,
      drawerOpen: true,
      activeTab: options.tab ?? s.activeTab,
      scopeRepoSlug:
        options.repoSlug !== undefined
          ? parseGitHubRepoSlug(options.repoSlug) ?? options.repoSlug
          : s.scopeRepoSlug,
      scopeRepoPath: options.repoPath !== undefined ? options.repoPath : s.scopeRepoPath,
      focusedOutboxId: options.focusOutboxId ?? null,
      focusedTaskId: options.focusTaskId ?? null,
    }));
    void refresh();
  }

  function closeHub() {
    update((s) => ({
      ...s,
      drawerOpen: false,
      focusedOutboxId: null,
      focusedTaskId: null,
    }));
  }

  function setTab(tab: SyncHubTab) {
    update((s) => ({ ...s, activeTab: tab }));
  }

  function focusOutboxEntry(entryId: string | null) {
    update((s) => ({
      ...s,
      activeTab: "outbound",
      focusedOutboxId: entryId,
    }));
  }

  function seedForPreview(links: IssueSyncLink[], outbox: OutboxEntry[], scopeRepoSlug?: string | null) {
    update((s) => ({
      ...s,
      ...indexLinks(links),
      ...indexOutbox(outbox),
      scopeRepoSlug: scopeRepoSlug ?? s.scopeRepoSlug,
      lastRefreshedAt: Date.now(),
      loading: false,
      error: null,
    }));
  }

  function reset() {
    poller.stop();
    releaseChangeSubscription();
    watchCount = 0;
    refreshInFlight = null;
    refreshQueued = false;
    set(emptyState());
  }

  const pendingProposals: Readable<IssueSyncLink[]> = derived(store, ($s) =>
    $s.links.filter((link) => link.pending_proposal !== null),
  );

  const activeOutboxEntries: Readable<OutboxEntry[]> = derived(store, ($s) =>
    $s.outbox.filter((entry) => isActiveOutboxState(entry.state)),
  );

  const outboxConflicts: Readable<OutboxEntry[]> = derived(store, ($s) =>
    $s.outbox.filter((entry) => entry.state === "conflict" || entry.state === "outcome_unknown"),
  );

  const attentionCount: Readable<number> = derived(
    [pendingProposals, outboxConflicts],
    ([$proposals, $conflicts]) => $proposals.length + $conflicts.length,
  );

  return {
    subscribe,
    pendingProposals,
    activeOutboxEntries,
    outboxConflicts,
    attentionCount,
    refresh,
    retainWatch,
    setPollTarget,
    pollRepository,
    linkTask,
    acceptProposal,
    acceptProposalsBatch,
    dismissProposal,
    dismissProposalsBatch,
    previewWrite,
    confirmAndEnqueue,
    deliverEntry,
    deliverEntriesSequential,
    cancelEntry,
    openHub,
    closeHub,
    setTab,
    focusOutboxEntry,
    seedForPreview,
    reset,
  };
}

export const githubSyncStore = createGitHubSyncStore();
