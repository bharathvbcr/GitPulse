/**
 * Frontend client for the Rust-authoritative `WindowStateHub`.
 *
 * In Tauri desktop windows (main + detached `waylode-popout-*` windows),
 * `hydrateWindowStateHub()` subscribes to `window-state-delta` events, fetches
 * the full `WindowStateSnapshot` in one IPC round trip (`cmd_sync_snapshot`),
 * performs a one-time legacy `localStorage` migration when needed, and replays
 * any deltas buffered during hydration in strict monotonic revision order.
 *
 * Outside Tauri (Vitest unit tests and browser previews), this module operates
 * as a clean no-op fallback so every store keeps working via its browser
 * storage adapter unless a test explicitly installs a mock bridge.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import type { EffectiveIsolation } from "../isolation/types";

export const WINDOW_STATE_DELTA_EVENT = "window-state-delta";

export type HubThemePreference = "system" | "dark" | "light";

export interface TerminalSessionWire {
  key: string;
  windowLabel: string;
  repoPath: string;
  checkout?: string;
  family?: string;
  label: string;
  launcher?: string;
  status: string;
  sessionId?: string;
  title?: string;
  parentSessionId?: string;
  childAlias?: string;
  isActive?: boolean;
  splitSlot?: number | null;
  attention?: string | null;
  isolation?: EffectiveIsolation;
  taskRunId?: string;
  continuesRunId?: string;
}

export interface TerminalSessionPatchWire {
  status?: string;
  title?: string | null;
  isActive?: boolean;
  splitSlot?: number | null;
  attention?: string | null;
  isolation?: EffectiveIsolation | null;
  sessionId?: string;
}

export type TerminalSlotOp =
  | { kind: "reserve"; record: TerminalSessionWire }
  | { kind: "adopt"; record: TerminalSessionWire }
  | { kind: "update"; key: string; patch: TerminalSessionPatchWire }
  | { kind: "release"; key: string }
  | { kind: "handOver"; oldKey: string; next: TerminalSessionWire };

export type TerminalSlotResponse =
  | { status: "ok"; delta: WindowStateDelta }
  | { status: "capacityExceeded"; limit: number }
  | { status: "alreadyReserved"; key: string }
  | { status: "notFound"; key: string };

export interface MaviStateSlice {
  records?: unknown;
  panes?: unknown;
  unsent?: unknown;
}

export interface LegacyMigrationPayload {
  theme?: HubThemePreference;
  keymap?: unknown;
  workspace?: unknown;
  workspaceEpoch?: number;
  mavi?: MaviStateSlice;
}

/** `windowLabel -> repo -> owner -> sorted paths` */
export type EditorDraftsByWindow = Record<string, Record<string, Record<string, string[]>>>;

export interface WindowStateSnapshot {
  revision: number;
  migratedLegacy: boolean;
  theme: HubThemePreference;
  keymap?: unknown;
  workspace?: unknown;
  workspaceEpoch: number;
  terminalSessions: TerminalSessionWire[];
  editorDrafts: EditorDraftsByWindow;
  mavi: MaviStateSlice;
}

export interface WindowStateDelta {
  revision: number;
  originWindow?: string;
  theme?: HubThemePreference;
  keymap?: unknown;
  workspace?: unknown;
  workspaceEpoch?: number;
  terminalSessions?: TerminalSessionWire[];
  editorDrafts?: EditorDraftsByWindow;
  mavi?: MaviStateSlice;
}

export interface WindowStateBridge {
  isActive: () => boolean;
  windowLabel: () => Promise<string>;
  call: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  listen: (
    event: string,
    handler: (event: { payload: WindowStateDelta }) => void,
  ) => Promise<UnlistenFn>;
}

