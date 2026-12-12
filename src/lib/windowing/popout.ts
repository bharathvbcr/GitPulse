import { isTauri } from "../platform";
import { clampToMonitors, type MonitorArea, type WindowRect } from "../desktop/windowState";
import { normalizeRepoPath } from "../repos/paths";
import {
  DETACHED_WINDOW_BOUNDS_EVENT,
  DETACHED_WINDOW_CLOSED_EVENT,
  type PersistedDetachedWindow,
} from "../repos/persist";
import { repoStore } from "../stores/repoStore";

export type PopoutKind = "diff" | "terminal";
export { DETACHED_WINDOW_BOUNDS_EVENT, DETACHED_WINDOW_CLOSED_EVENT };

export interface DetachedWindowBoundsEvent {
  id: string;
  kind: PopoutKind;
  repoPath: string | null;
  bounds: WindowRect;
}

export interface DetachedWindowClosedEvent {
  id: string;
}

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  reason?: string;
}

let popoutCounter = 0;

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (rawKind !== "diff" && rawKind !== "terminal") return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  return { kind: rawKind, repoPath };
}

export function buildPopoutUrl(kind: PopoutKind, repoPath: string | null, baseHref?: string): string {
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", kind);
  if (repoPath && repoPath.trim()) {
    url.searchParams.set("repo", repoPath.trim());
  } else {
    url.searchParams.delete("repo");
  }
  return url.toString();
}

export function popoutWindowTitle(kind: PopoutKind, repoPath: string | null): string {
  const base = kind === "diff" ? "Waylode Diff" : "Waylode Terminal";
  if (!repoPath) return base;
  const leaf = repoPath.split(/[\\/]/).filter(Boolean).pop();
  return leaf ? `${base} — ${leaf}` : base;
}

