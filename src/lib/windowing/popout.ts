import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

export type PopoutKind = "diff" | "terminal";

export interface DiffHandoffContext {
  filePath?: string | null;
  commitId?: string | null;
  compareBase?: string | null;
  isStaged?: boolean;
  selectionKind?: "file" | "commit" | "range" | "compare" | null;
  ignoreWhitespace?: boolean;
  viewMode?: "unified" | "split";
  followMain?: boolean;
}

export interface TerminalHandoffContext {
  sessionId?: string | null;
  launcher?: string | null;
  title?: string | null;
  startDir?: string | null;
  checkout?: string | null;
  section?: string | null;
}

export interface PopoutHandoffPayload {
  kind: PopoutKind;
  repoPath: string | null;
  diff?: DiffHandoffContext | null;
  terminal?: TerminalHandoffContext | null;
}

export interface PopoutCreateResponse {
  token: string;
  label: string;
  title: string;
}

export interface PopoutFocusAction {
  surface?: "repository" | "agents" | "fleet" | "tasks";
  tab?: "work" | "code" | "history" | "insights" | "mavi";
  repoPath?: string | null;
  filePath?: string | null;
  line?: number | null;
  sessionId?: string | null;
  maviPrompt?: string | null;
}

export interface DiffSelectionBroadcast {
  repoPath: string;
  filePath: string | null;
  commitId: string | null;
  compareBase: string | null;
  isStaged: boolean;
  selectionKind: "file" | "commit" | "range" | "compare" | null;
  ignoreWhitespace?: boolean;
}

export const DIFF_SELECTION_CHANGED_EVENT = "waylode:diff-selection-changed";
export const POPOUT_FOCUS_MAIN_EVENT = "waylode:popout-focus-main";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  token?: string;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  token?: string;
  reason?: string;
}

let popoutCounter = 0;

/**
 * Returns true whenever the URL carries any `popout` query parameter, even a
 * malformed one, so `App.svelte` hands off to `PopoutShell` (which renders a
 * recovery screen for invalid kinds) instead of booting the full main app.
 */
export function isPopoutQueryPresent(search: string): boolean {
  if (!search) return false;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  return params.has("popout");
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (rawKind !== "diff" && rawKind !== "terminal") return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  const rawToken = params.get("token");
  const token = rawToken && rawToken.trim() ? rawToken.trim() : undefined;
  return token ? { kind: rawKind, repoPath, token } : { kind: rawKind, repoPath };
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHref?: string,
  token?: string | null,
): string {
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", kind);
  if (token && token.trim()) {
    url.searchParams.set("token", token.trim());
    url.searchParams.delete("repo");
  } else {
    url.searchParams.delete("token");
    if (repoPath && repoPath.trim()) {
      url.searchParams.set("repo", repoPath.trim());
    } else {
      url.searchParams.delete("repo");
    }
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
  handoff?: {
    diff?: DiffHandoffContext;
    terminal?: TerminalHandoffContext;
  };
  createHandoff?: (payload: PopoutHandoffPayload) => Promise<PopoutCreateResponse>;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
}

export async function claimPopoutHandoff(token: string): Promise<PopoutHandoffPayload> {
  return invoke<PopoutHandoffPayload>("cmd_popout_claim", { token });
}

export async function focusMainWindow(action?: PopoutFocusAction): Promise<boolean> {
  if (!isTauri()) {
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent(POPOUT_FOCUS_MAIN_EVENT, { detail: action ?? null }));
    }
    return false;
  }
  try {
    await invoke<void>("cmd_popout_focus_main", { action: action ?? null });
    return true;
  } catch {
    return false;
  }
}

export async function broadcastDiffSelection(payload: DiffSelectionBroadcast): Promise<void> {
  if (isTauri()) {
    try {
      await invoke<void>("cmd_popout_broadcast_diff_selection", { payload });
    } catch {
      /* coordinator unavailable during shutdown */
    }
    return;
  }
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(DIFF_SELECTION_CHANGED_EVENT, { detail: payload }));
  }
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  let label = `waylode-popout-${kind}-${popoutCounter}`;
  let title = popoutWindowTitle(kind, repoPath);
  let token: string | undefined;
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      const shouldUseCoordinator = Boolean(deps.createHandoff || deps.handoff || isTauri());
      if (shouldUseCoordinator) {
        const payload: PopoutHandoffPayload = {
          kind,
          repoPath: repoPath && repoPath.trim() ? repoPath.trim() : null,
          diff: deps.handoff?.diff ?? null,
          terminal: deps.handoff?.terminal ?? null,
        };
        const created = deps.createHandoff
          ? await deps.createHandoff(payload)
          : await invoke<PopoutCreateResponse>("cmd_popout_create", { payload });
        token = created.token;
        if (created.label) label = created.label;
        if (created.title) title = created.title;
      }

      const url = buildPopoutUrl(kind, repoPath, deps.baseHref, token);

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
      return token
        ? { opened: true, mode: "tauri", label, url, token }
        : { opened: true, mode: "tauri", label, url };
    } catch (err) {
      const url = buildPopoutUrl(kind, repoPath, deps.baseHref, token);
      return {
        opened: false,
        mode: "tauri",
        label,
        url,
        ...(token ? { token } : {}),
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  const url = buildPopoutUrl(kind, repoPath, deps.baseHref);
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