let customBridge: WindowStateBridge | null = null;
/**
 * Tracks whether `hydrateWindowStateHub()` has been started by a hub-enabled
 * window entrypoint (`src/main.ts`). Isolated browser harnesses and auxiliary
 * webviews (such as the status popover) expose `__TAURI_INTERNALS__` without
 * booting the multi-window hub, so stores keep their local fallback unless the
 * hub has been explicitly started (or a test bridge is installed).
 */
let hubBooted = false;

function isBridgeActive(): boolean {
  return customBridge ? customBridge.isActive() : isTauri() && hubBooted;
}

async function resolveWindowLabel(): Promise<string> {
  if (customBridge) return customBridge.windowLabel();
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    return getCurrentWindow().label || "main";
  } catch {
    return "main";
  }
}

function listenDelta(
  handler: (event: { payload: WindowStateDelta }) => void,
): Promise<UnlistenFn> {
  return customBridge
    ? customBridge.listen(WINDOW_STATE_DELTA_EVENT, handler)
    : listen<WindowStateDelta>(WINDOW_STATE_DELTA_EVENT, handler);
}

let cachedLabel = "main";
let hydratedSnapshot: WindowStateSnapshot | null = null;
let lastAppliedRevision = -1;
let hydrationPromise: Promise<WindowStateSnapshot | null> | null = null;
let unlistenDelta: UnlistenFn | null = null;
let buffering = false;
const bufferedDeltas: WindowStateDelta[] = [];

type SnapshotListener = (snapshot: WindowStateSnapshot) => void;
type DeltaListener = (delta: WindowStateDelta) => void;

const snapshotListeners = new Set<SnapshotListener>();
const deltaListeners = new Set<DeltaListener>();

export function isWindowStateHubActive(): boolean {
  return isBridgeActive();
}

export function currentWindowLabel(): string {
  return cachedLabel;
}

export function latestHubSnapshot(): WindowStateSnapshot | null {
  return hydratedSnapshot;
}

export function onWindowStateHydrate(listener: SnapshotListener): () => void {
  snapshotListeners.add(listener);
  if (hydratedSnapshot) {
    try {
      listener(hydratedSnapshot);
    } catch {
      /* isolate store listener errors */
    }
  }
  return () => {
    snapshotListeners.delete(listener);
  };
}

export function onWindowStateDelta(listener: DeltaListener): () => void {
  deltaListeners.add(listener);
  return () => {
    deltaListeners.delete(listener);
  };
}

function applyDeltaOrdered(delta: WindowStateDelta): void {
  if (typeof delta?.revision !== "number" || delta.revision <= lastAppliedRevision) {
    return;
  }
  lastAppliedRevision = delta.revision;
  if (hydratedSnapshot) {
    hydratedSnapshot = {
      ...hydratedSnapshot,
      revision: delta.revision,
      ...(delta.theme !== undefined ? { theme: delta.theme } : {}),
      ...(delta.keymap !== undefined ? { keymap: delta.keymap } : {}),
      ...(delta.workspace !== undefined ? { workspace: delta.workspace } : {}),
      ...(delta.workspaceEpoch !== undefined ? { workspaceEpoch: delta.workspaceEpoch } : {}),
      ...(delta.terminalSessions !== undefined ? { terminalSessions: delta.terminalSessions } : {}),
      ...(delta.editorDrafts !== undefined ? { editorDrafts: delta.editorDrafts } : {}),
      ...(delta.mavi !== undefined ? { mavi: delta.mavi } : {}),
    };
  }
  for (const listener of deltaListeners) {
    try {
      listener(delta);
    } catch {
      /* isolate store listener errors */
    }
  }
}

