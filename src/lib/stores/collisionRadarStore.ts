import { writable, get } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCollisionRadarState } from "../insights/client";
import type { CollisionRadarSnapshot } from "../insights/types";
import { isTauri } from "../platform";

export type RadarFilter = "all" | "conflicts" | "blast" | "claims";

export interface CollisionRadarUiState {
  open: boolean;
  repoPath: string | null;
  selectedPath: string | null;
  filter: RadarFilter;
  snapshot: CollisionRadarSnapshot | null;
  loading: boolean;
  error: string | null;
}

const INITIAL_STATE: CollisionRadarUiState = {
  open: false,
  repoPath: null,
  selectedPath: null,
  filter: "all",
  snapshot: null,
  loading: false,
  error: null,
};

export const COLLISION_RADAR_UPDATED_EVENT = "collision-radar-updated";

export interface CollisionRadarDeps {
  fetchState: (repoPath: string, refresh?: boolean) => Promise<CollisionRadarSnapshot>;
  listenEvent: (
    event: string,
    handler: (event: { payload: CollisionRadarSnapshot }) => void,
  ) => Promise<UnlistenFn>;
}

const defaultDeps: CollisionRadarDeps = {
  fetchState: (repoPath, refresh = false) => getCollisionRadarState(repoPath, refresh),
  listenEvent: (event, handler) =>
    isTauri()
      ? listen<CollisionRadarSnapshot>(event, handler)
      : Promise.resolve(() => {}),
};

export function createCollisionRadarStore(deps: CollisionRadarDeps = defaultDeps) {
  const store = writable<CollisionRadarUiState>({ ...INITIAL_STATE });
  let requestSeq = 0;
  let unlisten: UnlistenFn | null = null;
  let listening = false;

  async function ensureListening(): Promise<void> {
    if (listening) return;
    listening = true;
    try {
      const stop = await deps.listenEvent(COLLISION_RADAR_UPDATED_EVENT, (event) => {
        const incoming = event.payload;
        if (!incoming || typeof incoming.repo_path !== "string") return;
        store.update((state) => {
          if (state.repoPath !== incoming.repo_path) return state;
          if (state.snapshot && incoming.generation < state.snapshot.generation) return state;
          return {
            ...state,
            snapshot: incoming,
            loading: incoming.scanning,
            error: null,
          };
        });
      });
      if (!listening) {
        stop();
      } else {
        unlisten = stop;
      }
    } catch {
      listening = false;
    }
  }

  async function pull(repoPath: string, refresh = false): Promise<void> {
    const token = ++requestSeq;
    store.update((state) => ({
      ...state,
      loading: true,
      error: null,
    }));
    await ensureListening();
    try {
      const snapshot = await deps.fetchState(repoPath, refresh);
      if (token !== requestSeq) return;
      store.update((state) => {
        if (state.repoPath !== repoPath) return state;
        return {
          ...state,
          snapshot,
          loading: snapshot.scanning,
          error: null,
        };
      });
    } catch (error) {
      if (token !== requestSeq) return;
      const message = error instanceof Error ? error.message : String(error);
      store.update((state) => {
        if (state.repoPath !== repoPath) return state;
        return {
          ...state,
          loading: false,
          error: message,
        };
      });
    }
  }

  return {
    subscribe: store.subscribe,

    /**
     * Syncs the active repository path. Switching repositories immediately
     * clears stale drawer state and cancels any previous in-flight backend scan.
     */
    syncRepo(repoPath: string | null): void {
      const current = get(store);
      if (current.repoPath === repoPath) return;
      requestSeq += 1;
      store.set({
        ...INITIAL_STATE,
        open: repoPath ? current.open : false,
        repoPath,
      });
      if (repoPath) {
        void pull(repoPath, false);
      } else {
        void deps.fetchState("", false).catch(() => {});
      }
    },

    openDrawer(repoPath: string | null, focusPath?: string | null): void {
      if (!repoPath) return;
      const current = get(store);
      const switched = current.repoPath !== repoPath;
      if (switched) {
        requestSeq += 1;
      }
      store.set({
        open: true,
        repoPath,
        selectedPath: focusPath ?? (switched ? null : current.selectedPath),
        filter: switched ? "all" : current.filter,
        snapshot: switched ? null : current.snapshot,
        loading: true,
        error: null,
      });
      void pull(repoPath, true);
    },

    closeDrawer(): void {
      store.update((state) => ({ ...state, open: false }));
    },

    selectPath(path: string | null): void {
      store.update((state) => ({ ...state, selectedPath: path }));
    },

    setFilter(filter: RadarFilter): void {
      store.update((state) => ({ ...state, filter }));
    },

    refresh(): void {
      const current = get(store);
      if (!current.repoPath) return;
      void pull(current.repoPath, true);
    },

    /** Used by tests or fixture harnesses to inject a snapshot directly. */
    hydrate(snapshot: CollisionRadarSnapshot, open = true, focusPath?: string | null): void {
      store.set({
        open,
        repoPath: snapshot.repo_path,
        selectedPath: focusPath ?? snapshot.risk.items[0]?.path ?? null,
        filter: "all",
        snapshot,
        loading: snapshot.scanning,
        error: null,
      });
    },

    dispose(): void {
      listening = false;
      requestSeq += 1;
      unlisten?.();
      unlisten = null;
      store.set({ ...INITIAL_STATE });
    },
  };
}

export const collisionRadarStore = createCollisionRadarStore();
