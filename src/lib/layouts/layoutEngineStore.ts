import { get, writable, type Readable } from "svelte/store";
import { listen } from "@tauri-apps/api/event";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { browserStorage, type StorageLike } from "../repos/persist";
import type {
  ExecutablePaneAction,
  LayoutApplyResult,
  LayoutDocument,
  LayoutListResult,
  LayoutRef,
  LayoutSource,
  RepoLayoutPreview,
  UserLayoutEntry,
} from "./types";

export const ACTIVE_LAYOUT_STORAGE_KEY = "waylode_active_split_layout_v1";
export const LAYOUT_CHANGED_EVENT = "waylode:layout-changed";

export interface PendingLayoutConsent {
  readonly repoPath: string;
  readonly layoutName: string;
  readonly file: string;
  readonly sha256: string;
  readonly content: string;
  readonly reason: string;
  readonly actions: readonly ExecutablePaneAction[];
}

export interface LayoutEngineState {
  readonly userLayouts: readonly UserLayoutEntry[];
  readonly repoPreview: RepoLayoutPreview | null;
  readonly activeLayout: LayoutDocument | null;
  readonly activeLayoutRef: LayoutRef | null;
  readonly pendingConsent: PendingLayoutConsent | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly lastRepoPath: string | null;
}

interface PersistedActiveLayout {
  readonly layout: LayoutDocument;
  readonly ref: LayoutRef;
}

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
type Listen = (event: string, handler: (event: { payload: unknown }) => void) => Promise<() => void>;

export interface LayoutEngineStoreDeps {
  invoke?: Invoke;
  storage?: StorageLike | null;
  listenFn?: Listen;
  isDesktop?: () => boolean;
}

function readPersistedActive(storage: StorageLike | null): PersistedActiveLayout | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(ACTIVE_LAYOUT_STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const rec = parsed as Record<string, unknown>;
    const ref = rec.ref as Record<string, unknown> | undefined;
    const layout = rec.layout as Record<string, unknown> | undefined;
    if (
      !ref ||
      (ref.source !== "user" && ref.source !== "repo") ||
      typeof ref.name !== "string" ||
      !ref.name.trim() ||
      !layout ||
      typeof layout.name !== "string" ||
      typeof layout.schema !== "string" ||
      !layout.root ||
      typeof layout.root !== "object"
    ) {
      return null;
    }
    return {
      ref: { source: ref.source, name: ref.name },
      layout: layout as unknown as LayoutDocument,
    };
  } catch {
    return null;
  }
}

