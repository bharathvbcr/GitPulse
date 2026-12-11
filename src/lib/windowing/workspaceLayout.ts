import { isTauri } from "../platform";
import {
  isPopoutSurfaceKind,
  POPOUT_SURFACES,
  type PopoutSurfaceKind,
  type PopoutTarget,
} from "./popout";

export const MAX_DETACHED_PANES = 3;
export const MIN_PANE_RATIO = 0.15;

export const SAVED_WORKSPACES_STORAGE_KEY = "waylode.detachedWorkspaces.v1";
export const ACTIVE_WORKSPACES_STORAGE_KEY = "waylode.activeDetachedWorkspaces.v1";
export const WORKSPACE_COMMAND_CHANNEL = "waylode-detached-workspace-cmd";
export const WORKSPACE_APPEND_EVENT = "waylode:workspace-append-pane";
export const POP_BACK_TO_MAIN_EVENT = "waylode:pop-back-to-main";
export const WORKSPACE_LAYOUT_CHANGE_EVENT = "waylode:workspace-layout-change";
export const WORKSPACE_OVERLAY_CHANGE_EVENT = "waylode:workspace-overlay-change";

const ACTIVE_TTL_MS = 120_000;

export interface DetachedPaneSpec {
  id: string;
  surface: PopoutSurfaceKind;
  filePath?: string | null;
  threadKey?: string | null;
}

export interface DetachedWorkspaceLayout {
  id: string;
  name: string;
  repoPath: string | null;
  panes: DetachedPaneSpec[];
  ratios: number[];
  updatedAt: number;
}

export interface ActiveWorkspaceEntry {
  windowLabel: string;
  layoutId: string;
  name: string;
  repoPath: string | null;
  paneCount: number;
  surfaces: PopoutSurfaceKind[];
  updatedAt: number;
}

export interface AppendPaneCommand {
  targetWindowLabel: string;
  surface: PopoutSurfaceKind;
  repoPath?: string | null;
  filePath?: string | null;
  threadKey?: string | null;
}

export interface PopBackToMainPayload {
  surface: PopoutSurfaceKind;
  repoPath: string | null;
  filePath?: string | null;
  threadKey?: string | null;
}

interface PersistedWorkspaceStore {
  version: 1;
  byRepo: Record<string, DetachedWorkspaceLayout[]>;
}

let paneSeq = 0;
let layoutSeq = 0;

export function nextPaneId(): string {
  paneSeq += 1;
  return `pane-${Date.now().toString(36)}-${paneSeq}`;
}

export function nextLayoutId(): string {
  layoutSeq += 1;
  return `ws-${Date.now().toString(36)}-${layoutSeq}`;
}

export function repoStorageKey(repoPath: string | null | undefined): string {
  const trimmed = repoPath?.trim();
  return trimmed ? trimmed : "__global__";
}

export function equalizeRatios(count: number): number[] {
  const safeCount = Math.max(1, Math.min(MAX_DETACHED_PANES, Math.floor(count)));
  const each = 1 / safeCount;
  return Array.from({ length: safeCount }, () => each);
}

