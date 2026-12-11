import { invoke } from "@tauri-apps/api/core";
import { isTauri } from "../platform";

export type PopoutKind = "diff" | "terminal";
export type WindowKind = "main" | PopoutKind;

export interface WindowEntry {
  label: string;
  kind: WindowKind;
  title: string;
  repoPath: string | null;
  focused: boolean;
}

export interface RedockPayload {
  label: string;
  kind: WindowKind;
  repoPath: string | null;
}

export const WINDOWS_CHANGED_EVENT = "gitpulse-windows-changed";
export const REDOCK_EVENT = "gitpulse-redock";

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

export async function getCurrentWindowLabel(): Promise<string> {
  if (isTauri()) {
    try {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      return getCurrentWindow().label;
    } catch {
      // Fallback below when Tauri window API is unavailable.
    }
  }
  if (typeof window !== "undefined") {
    const target = parsePopoutQuery(window.location.search);
    if (target) return `waylode-popout-${target.kind}-1`;
  }
  return "main";
}

export async function listOpenWindows(): Promise<WindowEntry[]> {
  if (!isTauri()) return [];
  return invoke<WindowEntry[]>("cmd_list_windows");
}

export async function registerPopoutWindow(
  label: string,
  kind: PopoutKind,
  title: string,
  repoPath: string | null,
): Promise<WindowEntry | null> {
  if (!isTauri()) return null;
  return invoke<WindowEntry>("cmd_register_popout_window", {
    label,
    kind,
    title,
    repoPath,
  });
}

export async function focusWindow(label: string): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("cmd_focus_window", { label });
}

export async function redockWindow(label?: string | null): Promise<RedockPayload | null> {
  if (!isTauri()) return null;
  return invoke<RedockPayload | null>("cmd_redock_window", {
    label: label ?? null,
  });
}

export async function dispatchWindowCommand(
  id: string,
  options: { path?: string | null; targetLabel?: string | null } = {},
): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("cmd_dispatch_window_command", {
    id,
    path: options.path ?? null,
    targetLabel: options.targetLabel ?? null,
  });
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  registerWindow?: (entry: {
    label: string;
    kind: PopoutKind;
    title: string;
    repoPath: string | null;
  }) => Promise<unknown> | unknown;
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
      if (deps.registerWindow) {
        await deps.registerWindow({ label, kind, title, repoPath });
      } else if (!deps.createWebviewWindow) {
        await registerPopoutWindow(label, kind, title, repoPath);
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
