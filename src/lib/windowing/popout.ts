import { isTauri } from "../platform";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { elementHidden, HIDDEN_REASON } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";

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

/**
 * Why a popout of `kind` is blocked by Settings → Features, or `null` when
 * allowed. Terminal popouts follow `hide:terminal`.
 */
export function popoutBlockedReason(
  kind: PopoutKind,
  disabled: readonly string[],
): string | null {
  if (kind === "terminal" && elementHidden("terminal", disabled)) {
    return HIDDEN_REASON;
  }
  return null;
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  invoke?: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  disabledFeatures?: readonly string[];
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
  const blocked = popoutBlockedReason(kind, deps.disabledFeatures ?? disabledFeatures());

  if (blocked) {
    return {
      opened: false,
      mode: inTauri ? "tauri" : "unavailable",
      label,
      url,
      reason: blocked,
    };
  }

  if (inTauri) {
    const width = kind === "diff" ? 1180 : 960;
    const height = kind === "diff" ? 820 : 620;
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width,
          height,
        });
      } else {
        const invokeFn = deps.invoke ?? defaultInvoke;
        const normalizedRepo = repoPath && repoPath.trim() ? repoPath.trim() : null;
        await invokeFn<void>("cmd_open_popout_window", {
          label,
          kind,
          repoPath: normalizedRepo,
          title,
          width,
          height,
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