export function normalizeRatios(ratios: readonly number[], count: number): number[] {
  const safeCount = Math.max(1, Math.min(MAX_DETACHED_PANES, Math.floor(count)));
  if (safeCount === 1) return [1];
  if (ratios.length !== safeCount) return equalizeRatios(safeCount);

  const weights = ratios.map((r) => (Number.isFinite(r) && r > 0 ? r : 1 / safeCount));
  const initialSum = weights.reduce((acc, value) => acc + value, 0);
  if (!Number.isFinite(initialSum) || initialSum <= 0) return equalizeRatios(safeCount);

  const result = weights.map((value) => value / initialSum);
  const locked = new Array<boolean>(safeCount).fill(false);

  // Iteratively lock any pane below MIN_PANE_RATIO and rescale remaining panes
  // so every pane strictly satisfies >= MIN_PANE_RATIO and sum === 1.
  for (let pass = 0; pass < safeCount; pass += 1) {
    let newlyLocked = false;
    for (let i = 0; i < safeCount; i += 1) {
      if (!locked[i] && result[i] < MIN_PANE_RATIO) {
        result[i] = MIN_PANE_RATIO;
        locked[i] = true;
        newlyLocked = true;
      }
    }
    if (!newlyLocked) break;
    const lockedCount = locked.filter(Boolean).length;
    const remainingBudget = Math.max(0, 1 - lockedCount * MIN_PANE_RATIO);
    const unlockedSum = result.reduce((acc, value, i) => (locked[i] ? acc : acc + value), 0);
    if (unlockedSum <= 0) return equalizeRatios(safeCount);
    for (let i = 0; i < safeCount; i += 1) {
      if (!locked[i]) {
        result[i] = (result[i] / unlockedSum) * remainingBudget;
      }
    }
  }
  return result;
}

export function resizeAdjacentPanes(
  ratios: readonly number[],
  splitterIndex: number,
  deltaRatio: number,
): number[] {
  const normalized = normalizeRatios(ratios, ratios.length);
  if (splitterIndex < 0 || splitterIndex >= normalized.length - 1) return normalized;
  if (!Number.isFinite(deltaRatio) || deltaRatio === 0) return normalized;

  const left = normalized[splitterIndex];
  const right = normalized[splitterIndex + 1];
  const pairTotal = left + right;
  const maxLeft = Math.max(MIN_PANE_RATIO, pairTotal - MIN_PANE_RATIO);
  const nextLeft = Math.min(maxLeft, Math.max(MIN_PANE_RATIO, left + deltaRatio));
  const nextRight = pairTotal - nextLeft;

  const next = [...normalized];
  next[splitterIndex] = nextLeft;
  next[splitterIndex + 1] = nextRight;
  return normalizeRatios(next, next.length);
}

export function createSinglePaneLayout(
  surface: PopoutSurfaceKind,
  repoPath: string | null,
  options: {
    id?: string;
    name?: string;
    filePath?: string | null;
    threadKey?: string | null;
  } = {},
): DetachedWorkspaceLayout {
  const spec = POPOUT_SURFACES[surface];
  return {
    id: options.id ?? nextLayoutId(),
    name: options.name ?? spec.label,
    repoPath: repoPath?.trim() || null,
    panes: [
      {
        id: nextPaneId(),
        surface,
        ...(options.filePath ? { filePath: options.filePath } : {}),
        ...(options.threadKey ? { threadKey: options.threadKey } : {}),
      },
    ],
    ratios: [1],
    updatedAt: Date.now(),
  };
}

export function addPaneToLayout(
  layout: DetachedWorkspaceLayout,
  surface: PopoutSurfaceKind,
  options: { filePath?: string | null; threadKey?: string | null } = {},
): DetachedWorkspaceLayout | null {
  if (layout.panes.length >= MAX_DETACHED_PANES) return null;
  const nextPane: DetachedPaneSpec = {
    id: nextPaneId(),
    surface,
    ...(options.filePath ? { filePath: options.filePath } : {}),
    ...(options.threadKey ? { threadKey: options.threadKey } : {}),
  };
  const panes = [...layout.panes, nextPane];
  return {
    ...layout,
    panes,
    ratios: equalizeRatios(panes.length),
    updatedAt: Date.now(),
  };
}

export function removePaneFromLayout(
  layout: DetachedWorkspaceLayout,
  paneId: string,
): DetachedWorkspaceLayout | null {
  const index = layout.panes.findIndex((pane) => pane.id === paneId);
  if (index === -1) return layout;
  const panes = layout.panes.filter((pane) => pane.id !== paneId);
  if (panes.length === 0) return null;
  const remainingRatios = layout.ratios.filter((_, i) => i !== index);
  return {
    ...layout,
    panes,
    ratios: normalizeRatios(remainingRatios, panes.length),
    updatedAt: Date.now(),
  };
}

