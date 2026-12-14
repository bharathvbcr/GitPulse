import { isTauri } from "../platform";
import { invoke } from "../ipc/invoke";

export const POPOUT_KINDS = [
  "diff",
  "terminal",
  "files",
  "agents",
  "mavi",
  "fleet",
  "browser",
  "markdown",
  "html",
  "svg",
] as const;

export type PopoutKind = (typeof POPOUT_KINDS)[number];

export function isPopoutKind(value: string | null | undefined): value is PopoutKind {
  return typeof value === "string" && (POPOUT_KINDS as readonly string[]).includes(value);
}

export interface PopoutHandoff {
  repoPath?: string | null;
  filePath?: string | null;
  tabId?: string | null;
  ptySessionId?: string | null;
  url?: string | null;
  agentFilter?: string | null;
  maviThreadId?: string | null;
  splitTerminal?: boolean;
  openTabs?: string[];
  [key: string]: unknown;
}

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  windowLabel?: string | null;
  filePath?: string | null;
  tabId?: string | null;
  url?: string | null;
  displayLabel?: string | null;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  displayLabel?: string | null;
  reason?: string;
}

export interface ManagedWindowGeometry {
  x: number;
  y: number;
  width: number;
  height: number;
  maximized: boolean;
}

export interface ManagedWindowRecord {
  label: string;
  surface: {
    kind: PopoutKind;
    repoPath?: string | null;
    title?: string | null;
    filePath?: string | null;
    tabId?: string | null;
    url?: string | null;
    displayLabel?: string | null;
    handoff?: PopoutHandoff | null;
  };
  geometry?: ManagedWindowGeometry | null;
  createdAtMs: number;
}

let popoutCounter = 0;

function hasTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (!isPopoutKind(rawKind)) return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  const windowLabel = params.get("window")?.trim() || null;
  const filePath = params.get("file")?.trim() || null;
  const tabId = params.get("tab")?.trim() || null;
  const url = params.get("url")?.trim() || null;
  const displayLabel = params.get("display")?.trim() || null;
  const target: PopoutTarget = { kind: rawKind, repoPath };
  if (windowLabel) target.windowLabel = windowLabel;
  if (filePath) target.filePath = filePath;
  if (tabId) target.tabId = tabId;
  if (url) target.url = url;
  if (displayLabel) target.displayLabel = displayLabel;
  return target;
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHref?: string,
  handoff?: PopoutHandoff,
): string {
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
  if (handoff?.filePath && handoff.filePath.trim()) {
    url.searchParams.set("file", handoff.filePath.trim());
  }
  if (handoff?.tabId && handoff.tabId.trim()) {
    url.searchParams.set("tab", handoff.tabId.trim());
  }
  if (handoff?.url && handoff.url.trim()) {
    url.searchParams.set("url", handoff.url.trim());
  }
  return url.toString();
}

const POPOUT_TITLES: Record<PopoutKind, string> = {
  diff: "Waylode Diff",
  terminal: "Waylode Terminal",
  files: "Waylode Files",
  agents: "Waylode Agents",
  mavi: "Waylode Mavi",
  fleet: "Waylode Fleet",
  browser: "Waylode Browser Preview",
  markdown: "Waylode Markdown Preview",
  html: "Waylode HTML Preview",
  svg: "Waylode SVG Preview",
};

const POPOUT_HEADER_LABELS: Record<PopoutKind, string> = {
  diff: "Detached Diff",
  terminal: "Detached Terminal",
  files: "Detached Files",
  agents: "Detached Agents",
  mavi: "Detached Mavi",
  fleet: "Detached Fleet",
  browser: "Detached Browser Preview",
  markdown: "Detached Markdown",
  html: "Detached HTML Preview",
  svg: "Detached SVG Preview",
};

const POPOUT_DIMENSIONS: Record<PopoutKind, { width: number; height: number }> = {
  diff: { width: 1180, height: 820 },
  terminal: { width: 960, height: 620 },
  files: { width: 1160, height: 800 },
  agents: { width: 1240, height: 820 },
  mavi: { width: 1240, height: 820 },
  fleet: { width: 1240, height: 820 },
  browser: { width: 1100, height: 780 },
  markdown: { width: 1100, height: 780 },
  html: { width: 1100, height: 780 },
  svg: { width: 1100, height: 780 },
};

export function popoutHeaderLabel(kind: PopoutKind): string {
  return POPOUT_HEADER_LABELS[kind];
}

