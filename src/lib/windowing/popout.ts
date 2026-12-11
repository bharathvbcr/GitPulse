import { isTauri } from "../platform";

export type PopoutKind = "diff" | "terminal";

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

export interface ExistingPopoutWindow {
  unminimize?: () => Promise<void> | void;
  show?: () => Promise<void> | void;
  setFocus: () => Promise<void> | void;
}

/**
 * Normalizes a repository path before hashing so equivalent paths (differing
 * only by trailing slashes, path separators, or letter case) map to one
 * deterministic popout window label.
 */
function normalizeRepoPathForLabel(repoPath: string | null): string | null {
  if (!repoPath) return null;
  const trimmed = repoPath.trim();
  if (!trimmed) return null;
  const unified = trimmed.replace(/\\/g, "/");
  const stripped = unified.replace(/\/+$/, "");
  return (stripped || "/").toLowerCase();
}

/**
 * Deterministic 64-bit FNV-1a hex digest (16 lowercase hex chars) so labels
 * stay short and strictly within Tauri's alphanumeric label character set.
 */
function hashLabelSuffix(input: string): string {
  let hash = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= BigInt(input.charCodeAt(i));
    hash = (hash * prime) & mask;
  }
  return hash.toString(16).padStart(16, "0");
}

/**
 * Builds a deterministic, Tauri-safe `waylode-popout-*` window label for a
 * surface and repository so repeated clicks or post-hibernation reloads focus
 * the existing detached window instead of spawning duplicates or colliding.
 */
export function popoutWindowLabel(kind: PopoutKind, repoPath: string | null): string {
  const normalized = normalizeRepoPathForLabel(repoPath);
  const suffix = normalized === null ? "default" : hashLabelSuffix(normalized);
  return `waylode-popout-${kind}-${suffix}`;
}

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
  getWebviewWindow?: (
    label: string,
  ) => Promise<ExistingPopoutWindow | null> | ExistingPopoutWindow | null;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

const inFlightTauriOpens = new Map<string, Promise<PopoutOpenResult>>();

async function openTauriPopoutWindow(
  kind: PopoutKind,
  label: string,
  url: string,
  title: string,
  deps: PopoutWindowDeps,
): Promise<PopoutOpenResult> {
  try {
    const tauriApi = deps.createWebviewWindow
      ? null
      : await import("@tauri-apps/api/webviewWindow");

    const existing = deps.getWebviewWindow
      ? await deps.getWebviewWindow(label)
      : tauriApi
        ? await tauriApi.WebviewWindow.getByLabel(label)
        : null;

    if (existing) {
      try {
        await existing.unminimize?.();
        await existing.show?.();
        await existing.setFocus();
        return { opened: true, mode: "tauri", label, url };
      } catch {
        // Handle may be stale if the detached window closed mid-click;
        // fall through once to create a fresh WebviewWindow.
      }
    }

    if (deps.createWebviewWindow) {
      await deps.createWebviewWindow(label, {
        url,
        title,
        width: kind === "diff" ? 1180 : 960,
        height: kind === "diff" ? 820 : 620,
      });
    } else {
      const { WebviewWindow } = tauriApi ?? (await import("@tauri-apps/api/webviewWindow"));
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

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  const label = popoutWindowLabel(kind, repoPath);
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref);
  const title = popoutWindowTitle(kind, repoPath);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    const pending = inFlightTauriOpens.get(label);
    if (pending) return pending;

    const promise = openTauriPopoutWindow(kind, label, url, title, deps).finally(() => {
      if (inFlightTauriOpens.get(label) === promise) {
        inFlightTauriOpens.delete(label);
      }
    });
    inFlightTauriOpens.set(label, promise);
    return promise;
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

/**
 * Opens or focuses a popout window and reports any failure through `onError`
 * with the underlying reason or a clear fallback message.
 */
export async function openPopoutWithFeedback(
  kind: PopoutKind,
  repoPath: string | null,
  onError: (message: string) => void,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  const result = await openPopoutWindow(kind, repoPath, deps);
  if (!result.opened) {
    const fallback =
      kind === "diff"
        ? "Couldn't open the detached diff window."
        : "Couldn't open the detached terminal window.";
    onError(result.reason || fallback);
  }
  return result;
}