export function switchPaneSurface(
  layout: DetachedWorkspaceLayout,
  paneId: string,
  surface: PopoutSurfaceKind,
  options: { filePath?: string | null; threadKey?: string | null } = {},
): DetachedWorkspaceLayout {
  return {
    ...layout,
    panes: layout.panes.map((pane) =>
      pane.id === paneId
        ? {
            id: pane.id,
            surface,
            ...(options.filePath ? { filePath: options.filePath } : {}),
            ...(options.threadKey ? { threadKey: options.threadKey } : {}),
          }
        : pane,
    ),
    updatedAt: Date.now(),
  };
}

export function sanitizeLayout(raw: unknown): DetachedWorkspaceLayout | null {
  if (!raw || typeof raw !== "object") return null;
  const candidate = raw as Record<string, unknown>;
  const id = typeof candidate.id === "string" && candidate.id.trim() ? candidate.id.trim() : null;
  const name = typeof candidate.name === "string" && candidate.name.trim() ? candidate.name.trim() : "Workspace";
  const repoPath =
    typeof candidate.repoPath === "string" && candidate.repoPath.trim()
      ? candidate.repoPath.trim()
      : null;
  if (!id || !Array.isArray(candidate.panes)) return null;

  const panes: DetachedPaneSpec[] = [];
  for (const item of candidate.panes) {
    if (panes.length >= MAX_DETACHED_PANES) break;
    if (!item || typeof item !== "object") continue;
    const p = item as Record<string, unknown>;
    if (typeof p.surface !== "string" || !isPopoutSurfaceKind(p.surface)) continue;
    const paneId = typeof p.id === "string" && p.id.trim() ? p.id.trim() : nextPaneId();
    const spec: DetachedPaneSpec = { id: paneId, surface: p.surface };
    if (typeof p.filePath === "string" && p.filePath.trim()) spec.filePath = p.filePath.trim();
    if (typeof p.threadKey === "string" && p.threadKey.trim()) spec.threadKey = p.threadKey.trim();
    panes.push(spec);
  }
  if (panes.length === 0) return null;

  const rawRatios = Array.isArray(candidate.ratios)
    ? candidate.ratios.filter((v): v is number => typeof v === "number")
    : [];
  const updatedAt =
    typeof candidate.updatedAt === "number" && Number.isFinite(candidate.updatedAt)
      ? candidate.updatedAt
      : Date.now();

  return {
    id,
    name,
    repoPath,
    panes,
    ratios: normalizeRatios(rawRatios, panes.length),
    updatedAt,
  };
}

function readStorage(storage?: Pick<Storage, "getItem">): PersistedWorkspaceStore {
  const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : undefined);
  if (!store) return { version: 1, byRepo: {} };
  try {
    const raw = store.getItem(SAVED_WORKSPACES_STORAGE_KEY);
    if (!raw) return { version: 1, byRepo: {} };
    const parsed = JSON.parse(raw) as Partial<PersistedWorkspaceStore>;
    if (!parsed || typeof parsed !== "object" || !parsed.byRepo || typeof parsed.byRepo !== "object") {
      return { version: 1, byRepo: {} };
    }
    const byRepo: Record<string, DetachedWorkspaceLayout[]> = {};
    for (const [key, list] of Object.entries(parsed.byRepo)) {
      if (!Array.isArray(list)) continue;
      const sanitized = list
        .map((item) => sanitizeLayout(item))
        .filter((item): item is DetachedWorkspaceLayout => item !== null);
      if (sanitized.length > 0) byRepo[key] = sanitized;
    }
    return { version: 1, byRepo };
  } catch {
    return { version: 1, byRepo: {} };
  }
}

