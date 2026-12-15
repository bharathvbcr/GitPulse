import { writable, get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type {
  InboxPullRequest,
  InboxRepoSyncState,
  PersistedStackLink,
  PrInboxSnapshot,
} from "../github/types";

export interface PrInboxStoreState {
  viewerLogin: string;
  pullRequests: InboxPullRequest[];
  repos: InboxRepoSyncState[];
  stackLinks: PersistedStackLink[];
  stale: boolean;
  lastSyncedAtMs: number | null;
  warning: string | null;
  loadingCache: boolean;
  syncing: boolean;
  error: string | null;
}

const INITIAL_STATE: PrInboxStoreState = {
  viewerLogin: "",
  pullRequests: [],
  repos: [],
  stackLinks: [],
  stale: false,
  lastSyncedAtMs: null,
  warning: null,
  loadingCache: false,
  syncing: false,
  error: null,
};

function applySnapshot(
  prev: PrInboxStoreState,
  snap: PrInboxSnapshot,
  extra: Partial<PrInboxStoreState> = {},
): PrInboxStoreState {
  return {
    ...prev,
    viewerLogin: snap.viewer_login || prev.viewerLogin,
    pullRequests: snap.pull_requests,
    repos: snap.repos,
    stackLinks: snap.stack_links,
    stale: snap.stale,
    lastSyncedAtMs: snap.last_synced_at_ms,
    warning: snap.warning,
    error: null,
    ...extra,
  };
}

function createPrInboxStore() {
  const store = writable<PrInboxStoreState>(INITIAL_STATE);

  /** Warm-loads the SQLite cache immediately without touching the network. */
  async function hydrate(repoPaths: string[]): Promise<void> {
    store.update((s) => ({ ...s, loadingCache: true, error: null }));
    try {
      const snap = await invoke<PrInboxSnapshot>("cmd_github_inbox_cached", { repoPaths });
      store.update((s) => applySnapshot(s, snap, { loadingCache: false }));
    } catch (err) {
      store.update((s) => ({
        ...s,
        loadingCache: false,
        error: err instanceof Error ? err.message : String(err),
      }));
    }
  }

  /** Background host-pinned GraphQL + search sync; preserves cached rows on failure. */
  async function sync(repoPaths: string[]): Promise<void> {
    if (get(store).syncing) return;
    store.update((s) => ({ ...s, syncing: true, error: null }));
    try {
      const snap = await invoke<PrInboxSnapshot>("cmd_github_inbox_sync", { repoPaths });
      store.update((s) => applySnapshot(s, snap, { syncing: false }));
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      // Never wipe cached rows on transient network errors.
      store.update((s) => ({
        ...s,
        syncing: false,
        stale: true,
        warning: message,
      }));
    }
  }

  /** Returns persisted SQLite stack links for a specific repository. */
  function stackLinksForRepo(
    state: PrInboxStoreState,
    repoPath: string | null | undefined,
  ): PersistedStackLink[] {
    if (!repoPath) return [];
    return state.stackLinks.filter((l) => l.repo_path === repoPath);
  }

  function reset(): void {
    store.set(INITIAL_STATE);
  }

  return {
    subscribe: store.subscribe,
    hydrate,
    sync,
    stackLinksForRepo,
    reset,
  };
}

export const prInboxStore = createPrInboxStore();