export interface PopoutWebviewOptions {
  url: string;
  title: string;
  width: number;
  height: number;
  bounds?: WindowRect;
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  /** Optional stable window label to reuse (for example when restoring a persisted window). */
  id?: string;
  /** Optional initial physical bounds applied after the Tauri window is created. */
  bounds?: WindowRect;
  /** Set to false when restoring already-persisted windows so registration is skipped. */
  register?: boolean;
  /** Optional hook overriding default registration in `repoStore`. */
  onOpened?: (entry: PersistedDetachedWindow) => void;
  createWebviewWindow?: (
    label: string,
    options: PopoutWebviewOptions,
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const providedId = deps.id?.trim();
  const label = providedId || `waylode-popout-${kind}-${Date.now().toString(36)}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref);
  const title = popoutWindowTitle(kind, repoPath);
  const inTauri = deps.tauri ?? isTauri();
  const defaultWidth = kind === "diff" ? 1180 : 960;
  const defaultHeight = kind === "diff" ? 820 : 620;
  const bounds = deps.bounds;

  const registerOpened = () => {
    if (deps.register === false) return;
    const entry: PersistedDetachedWindow = {
      id: label,
      kind,
      repoPath: repoPath ? normalizeRepoPath(repoPath) : null,
      ...(bounds ? { bounds } : {}),
    };
    try {
      if (deps.onOpened) {
        deps.onOpened(entry);
      } else {
        repoStore.registerDetachedWindow(entry);
      }
    } catch {
      /* persistence failure must not report an already-opened window as failed */
    }
  };

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width: bounds?.width ?? defaultWidth,
          height: bounds?.height ?? defaultHeight,
          ...(bounds ? { bounds } : {}),
        });
      } else {
        const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
        const win = new WebviewWindow(label, {
          url,
          title,
          width: defaultWidth,
          height: defaultHeight,
        });
        await new Promise<void>((resolve, reject) => {
          void win.once("tauri://created", () => resolve());
          void win.once("tauri://error", (err) => reject(err));
        });
        if (bounds) {
          try {
            const { PhysicalPosition, PhysicalSize } = await import("@tauri-apps/api/dpi");
            if (typeof win.setSize === "function") {
              await win.setSize(new PhysicalSize(bounds.width, bounds.height));
            }
            if (typeof win.setPosition === "function") {
              await win.setPosition(new PhysicalPosition(bounds.x, bounds.y));
            }
            if (bounds.maximized && typeof win.maximize === "function") {
              await win.maximize();
            }
          } catch {
            /* best-effort physical geometry apply after window creation */
          }
        }
      }
      registerOpened();
      return { opened: true, mode: "tauri", label, url };
    } catch (err) {
      return {
        opened: false,
        mode: "tauri",
        label,
        url,
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // Outside Tauri a popout opens only through an injected opener. There is no
  // `window.open` fallback: in a webview it can navigate the app shell itself
  // (see src/lib/desktop/openExternal.test.ts), so without one the popout
  // reports itself unavailable below.
  const openBrowser = deps.openBrowserWindow ?? null;

  if (openBrowser) {
    try {
      const opened = openBrowser(url, label);
      if (opened !== null) {
        registerOpened();
        return { opened: true, mode: "browser", label, url };
      }
      return {
        opened: false,
        mode: "browser",
        label,
        url,
        reason: "Browser blocked the popout window.",
      };
    } catch (err) {
      return {
        opened: false,
        mode: "browser",
        label,
        url,
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  return {
    opened: false,
    mode: "unavailable",
    label,
    url,
    reason: "Windowing is unavailable in this environment.",
  };
}

export interface PopoutSyncWindowLike {
  readonly label: string;
  outerSize(): Promise<{ width: number; height: number }>;
  outerPosition(): Promise<{ x: number; y: number }>;
  isMaximized(): Promise<boolean>;
  onMoved(handler: () => void): Promise<() => void>;
  onResized(handler: () => void): Promise<() => void>;
  onCloseRequested(handler: () => void | Promise<void>): Promise<() => void>;
}

export interface PopoutSyncDeps {
  tauri?: boolean;
  debounceMs?: number;
  getWindow?: () => PopoutSyncWindowLike;
  emitToMain?: <T>(event: string, payload: T) => Promise<void>;
}

/**
 * Installs debounced move/resize and close emitters on a detached popout window
 * so the main window remains the sole writer of `gitpulse_workspace_v1`.
 */
export async function installPopoutWindowSync(
  target: PopoutTarget,
  deps: PopoutSyncDeps = {},
): Promise<() => void> {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri) return () => {};

  const debounceMs = deps.debounceMs ?? 400;
  try {
    const win: PopoutSyncWindowLike = deps.getWindow
      ? deps.getWindow()
      : (await import("@tauri-apps/api/window")).getCurrentWindow();
    const id = typeof win.label === "string" ? win.label.trim() : "";
    if (!id || id === "main") return () => {};

    const emitToMain =
      deps.emitToMain ??
      (async <T>(event: string, payload: T) => {
        const { emitTo } = await import("@tauri-apps/api/event");
        await emitTo("main", event, payload);
      });

    let timer: ReturnType<typeof setTimeout> | undefined;
    let closed = false;

    const emitBounds = async () => {
      if (closed) return;
      try {
        const [size, position, maximized] = await Promise.all([
          win.outerSize(),
          win.outerPosition(),
          win.isMaximized(),
        ]);
        if (closed) return;
        const payload: DetachedWindowBoundsEvent = {
          id,
          kind: target.kind,
          repoPath: target.repoPath,
          bounds: {
            x: Math.round(position.x),
            y: Math.round(position.y),
            width: Math.round(size.width),
            height: Math.round(size.height),
            maximized,
          },
        };
        await emitToMain(DETACHED_WINDOW_BOUNDS_EVENT, payload);
      } catch {
        /* window may close mid-capture */
      }
    };

    const scheduleBounds = () => {
      if (closed) return;
      if (timer !== undefined) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = undefined;
        void emitBounds();
      }, debounceMs);
    };

    const unlistenMove = await win.onMoved(scheduleBounds);
    const unlistenResize = await win.onResized(scheduleBounds);
    const unlistenClose = await win.onCloseRequested(async () => {
      closed = true;
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
      try {
        const payload: DetachedWindowClosedEvent = { id };
        await emitToMain(DETACHED_WINDOW_CLOSED_EVENT, payload);
      } catch {
        /* main window may already be tearing down */
      }
    });

    return () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
      unlistenMove();
      unlistenResize();
      unlistenClose();
    };
  } catch {
    return () => {};
  }
}

export interface RestoreDetachedWindowsDeps extends PopoutWindowDeps {
  getMonitors?: () => Promise<readonly MonitorArea[]>;
  onError?: (entry: PersistedDetachedWindow, err: unknown) => void;
}

/**
 * Reopens persisted detached windows with monitor-clamped physical bounds.
 * Each window failure is reported through `onError` and never aborts the rest.
 */
export async function restoreDetachedWindows(
  entries: readonly PersistedDetachedWindow[],
  deps: RestoreDetachedWindowsDeps = {},
): Promise<PopoutOpenResult[]> {
  if (entries.length === 0) return [];
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri) return [];

  let monitors: readonly MonitorArea[] = [];
  if (entries.some((entry) => entry.bounds !== undefined)) {
    try {
      if (deps.getMonitors) {
        monitors = await deps.getMonitors();
      } else {
        const { availableMonitors } = await import("@tauri-apps/api/window");
        monitors = (await availableMonitors()).map((monitor) => ({
          x: monitor.position.x,
          y: monitor.position.y,
          width: monitor.size.width,
          height: monitor.size.height,
        }));
      }
    } catch (err) {
      monitors = [];
      deps.onError?.(entries[0], err);
    }
  }

  const results: PopoutOpenResult[] = [];
  for (const entry of entries) {
    const clampedBounds = entry.bounds
      ? (clampToMonitors(entry.bounds, monitors) ?? undefined)
      : undefined;
    try {
      const result = await openPopoutWindow(entry.kind, entry.repoPath, {
        ...deps,
        tauri: inTauri,
        id: entry.id,
        bounds: clampedBounds,
        register: false,
      });
      results.push(result);
      if (!result.opened) {
        deps.onError?.(
          entry,
          new Error(result.reason ?? `Failed to restore detached window ${entry.id}`),
        );
      }
    } catch (err) {
      deps.onError?.(entry, err);
    }
  }
  return results;
}