function writePersistedActive(storage: StorageLike | null, active: PersistedActiveLayout | null): void {
  if (!storage) return;
  try {
    if (active === null) {
      storage.removeItem(ACTIVE_LAYOUT_STORAGE_KEY);
    } else {
      storage.setItem(ACTIVE_LAYOUT_STORAGE_KEY, JSON.stringify(active));
    }
  } catch {
    /* ignore quota / private-mode failures */
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export interface LayoutEngineStore extends Readable<LayoutEngineState> {
  refresh(repoPath?: string | null): Promise<LayoutListResult | null>;
  previewRepoLayouts(repoPath: string): Promise<RepoLayoutPreview | null>;
  approveRepoLayout(repoPath: string, content: string): Promise<string | null>;
  applyLayout(
    source: LayoutSource,
    layoutName: string,
    repoPath?: string | null,
  ): Promise<LayoutApplyResult | null>;
  openConsentPreview(repoPath: string, layoutName: string): Promise<PendingLayoutConsent | null>;
  approveAndApplyPending(): Promise<LayoutApplyResult | null>;
  dismissConsent(): void;
  clearActiveLayout(): void;
  setActiveLayoutLocally(layout: LayoutDocument, ref: LayoutRef): void;
  syncFromStorage(): void;
}

export function createLayoutEngineStore(deps: LayoutEngineStoreDeps = {}): LayoutEngineStore {
  const invoke: Invoke = deps.invoke ?? defaultInvoke;
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;
  const isDesktop = deps.isDesktop ?? isTauri;
  const listenFn: Listen = deps.listenFn ?? listen;

  const initialActive = readPersistedActive(storage);
  const state = writable<LayoutEngineState>({
    userLayouts: [],
    repoPreview: null,
    activeLayout: initialActive?.layout ?? null,
    activeLayoutRef: initialActive?.ref ?? null,
    pendingConsent: null,
    loading: false,
    error: null,
    lastRepoPath: null,
  });

  function setActive(layout: LayoutDocument | null, ref: LayoutRef | null) {
    writePersistedActive(storage, layout && ref ? { layout, ref } : null);
    state.update((s) => ({
      ...s,
      activeLayout: layout,
      activeLayoutRef: ref,
      pendingConsent: layout ? null : s.pendingConsent,
      error: null,
    }));
  }

  function syncFromStorage() {
    const restored = readPersistedActive(storage);
    state.update((s) => ({
      ...s,
      activeLayout: restored?.layout ?? null,
      activeLayoutRef: restored?.ref ?? null,
    }));
  }

  async function refresh(repoPath?: string | null): Promise<LayoutListResult | null> {
    const resolvedRepo = repoPath !== undefined ? repoPath : get(state).lastRepoPath;
    state.update((s) => ({ ...s, loading: true, error: null, lastRepoPath: resolvedRepo ?? null }));
    try {
      const result = await invoke<LayoutListResult>("cmd_list_layouts", {
        repoPath: resolvedRepo ?? null,
      });
      state.update((s) => ({
        ...s,
        userLayouts: result.user_layouts,
        repoPreview: result.repo_preview,
        loading: false,
        error: null,
      }));
      return result;
    } catch (error) {
      state.update((s) => ({ ...s, loading: false, error: errorMessage(error) }));
      return null;
    }
  }

  async function previewRepoLayouts(repoPath: string): Promise<RepoLayoutPreview | null> {
    try {
      const preview = await invoke<RepoLayoutPreview | null>("cmd_preview_repo_layouts", {
        repoPath,
      });
      state.update((s) => ({ ...s, repoPreview: preview, error: null, lastRepoPath: repoPath }));
      return preview;
    } catch (error) {
      state.update((s) => ({ ...s, error: errorMessage(error) }));
      return null;
    }
  }

  async function approveRepoLayout(repoPath: string, content: string): Promise<string | null> {
    try {
      const sha256 = await invoke<string>("cmd_approve_repo_layout", { repoPath, content });
      await refresh(repoPath);
      return sha256;
    } catch (error) {
      state.update((s) => ({ ...s, error: errorMessage(error) }));
      return null;
    }
  }

  async function applyLayout(
    source: LayoutSource,
    layoutName: string,
    repoPath?: string | null,
  ): Promise<LayoutApplyResult | null> {
    const resolvedRepo = repoPath !== undefined ? repoPath : get(state).lastRepoPath;
    state.update((s) => ({ ...s, error: null }));
    try {
      const result = await invoke<LayoutApplyResult>("cmd_apply_layout", {
        source,
        layoutName,
        repoPath: resolvedRepo ?? null,
      });
      const { verdict, layout } = result;
      if (verdict.status === "allowed_structural" || verdict.status === "allowed_approved") {
        setActive(layout, { source, name: layout.name });
      } else if (verdict.status === "requires_consent") {
        const preview = resolvedRepo ? await previewRepoLayouts(resolvedRepo) : get(state).repoPreview;
        state.update((s) => ({
          ...s,
          pendingConsent: {
            repoPath: resolvedRepo ?? "",
            layoutName: layout.name,
            file: preview?.file ?? ".gitpulse/layouts.json",
            sha256: verdict.sha256,
            content: preview?.content ?? "",
            reason: verdict.reason,
            actions: verdict.actions,
          },
        }));
      } else if (verdict.status === "refused_by_gate") {
        state.update((s) => ({
          ...s,
          error: `Layout pane "${verdict.pane_id}" refused by Manvi gate: ${verdict.reason}`,
        }));
      }
      return result;
    } catch (error) {
      state.update((s) => ({ ...s, error: errorMessage(error) }));
      return null;
    }
  }

  async function openConsentPreview(
    repoPath: string,
    layoutName: string,
  ): Promise<PendingLayoutConsent | null> {
    const preview = await previewRepoLayouts(repoPath);
    if (!preview) return null;
    const doc = preview.layouts.find((item) => item.name === layoutName);
    if (!doc) return null;
    const actions: ExecutablePaneAction[] = [];
    const visit = (node: LayoutDocument["root"]) => {
      if (node.type === "split") {
        visit(node.first);
        visit(node.second);
      } else if ((node.command && node.command.length > 0) || node.agent) {
        actions.push({
          pane_id: node.id,
          argv: node.command ?? [],
          agent: node.agent ?? null,
        });
      }
    };
    visit(doc.root);
    const pending: PendingLayoutConsent = {
      repoPath,
      layoutName: doc.name,
      file: preview.file,
      sha256: preview.sha256,
      content: preview.content,
      reason:
        "Executable layout panes require byte-for-byte human consent before running commands or agents.",
      actions,
    };
    state.update((s) => ({ ...s, pendingConsent: pending, error: null }));
    return pending;
  }

  async function approveAndApplyPending(): Promise<LayoutApplyResult | null> {
    const pending = get(state).pendingConsent;
    if (!pending) return null;
    const sha = await approveRepoLayout(pending.repoPath, pending.content);
    if (!sha) return null;
    state.update((s) => ({ ...s, pendingConsent: null }));
    return applyLayout("repo", pending.layoutName, pending.repoPath);
  }

  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== ACTIVE_LAYOUT_STORAGE_KEY) return;
      syncFromStorage();
    });
  }

  if (isDesktop()) {
    try {
      const result = listenFn(LAYOUT_CHANGED_EVENT, () => {
        syncFromStorage();
        const repo = get(state).lastRepoPath;
        void refresh(repo);
      });
      if (result && typeof result.catch === "function") {
        void result.catch(() => {
          /* ignore listener setup failures in non-Tauri or test contexts */
        });
      }
    } catch {
      /* ignore listener setup failures in non-Tauri or test contexts */
    }
  }

  return {
    subscribe: state.subscribe,
    refresh,
    previewRepoLayouts,
    approveRepoLayout,
    applyLayout,
    openConsentPreview,
    approveAndApplyPending,
    dismissConsent: () => state.update((s) => ({ ...s, pendingConsent: null })),
    clearActiveLayout: () => setActive(null, null),
    setActiveLayoutLocally: (layout, ref) => setActive(layout, ref),
    syncFromStorage,
  };
}

export const layoutEngineStore: LayoutEngineStore = createLayoutEngineStore();