function readLegacyLocalStorage(): LegacyMigrationPayload | null {
  if (typeof globalThis.localStorage === "undefined") return null;
  try {
    const storage = globalThis.localStorage;
    const payload: LegacyMigrationPayload = {};
    let hasAny = false;

    const rawTheme = storage.getItem("gitpulse_theme_preference");
    if (rawTheme === "dark" || rawTheme === "light" || rawTheme === "system") {
      payload.theme = rawTheme;
      hasAny = true;
    }

    const rawKeymap = storage.getItem("waylode.keymap.v1");
    if (rawKeymap) {
      try {
        payload.keymap = JSON.parse(rawKeymap);
        hasAny = true;
      } catch {
        /* ignore corrupt legacy keymap */
      }
    }

    const rawWorkspace = storage.getItem("gitpulse_workspace_v1");
    if (rawWorkspace) {
      try {
        const parsed = JSON.parse(rawWorkspace) as Record<string, unknown>;
        payload.workspace = parsed;
        if (typeof parsed?.epoch === "number" && Number.isFinite(parsed.epoch) && parsed.epoch >= 0) {
          payload.workspaceEpoch = Math.trunc(parsed.epoch);
        }
        hasAny = true;
      } catch {
        /* ignore corrupt legacy workspace */
      }
    }

    const rawMaviRecords = storage.getItem("gitpulse.mavi.threads.v1");
    const rawMaviPanes = storage.getItem("gitpulse.mavi.panes");
    const rawMaviUnsent = storage.getItem("gitpulse.mavi.unsent");
    const mavi: MaviStateSlice = {};
    let hasMavi = false;
    if (rawMaviRecords) {
      try {
        mavi.records = JSON.parse(rawMaviRecords);
        hasMavi = true;
      } catch {
        /* ignore */
      }
    }
    if (rawMaviPanes) {
      try {
        mavi.panes = JSON.parse(rawMaviPanes);
        hasMavi = true;
      } catch {
        /* ignore */
      }
    }
    if (rawMaviUnsent) {
      try {
        mavi.unsent = JSON.parse(rawMaviUnsent);
        hasMavi = true;
      } catch {
        /* ignore */
      }
    }
    if (hasMavi) {
      payload.mavi = mavi;
      hasAny = true;
    }

    return hasAny ? payload : null;
  } catch {
    return null;
  }
}

/**
 * Hydrates this window from Rust's `WindowStateHub` in one IPC round trip and
 * subscribes to ordered `window-state-delta` broadcasts. Idempotent.
 */
export function hydrateWindowStateHub(): Promise<WindowStateSnapshot | null> {
  if (customBridge) {
    if (!customBridge.isActive()) return Promise.resolve(null);
  } else {
    if (!isTauri()) return Promise.resolve(null);
    hubBooted = true;
  }
  if (hydrationPromise) return hydrationPromise;

  hydrationPromise = (async () => {
    buffering = true;
    bufferedDeltas.length = 0;
    try {
      cachedLabel = await resolveWindowLabel();
      unlistenDelta = await listenDelta((event) => {
        const delta = event?.payload;
        if (!delta || typeof delta.revision !== "number") return;
        if (buffering) {
          bufferedDeltas.push(delta);
        } else {
          applyDeltaOrdered(delta);
        }
      });

      let snapshot = customBridge
        ? await customBridge.call<WindowStateSnapshot>("cmd_sync_snapshot")
        : await invoke<WindowStateSnapshot>("cmd_sync_snapshot");
      if (snapshot && !snapshot.migratedLegacy) {
        const legacy = readLegacyLocalStorage();
        if (legacy) {
          try {
            snapshot = customBridge
              ? await customBridge.call<WindowStateSnapshot>("cmd_sync_migrate_legacy", {
                  payload: legacy,
                })
              : await invoke<WindowStateSnapshot>("cmd_sync_migrate_legacy", {
                  payload: legacy,
                });
          } catch {
            /* keep initial snapshot if migration fails */
          }
        }
      }

      hydratedSnapshot = snapshot;
      lastAppliedRevision = snapshot.revision;
      for (const listener of snapshotListeners) {
        try {
          listener(snapshot);
        } catch {
          /* isolate store listener errors */
        }
      }

      buffering = false;
      bufferedDeltas.sort((a, b) => a.revision - b.revision);
      for (const delta of bufferedDeltas) {
        applyDeltaOrdered(delta);
      }
      bufferedDeltas.length = 0;
      return hydratedSnapshot;
    } catch {
      buffering = false;
      bufferedDeltas.length = 0;
      return null;
    }
  })();

  return hydrationPromise;
}