export function popoutWindowTitle(kind: PopoutKind, repoPath: string | null): string {
  const base = POPOUT_TITLES[kind];
  if (!repoPath) return base;
  const leaf = repoPath.split(/[\\/]/).filter(Boolean).pop();
  return leaf ? `${base} — ${leaf}` : base;
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  useWindowManager?: boolean;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
  handoff?: PopoutHandoff,
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, handoff);
  const title = popoutWindowTitle(kind, repoPath);
  const { width, height } = POPOUT_DIMENSIONS[kind];
  const inTauri = deps.tauri ?? isTauri();
  const routeThroughRustManager =
    inTauri &&
    !deps.createWebviewWindow &&
    (deps.useWindowManager ?? hasTauriRuntime());

  if (inTauri) {
    try {
      if (routeThroughRustManager) {
        const res = await invoke<{
          label: string;
          url: string;
          displayLabel?: string | null;
        }>("cmd_window_open_popout", {
          request: {
            kind,
            repoPath,
            title,
            filePath: handoff?.filePath ?? null,
            tabId: handoff?.tabId ?? null,
            url: handoff?.url ?? null,
            handoff: handoff ?? null,
          },
        });
        return {
          opened: true,
          mode: "tauri",
          label: res.label,
          url: res.url,
          displayLabel: res.displayLabel ?? null,
        };
      }

      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width,
          height,
        });
      } else {
        const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
        const win = new WebviewWindow(label, {
          url,
          title,
          width,
          height,
        });
        await new Promise<void>((resolve, reject) => {
          void win.once("tauri://created", () => resolve());
          void win.once("tauri://error", (err) => reject(err));
        });
      }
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

export async function redockPopoutWindow(
  label: string,
  handoff?: PopoutHandoff,
): Promise<boolean> {
  if (!isTauri() && !hasTauriRuntime()) return false;
  return invoke<boolean>("cmd_window_redock", {
    request: { label, handoff: handoff ?? null },
  });
}

export async function listWorkspaceWindows(): Promise<ManagedWindowRecord[]> {
  if (!isTauri() && !hasTauriRuntime()) return [];
  return invoke<ManagedWindowRecord[]>("cmd_window_list");
}

export async function takePopoutHandoff(label: string): Promise<PopoutHandoff | null> {
  if (!isTauri() && !hasTauriRuntime()) return null;
  return invoke<PopoutHandoff | null>("cmd_window_take_handoff", { label });
}

export async function updatePopoutGeometry(
  label: string,
  geometry?: ManagedWindowGeometry | null,
  displayLabel?: string | null,
): Promise<boolean> {
  if (!isTauri() && !hasTauriRuntime()) return false;
  return invoke<boolean>("cmd_window_update_geometry", {
    label,
    geometry: geometry ?? null,
    displayLabel: displayLabel ?? null,
  });
}

export async function restoreWorkspaceWindows(): Promise<ManagedWindowRecord[]> {
  if (!isTauri() && !hasTauriRuntime()) return [];
  return invoke<ManagedWindowRecord[]>("cmd_window_restore_all");
}

/**
 * Pure threshold helper for drag-to-tear-off: returns true when a pointer drag
 * exits the current viewport bounds by at least `marginPx` pixels.
 */
export function isTearOffDragOutsideViewport(
  clientX: number,
  clientY: number,
  viewportWidth: number,
  viewportHeight: number,
  marginPx = 28,
): boolean {
  return (
    clientX < -marginPx ||
    clientY < -marginPx ||
    clientX > viewportWidth + marginPx ||
    clientY > viewportHeight + marginPx
  );
}

/**
 * Attaches drag-to-tear-off listeners to a pointerdown event on a detachable
 * surface tab or header. If the pointer is dragged outside the window bounds,
 * invokes `onTearOff()`.
 */
export function startTearOffDrag(
  startEvent: PointerEvent,
  onTearOff: () => void,
  options?: { marginPx?: number; minDistancePx?: number },
): void {
  if (typeof window === "undefined" || startEvent.button !== 0) return;
  const startX = startEvent.clientX;
  const startY = startEvent.clientY;
  const marginPx = options?.marginPx ?? 28;
  const minDistancePx = options?.minDistancePx ?? 24;
  let triggered = false;

  const cleanup = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onUp);
  };

  const onMove = (ev: PointerEvent) => {
    if (triggered) return;
    const dist = Math.hypot(ev.clientX - startX, ev.clientY - startY);
    if (dist < minDistancePx) return;
    if (
      isTearOffDragOutsideViewport(
        ev.clientX,
        ev.clientY,
        window.innerWidth,
        window.innerHeight,
        marginPx,
      )
    ) {
      triggered = true;
      cleanup();
      onTearOff();
    }
  };

  const onUp = () => {
    cleanup();
  };

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("pointercancel", onUp);
}
