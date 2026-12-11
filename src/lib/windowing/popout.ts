import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { normalizeUiScale } from "../ui/uiScale";

export type PopoutKind = "diff" | "terminal";

export const POPOUT_REDOCK_EVENT = "gitpulse-popout-redock";
export const POPOUT_FIND_EVENT = "waylode:popout-find";
export const POPOUT_ZOOM_STEP = 0.05;

export interface PopoutRedockPayload {
  kind: PopoutKind;
  repo_path?: string | null;
}

export const WINDOW_LOCAL_MENU_ACTIONS = [
  "focus-filter",
  "refresh",
  "zoom-in",
  "zoom-out",
  "reset-zoom",
  "toggle-theme",
  "theme-system",
  "theme-light",
  "theme-dark",
] as const;

export type WindowLocalMenuAction = (typeof WINDOW_LOCAL_MENU_ACTIONS)[number];

const WINDOW_LOCAL_MENU_SET: ReadonlySet<string> = new Set(WINDOW_LOCAL_MENU_ACTIONS);

export function isWindowLocalMenuAction(id: string): id is WindowLocalMenuAction {
  return WINDOW_LOCAL_MENU_SET.has(id);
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

export interface PopoutActionDeps {
  tauri?: boolean;
  invoke?: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
}

export type PopoutShortcutAction =
  | "redock"
  | "focus-main"
  | "find"
  | "refresh"
  | "zoom-in"
  | "zoom-out"
  | "zoom-reset";

export interface PopoutKeyEventLike {
  key: string;
  code?: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}

export function resolvePopoutShortcut(
  event: PopoutKeyEventLike,
  mac: boolean,
): PopoutShortcutAction | null {
  if (event.altKey) return null;
  const primary = mac
    ? event.metaKey && !event.ctrlKey
    : event.ctrlKey && !event.metaKey;
  if (!primary) return null;

  const key = event.key.toLowerCase();
  if (event.shiftKey) {
    if (key === "d" || event.code === "KeyD") return "redock";
    if (key === "m" || event.code === "KeyM") return "focus-main";
    if (key === "+") return "zoom-in";
    return null;
  }

  if (key === "f" || event.code === "KeyF") return "find";
  if (key === "r" || event.code === "KeyR") return "refresh";
  if (key === "=" || key === "+") return "zoom-in";
  if (key === "-") return "zoom-out";
  if (key === "0") return "zoom-reset";
  return null;
}

export function stepLocalZoom(
  current: number,
  direction: "in" | "out" | "reset",
): number {
  if (direction === "reset") return 1;
  const delta = direction === "in" ? POPOUT_ZOOM_STEP : -POPOUT_ZOOM_STEP;
  return normalizeUiScale(Math.round((current + delta) * 100) / 100);
}

export function findInitialPopoutFocusTarget(
  container: HTMLElement | null,
  kind: PopoutKind,
): HTMLElement | null {
  if (!container) return null;
  if (kind === "terminal") {
    return (
      container.querySelector<HTMLElement>(
        ".xterm-helper-textarea, [data-terminal-pane], [tabindex]:not([tabindex='-1'])",
      ) ?? container
    );
  }
  return (
    container.querySelector<HTMLElement>(
      '[data-testid="diff-find-input"], [data-diff-scroll], [data-testid="diff-viewer"], [tabindex]:not([tabindex="-1"])',
    ) ?? container
  );
}

export async function focusMainWindow(deps: PopoutActionDeps = {}): Promise<boolean> {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri && !deps.invoke) return false;
  try {
    if (deps.invoke) {
      await deps.invoke<void>("cmd_focus_main_window");
    } else {
      await invoke<void>("cmd_focus_main_window");
    }
    return true;
  } catch {
    return false;
  }
}

export async function redockPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutActionDeps = {},
): Promise<boolean> {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri && !deps.invoke) return false;
  try {
    if (deps.invoke) {
      await deps.invoke<void>("cmd_redock_popout_window", { kind, repoPath });
    } else {
      await invoke<void>("cmd_redock_popout_window", { kind, repoPath });
    }
    return true;
  } catch {
    return false;
  }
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

export interface PopoutWindowDeps {
  tauri?: boolean;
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
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref);
  const title = popoutWindowTitle(kind, repoPath);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width: kind === "diff" ? 1180 : 960,
          height: kind === "diff" ? 820 : 620,
        });
      } else {
        const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
        const win = new WebviewWindow(label, {
          url,
          title,
          width: kind === "diff" ? 1180 : 960,
          height: kind === "diff" ? 820 : 620,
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