export async function syncSetTheme(preference: HubThemePreference): Promise<WindowStateDelta | null> {
  if (!isBridgeActive()) return null;
  try {
    const delta = customBridge
      ? await customBridge.call<WindowStateDelta>("cmd_sync_set_theme", { preference })
      : await invoke<WindowStateDelta>("cmd_sync_set_theme", { preference });
    applyDeltaOrdered(delta);
    return delta;
  } catch {
    return null;
  }
}

export async function syncSetKeymap(keymap: unknown): Promise<WindowStateDelta | null> {
  if (!isBridgeActive()) return null;
  try {
    const delta = customBridge
      ? await customBridge.call<WindowStateDelta>("cmd_sync_set_keymap", { keymap })
      : await invoke<WindowStateDelta>("cmd_sync_set_keymap", { keymap });
    applyDeltaOrdered(delta);
    return delta;
  } catch {
    return null;
  }
}

export async function syncUpdateWorkspace(
  workspace: unknown,
  bumpEpoch = true,
): Promise<WindowStateDelta | null> {
  if (!isBridgeActive()) return null;
  try {
    const delta = customBridge
      ? await customBridge.call<WindowStateDelta>("cmd_sync_update_workspace", {
          workspace,
          bumpEpoch,
        })
      : await invoke<WindowStateDelta>("cmd_sync_update_workspace", {
          workspace,
          bumpEpoch,
        });
    applyDeltaOrdered(delta);
    return delta;
  } catch {
    return null;
  }
}

export async function syncTerminalSlot(op: TerminalSlotOp): Promise<TerminalSlotResponse | null> {
  if (!isBridgeActive()) return null;
  const response = customBridge
    ? await customBridge.call<TerminalSlotResponse>("cmd_sync_terminal_slot", { op })
    : await invoke<TerminalSlotResponse>("cmd_sync_terminal_slot", { op });
  if (response.status === "ok") {
    applyDeltaOrdered(response.delta);
  }
  return response;
}

export async function syncSetEditorDrafts(
  repo: string,
  owner: string,
  paths: readonly string[],
): Promise<WindowStateDelta | null> {
  if (!isBridgeActive()) return null;
  try {
    const delta = customBridge
      ? await customBridge.call<WindowStateDelta>("cmd_sync_set_editor_drafts", {
          repo,
          owner,
          paths: [...paths],
        })
      : await invoke<WindowStateDelta>("cmd_sync_set_editor_drafts", {
          repo,
          owner,
          paths: [...paths],
        });
    applyDeltaOrdered(delta);
    return delta;
  } catch {
    return null;
  }
}

export async function syncSetMaviState(patch: MaviStateSlice): Promise<WindowStateDelta | null> {
  if (!isBridgeActive()) return null;
  try {
    const delta = customBridge
      ? await customBridge.call<WindowStateDelta>("cmd_sync_set_mavi_state", { patch })
      : await invoke<WindowStateDelta>("cmd_sync_set_mavi_state", { patch });
    applyDeltaOrdered(delta);
    return delta;
  } catch {
    return null;
  }
}

/** Test-only hook to install a mock IPC/event bridge and reset hub state. */
export function setWindowStateBridgeForTests(custom: WindowStateBridge | null): void {
  if (unlistenDelta) {
    try {
      unlistenDelta();
    } catch {
      /* ignore */
    }
    unlistenDelta = null;
  }
  customBridge = custom;
  hubBooted = false;
  cachedLabel = "main";
  hydratedSnapshot = null;
  lastAppliedRevision = -1;
  hydrationPromise = null;
  buffering = false;
  bufferedDeltas.length = 0;
}
