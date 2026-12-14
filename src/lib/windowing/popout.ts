import { isTauri } from "../platform";
import { invoke } from "../ipc/invoke";

export type PopoutKind = "diff" | "terminal";

export const POPOUT_SESSIONS_RETURNED_EVENT = "waylode-popout-sessions-returned";
export const MAIN_WINDOW_LABEL = "main";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  handoffToken?: string;
}

export interface HandoffSessionMeta {
  session_id: string;
  repo_path: string;
  launcher: string;
  title?: string;
  name?: string;
  user_named?: boolean;
  pinned?: boolean;
}

export interface PopoutTerminalResult {
  window_label: string;
  handoff_token: string;
  detached_session_ids: string[];
}

export interface ClaimedHandoff {
  window_label: string;
  source_window: string;
  repo_path?: string;
  sessions: HandoffSessionMeta[];
  split_layout?: string;
}

export interface RedockTerminalResult {
  target_window: string;
  redocked_session_ids: string[];
}

export interface PopoutSessionsReturnedPayload {
  source_window: string;
  session_ids: string[];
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
 * Returns the localStorage key for persisted terminal tab-strip and split
 * layouts, scoped by Tauri window label so main and popout windows never
 * contend on the same storage key. Keeps the legacy key for `"main"` to
 * preserve single-window reload restore compatibility.
 */
export function windowScopedSplitStorageKey(
  repoPath: string | null | undefined,
  windowLabel?: string | null,
): string | null {
  if (!repoPath) return null;
  const trimmedLabel = windowLabel?.trim();
  if (!trimmedLabel || trimmedLabel === MAIN_WINDOW_LABEL) {
    return `gitpulse.terminal.splitLayout:${repoPath}`;
  }
  return `gitpulse.terminal.splitLayout:${trimmedLabel}:${repoPath}`;
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (rawKind !== "diff" && rawKind !== "terminal") return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  const rawHandoff = params.get("handoff");
  const handoffToken = rawHandoff && rawHandoff.trim() ? rawHandoff.trim() : null;
  return { kind: rawKind, repoPath, ...(handoffToken ? { handoffToken } : {}) };
}

export async function currentWindowLabel(): Promise<string> {
  if (!isTauri()) return MAIN_WINDOW_LABEL;
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const label = getCurrentWindow().label;
    return label && label.trim() ? label.trim() : MAIN_WINDOW_LABEL;
  } catch {
    return MAIN_WINDOW_LABEL;
  }
}

export async function popoutTerminalWindow(params: {
  repoPath: string | null;
  sessions: HandoffSessionMeta[];
  splitLayout?: string | null;
  title?: string | null;
}): Promise<PopoutTerminalResult> {
  return invoke<PopoutTerminalResult>("cmd_window_popout_terminal", {
    repoPath: params.repoPath,
    sessions: params.sessions,
    splitLayout: params.splitLayout ?? null,
    title: params.title ?? null,
  });
}

export async function claimTerminalHandoff(token: string): Promise<ClaimedHandoff> {
  return invoke<ClaimedHandoff>("cmd_window_claim_handoff", { token });
}

export async function redockTerminalWindow(params?: {
  sessionIds?: string[] | null;
  closeWindow?: boolean;
}): Promise<RedockTerminalResult> {
  return invoke<RedockTerminalResult>("cmd_window_redock_terminal", {
    sessionIds: params?.sessionIds ?? null,
    closeWindow: params?.closeWindow ?? false,
  });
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
