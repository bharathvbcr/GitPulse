/**
 * Shared reactive store for the unified Agent Readiness snapshot and setup drawer.
 *
 * Subscribes to the backend `waylode:agent-readiness-changed` event so any
 * rescan or Stage 1 apply triggered from Settings, SetupWizard, ProductTour,
 * or the dock drawer immediately synchronizes every mounted surface.
 */
import { get, writable, type Readable } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { describeFailure } from "../ui/copy/describeFailure";
import type { ConnectResult } from "../tools/agentConnect";
import {
  AGENT_READINESS_CHANGED_EVENT,
  applyAgentReadinessStage1,
  getAgentReadinessStatus,
  type AgentReadinessApplyOutcome,
  type AgentReadinessSnapshot,
} from "../tools/agentReadiness";

const TOUR_SKIP_STORAGE_KEY = "waylode_tour_agents_skipped";

export interface AgentReadinessStoreState {
  snapshot: AgentReadinessSnapshot | null;
  loading: boolean;
  applying: boolean;
  error: string | null;
  lastResults: ConnectResult[];
  drawerOpen: boolean;
  drawerFocusHost: string | null;
  tourSkipped: boolean;
}

export interface AgentReadinessStoreDeps {
  getStatus: (repoPath?: string | null, refresh?: boolean) => Promise<AgentReadinessSnapshot>;
  applyStage1: (repoPath?: string | null) => Promise<AgentReadinessApplyOutcome>;
  listenEvent: (
    event: string,
    handler: (payload: AgentReadinessSnapshot) => void,
  ) => Promise<UnlistenFn>;
  readSkip: () => boolean;
  writeSkip: (skipped: boolean) => void;
}

function readSkipFromStorage(): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(TOUR_SKIP_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

function writeSkipToStorage(skipped: boolean): void {
  try {
    if (typeof localStorage === "undefined") return;
    if (skipped) localStorage.setItem(TOUR_SKIP_STORAGE_KEY, "1");
    else localStorage.removeItem(TOUR_SKIP_STORAGE_KEY);
  } catch {
    // Ignore storage errors in restricted webviews.
  }
}

function defaultDeps(): AgentReadinessStoreDeps {
  return {
    getStatus: getAgentReadinessStatus,
    applyStage1: applyAgentReadinessStage1,
    listenEvent: (event, handler) =>
      isTauri()
        ? listen<AgentReadinessSnapshot>(event, (ev) => handler(ev.payload))
        : Promise.resolve(() => {}),
    readSkip: readSkipFromStorage,
    writeSkip: writeSkipToStorage,
  };
}

function formatError(verb: string, object: string, cause: unknown): string {
  const copy = describeFailure({ verb, object }, cause);
  return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
}

export interface AgentReadinessStore extends Readable<AgentReadinessStoreState> {
  ensureLoaded: (repoPath?: string | null) => Promise<AgentReadinessSnapshot | null>;
  refresh: (repoPath?: string | null) => Promise<AgentReadinessSnapshot | null>;
  applyStage1: (repoPath?: string | null) => Promise<AgentReadinessApplyOutcome | null>;
  openDrawer: (focusHost?: string | null) => void;
  closeDrawer: () => void;
  skipTourAgentsSetup: () => void;
  clearTourAgentsSkip: () => void;
  dispose: () => void;
}

export function createAgentReadinessStore(
  overrides: Partial<AgentReadinessStoreDeps> = {},
): AgentReadinessStore {
  const deps: AgentReadinessStoreDeps = { ...defaultDeps(), ...overrides };

  const store = writable<AgentReadinessStoreState>({
    snapshot: null,
    loading: false,
    applying: false,
    error: null,
    lastResults: [],
    drawerOpen: false,
    drawerFocusHost: null,
    tourSkipped: deps.readSkip(),
  });

  let listenerStarted = false;
  let unlisten: UnlistenFn | null = null;
  let disposed = false;
  let inflightLoad: Promise<AgentReadinessSnapshot | null> | null = null;

  function ensureListening() {
    if (listenerStarted || disposed) return;
    listenerStarted = true;
    void deps
      .listenEvent(AGENT_READINESS_CHANGED_EVENT, (snapshot) => {
        if (disposed || !snapshot) return;
        store.update((state) => ({
          ...state,
          snapshot,
          error: null,
        }));
      })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        listenerStarted = false;
      });
  }

  async function load(
    repoPath: string | null | undefined,
    forceRefresh: boolean,
  ): Promise<AgentReadinessSnapshot | null> {
    ensureListening();
    const current = get(store);
    if (!forceRefresh && current.snapshot) {
      const normalized = repoPath?.trim() || null;
      const matchesRepo =
        !normalized || current.snapshot.repo_integration?.repo_path === normalized;
      if (matchesRepo) return current.snapshot;
    }
    if (inflightLoad && !forceRefresh) return inflightLoad;

    const task = (async () => {
      store.update((state) => ({ ...state, loading: true }));
      try {
        const snapshot = await deps.getStatus(repoPath ?? null, forceRefresh);
        store.update((state) => ({
          ...state,
          snapshot,
          loading: false,
          error: null,
        }));
        return snapshot;
      } catch (cause) {
        store.update((state) => ({
          ...state,
          loading: false,
          error: formatError("check", "agent readiness", cause),
        }));
        return null;
      } finally {
        if (inflightLoad === task) inflightLoad = null;
      }
    })();

    inflightLoad = task;
    return task;
  }

  async function applyStage1(
    repoPath?: string | null,
  ): Promise<AgentReadinessApplyOutcome | null> {
    ensureListening();
    if (get(store).applying) return null;
    store.update((state) => ({ ...state, applying: true }));
    try {
      const outcome = await deps.applyStage1(repoPath ?? null);
      store.update((state) => ({
        ...state,
        snapshot: outcome.snapshot,
        lastResults: outcome.results,
        applying: false,
        error: null,
      }));
      return outcome;
    } catch (cause) {
      store.update((state) => ({
        ...state,
        applying: false,
        error: formatError("connect", "your agent", cause),
      }));
      return null;
    }
  }

  function openDrawer(focusHost: string | null = null) {
    ensureListening();
    store.update((state) => ({
      ...state,
      drawerOpen: true,
      drawerFocusHost: focusHost,
    }));
  }

  function closeDrawer() {
    store.update((state) => ({
      ...state,
      drawerOpen: false,
      drawerFocusHost: null,
    }));
  }

  function skipTourAgentsSetup() {
    deps.writeSkip(true);
    store.update((state) => ({ ...state, tourSkipped: true }));
  }

  function clearTourAgentsSkip() {
    deps.writeSkip(false);
    store.update((state) => ({ ...state, tourSkipped: false }));
  }

  function dispose() {
    disposed = true;
    unlisten?.();
    unlisten = null;
  }

  return {
    subscribe: store.subscribe,
    ensureLoaded: (repoPath?: string | null) => load(repoPath, false),
    refresh: (repoPath?: string | null) => load(repoPath, true),
    applyStage1,
    openDrawer,
    closeDrawer,
    skipTourAgentsSetup,
    clearTourAgentsSkip,
    dispose,
  };
}

export const agentReadinessStore = createAgentReadinessStore();