function writeStorage(data: PersistedWorkspaceStore, storage?: Pick<Storage, "setItem">): void {
  const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : undefined);
  if (!store) return;
  try {
    store.setItem(SAVED_WORKSPACES_STORAGE_KEY, JSON.stringify(data));
  } catch {
    // Ignore quota or unavailable storage in restricted contexts.
  }
}

export function listSavedWorkspaces(
  repoPath: string | null,
  storage?: Pick<Storage, "getItem">,
): DetachedWorkspaceLayout[] {
  const data = readStorage(storage);
  const list = data.byRepo[repoStorageKey(repoPath)] ?? [];
  return [...list].sort((a, b) => b.updatedAt - a.updatedAt);
}

export function getSavedWorkspace(
  layoutId: string,
  repoPath?: string | null,
  storage?: Pick<Storage, "getItem">,
): DetachedWorkspaceLayout | null {
  const data = readStorage(storage);
  if (repoPath !== undefined) {
    const inRepo = (data.byRepo[repoStorageKey(repoPath)] ?? []).find((l) => l.id === layoutId);
    if (inRepo) return inRepo;
  }
  for (const list of Object.values(data.byRepo)) {
    const match = list.find((l) => l.id === layoutId);
    if (match) return match;
  }
  return null;
}

export function saveWorkspaceLayout(
  layout: DetachedWorkspaceLayout,
  storage?: Pick<Storage, "getItem" | "setItem">,
): DetachedWorkspaceLayout {
  const sanitized = sanitizeLayout({ ...layout, updatedAt: Date.now() });
  if (!sanitized) {
    throw new Error("Cannot save an empty detached workspace layout.");
  }
  const data = readStorage(storage);
  const key = repoStorageKey(sanitized.repoPath);
  const existing = data.byRepo[key] ?? [];
  const nextList = [sanitized, ...existing.filter((item) => item.id !== sanitized.id)].slice(0, 20);
  data.byRepo[key] = nextList;
  writeStorage(data, storage);
  return sanitized;
}

export function deleteSavedWorkspace(
  layoutId: string,
  repoPath?: string | null,
  storage?: Pick<Storage, "getItem" | "setItem">,
): void {
  const data = readStorage(storage);
  if (repoPath !== undefined) {
    const key = repoStorageKey(repoPath);
    if (data.byRepo[key]) {
      data.byRepo[key] = data.byRepo[key].filter((l) => l.id !== layoutId);
      if (data.byRepo[key].length === 0) delete data.byRepo[key];
    }
  } else {
    for (const key of Object.keys(data.byRepo)) {
      data.byRepo[key] = data.byRepo[key].filter((l) => l.id !== layoutId);
      if (data.byRepo[key].length === 0) delete data.byRepo[key];
    }
  }
  writeStorage(data, storage);
}

export function loadInitialWorkspaceLayout(
  target: PopoutTarget,
  storage?: Pick<Storage, "getItem">,
): DetachedWorkspaceLayout {
  if (target.kind === "workspace") {
    if (target.layoutId) {
      const saved = getSavedWorkspace(target.layoutId, target.repoPath, storage);
      if (saved) return saved;
    }
    const recent = listSavedWorkspaces(target.repoPath, storage)[0];
    if (recent) return recent;
    return createSinglePaneLayout("diff", target.repoPath, {
      id: target.layoutId,
      name: "Workspace",
    });
  }
  return createSinglePaneLayout(target.kind, target.repoPath, {
    filePath: target.filePath,
    threadKey: target.threadKey,
  });
}

function readActiveRegistry(storage?: Pick<Storage, "getItem">): ActiveWorkspaceEntry[] {
  const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : undefined);
  if (!store) return [];
  try {
    const raw = store.getItem(ACTIVE_WORKSPACES_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const now = Date.now();
    return parsed.filter(
      (entry): entry is ActiveWorkspaceEntry =>
        !!entry &&
        typeof entry === "object" &&
        typeof entry.windowLabel === "string" &&
        typeof entry.layoutId === "string" &&
        typeof entry.paneCount === "number" &&
        typeof entry.updatedAt === "number" &&
        now - entry.updatedAt <= ACTIVE_TTL_MS,
    );
  } catch {
    return [];
  }
}

