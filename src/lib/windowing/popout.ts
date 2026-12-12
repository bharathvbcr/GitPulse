import { invoke } from "@tauri-apps/api/core";
import { isTauri } from "../platform";

export type PopoutKind = "diff" | "terminal";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
}

export interface DetachedWindowGeometry {
  x: number;
  y: number;
  width: number;
  height: number;
  maximized: boolean;
}

export interface DetachedWindowEntry {
  id: string;
  kind: PopoutKind;
  repoPath?: string | null;
  geometry?: DetachedWindowGeometry | null;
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

export interface PopoutWindowDeps {
  tauri?: boolean;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

export async function listDetachedWindows(tauriHost = isTauri()): Promise<DetachedWindowEntry[]> {
  if (!tauriHost) return [];
  return invoke<DetachedWindowEntry[]>("cmd_window_layout_list");
}

export async function clearDetachedWindows(tauriHost = isTauri()): Promise<void> {
  if (!tauriHost) return;
  await invoke<void>("cmd_window_layout_clear");
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const fallbackLabel = `waylode-popout-${kind}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref);
  const title = popoutWindowTitle(kind, repoPath);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(fallbackLabel, {
          url,
          title,
          width: kind === "diff" ? 1180 : 960,
          height: kind === "diff" ? 820 : 620,
        });
        return { opened: true, mode: "tauri", label: fallbackLabel, url };
      }
      const entry = await invoke<DetachedWindowEntry>("cmd_window_layout_open", {
        kind,
        repoPath: repoPath && repoPath.trim() ? repoPath.trim() : null,
      });
      return { opened: true, mode: "tauri", label: entry.id, url };
    } catch (err) {
      return {
        opened: false,
        mode: "tauri",
        label: fallbackLabel,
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
      const opened = openBrowser(url, fallbackLabel);
      if (opened !== null) {
        return { opened: true, mode: "browser", label: fallbackLabel, url };
      }
      return {
        opened: false,
        mode: "browser",
        label: fallbackLabel,
        url,
        reason: "Browser blocked the popout window.",
      };
    } catch (err) {
      return {
        opened: false,
        mode: "browser",
        label: fallbackLabel,
        url,
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  return {
    opened: false,
    mode: "unavailable",
    label: fallbackLabel,
    url,
    reason: "Windowing is unavailable in this environment.",
  };
}
