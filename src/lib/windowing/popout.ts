import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

export type PopoutKind = "diff";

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

/**
 * Parses `?popout=...&repo=...` from a window location search string.
 *
 * Only `popout=diff` is supported; legacy `?popout=terminal` and unknown values
 * return `null` so the app falls back to the main shell instead of rendering a
 * blank or unpermitted detached window.
 */
export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (rawKind !== "diff") return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  return { kind: "diff", repoPath };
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

export function popoutWindowTitle(_kind: PopoutKind, repoPath: string | null): string {
  const base = "Waylode Diff";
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
  invokeFn?: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

const DIFF_POPOUT_WIDTH = 1180;
const DIFF_POPOUT_HEIGHT = 820;

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const trimmedRepo = repoPath && repoPath.trim() ? repoPath.trim() : null;
  const url = buildPopoutUrl(kind, trimmedRepo, deps.baseHref);
  const title = popoutWindowTitle(kind, trimmedRepo);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width: DIFF_POPOUT_WIDTH,
          height: DIFF_POPOUT_HEIGHT,
        });
      } else {
        const invokeFn = deps.invokeFn ?? invoke;
        await invokeFn<void>("cmd_open_diff_popout", {
          label,
          repoPath: trimmedRepo,
          title,
          width: DIFF_POPOUT_WIDTH,
          height: DIFF_POPOUT_HEIGHT,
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