function writeActiveRegistry(
  entries: ActiveWorkspaceEntry[],
  storage?: Pick<Storage, "setItem">,
): void {
  const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : undefined);
  if (!store) return;
  try {
    store.setItem(ACTIVE_WORKSPACES_STORAGE_KEY, JSON.stringify(entries));
  } catch {
    // Ignore storage failures.
  }
}

export function registerActiveWorkspace(
  entry: Omit<ActiveWorkspaceEntry, "updatedAt">,
  storage?: Pick<Storage, "getItem" | "setItem">,
): void {
  const entries = readActiveRegistry(storage).filter((item) => item.windowLabel !== entry.windowLabel);
  entries.push({ ...entry, updatedAt: Date.now() });
  writeActiveRegistry(entries, storage);
}

export function unregisterActiveWorkspace(
  windowLabel: string,
  storage?: Pick<Storage, "getItem" | "setItem">,
): void {
  const entries = readActiveRegistry(storage).filter((item) => item.windowLabel !== windowLabel);
  writeActiveRegistry(entries, storage);
}

export function listActiveWorkspaces(
  repoPath?: string | null,
  storage?: Pick<Storage, "getItem">,
): ActiveWorkspaceEntry[] {
  const entries = readActiveRegistry(storage).sort((a, b) => b.updatedAt - a.updatedAt);
  if (!repoPath) return entries;
  const trimmed = repoPath.trim();
  return entries.sort((a, b) => {
    const aMatch = a.repoPath === trimmed ? 1 : 0;
    const bMatch = b.repoPath === trimmed ? 1 : 0;
    if (aMatch !== bMatch) return bMatch - aMatch;
    return b.updatedAt - a.updatedAt;
  });
}

export async function appendPaneToActiveWorkspace(command: AppendPaneCommand): Promise<boolean> {
  let sent = false;
  if (isTauri()) {
    try {
      const { emitTo } = await import("@tauri-apps/api/event");
      await emitTo(command.targetWindowLabel, WORKSPACE_APPEND_EVENT, command);
      sent = true;
    } catch {
      // Fall through to BroadcastChannel fallback.
    }
  }
  if (typeof BroadcastChannel !== "undefined") {
    try {
      const channel = new BroadcastChannel(WORKSPACE_COMMAND_CHANNEL);
      channel.postMessage(command);
      channel.close();
      sent = true;
    } catch {
      // Ignore unsupported BroadcastChannel contexts.
    }
  }
  return sent;
}

export async function emitPopBackToMain(payload: PopBackToMainPayload): Promise<boolean> {
  if (isTauri()) {
    try {
      const { emitTo } = await import("@tauri-apps/api/event");
      await emitTo("main", POP_BACK_TO_MAIN_EVENT, payload);
      const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
      const mainWin = await WebviewWindow.getByLabel("main");
      await mainWin?.setFocus();
      return true;
    } catch {
      return false;
    }
  }
  if (typeof BroadcastChannel !== "undefined") {
    try {
      const channel = new BroadcastChannel(POP_BACK_TO_MAIN_EVENT);
      channel.postMessage(payload);
      channel.close();
      return true;
    } catch {
      return false;
    }
  }
  return false;
}

export function notifyWorkspaceLayoutChange(reason: "drag" | "resize" | "panes" = "resize"): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent(WORKSPACE_LAYOUT_CHANGE_EVENT, { detail: { reason } }));
}

export function notifyWorkspaceOverlayChange(open: boolean): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent(WORKSPACE_OVERLAY_CHANGE_EVENT, { detail: { open } }));
}
