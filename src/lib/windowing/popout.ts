import { isTauri } from "../platform";
import type { SelectionKind } from "../repos/storeTypes";
import { LAUNCHERS, type LauncherKind } from "../terminal/tabs";

export type PopoutKind = "diff" | "terminal";
export type PopoutSelectionKind = SelectionKind;
export type PopoutViewMode = "unified" | "split";

export interface PopoutDiffContext {
  selectionKind?: PopoutSelectionKind;
  file?: string;
  staged?: boolean;
  commit?: string;
  compareBase?: string;
  viewMode?: PopoutViewMode;
}

export interface PopoutTerminalContext {
  sessionId?: string;
  launcher?: LauncherKind;
  title?: string;
}

export type PopoutContext = PopoutDiffContext & PopoutTerminalContext;

export interface PopoutTarget extends PopoutContext {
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

const SELECTION_KINDS: ReadonlySet<string> = new Set(["file", "commit", "range", "compare"]);
const VIEW_MODES: ReadonlySet<string> = new Set(["unified", "split"]);
const LAUNCHER_KINDS: ReadonlySet<string> = new Set(LAUNCHERS.map((entry) => entry.kind));
const CONTEXT_QUERY_KEYS = [
  "selectionKind",
  "file",
  "staged",
  "commit",
  "compareBase",
  "viewMode",
  "sessionId",
  "launcher",
  "title",
] as const;

function cleanQueryText(raw: string | null | undefined, maxLength = 4096): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > maxLength || trimmed.includes("\0")) return null;
  return trimmed;
}

function parseSelectionKind(raw: string | null | undefined): PopoutSelectionKind | undefined {
  const cleaned = cleanQueryText(raw, 32);
  if (!cleaned || !SELECTION_KINDS.has(cleaned)) return undefined;
  return cleaned as PopoutSelectionKind;
}

function parseViewMode(raw: string | null | undefined): PopoutViewMode | undefined {
  const cleaned = cleanQueryText(raw, 32);
  if (!cleaned || !VIEW_MODES.has(cleaned)) return undefined;
  return cleaned as PopoutViewMode;
}

function parseLauncherKind(raw: string | null | undefined): LauncherKind | undefined {
  const cleaned = cleanQueryText(raw, 32);
  if (!cleaned || !LAUNCHER_KINDS.has(cleaned)) return undefined;
  return cleaned as LauncherKind;
}

function parseStagedFlag(raw: string | null | undefined): boolean | undefined {
  const cleaned = cleanQueryText(raw, 16)?.toLowerCase();
  if (cleaned === "1" || cleaned === "true") return true;
  if (cleaned === "0" || cleaned === "false") return false;
  return undefined;
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout")?.trim();
  if (rawKind !== "diff" && rawKind !== "terminal") return null;
  const repoPath = cleanQueryText(params.get("repo"));
  const target: PopoutTarget = { kind: rawKind, repoPath };

  if (rawKind === "diff") {
    const selectionKind = parseSelectionKind(params.get("selectionKind"));
    const file = cleanQueryText(params.get("file"));
    const staged = parseStagedFlag(params.get("staged"));
    const commit = cleanQueryText(params.get("commit"), 256);
    const compareBase = cleanQueryText(params.get("compareBase"), 256);
    const viewMode = parseViewMode(params.get("viewMode"));
    if (selectionKind) target.selectionKind = selectionKind;
    if (file) target.file = file;
    if (staged !== undefined) target.staged = staged;
    if (commit) target.commit = commit;
    if (compareBase) target.compareBase = compareBase;
    if (viewMode) target.viewMode = viewMode;
  } else {
    const sessionId = cleanQueryText(params.get("sessionId"), 128);
    const launcher = parseLauncherKind(params.get("launcher"));
    const title = cleanQueryText(params.get("title"), 256);
    if (sessionId) target.sessionId = sessionId;
    if (launcher) target.launcher = launcher;
    if (title) target.title = title;
  }

  return target;
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHrefOrContext?: string | PopoutContext,
  context?: PopoutContext,
): string {
  const baseHref = typeof baseHrefOrContext === "string" ? baseHrefOrContext : undefined;
  const resolvedContext =
    typeof baseHrefOrContext === "string" ? context : (baseHrefOrContext ?? context);
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", kind);
  const cleanRepo = cleanQueryText(repoPath);
  if (cleanRepo) {
    url.searchParams.set("repo", cleanRepo);
  } else {
    url.searchParams.delete("repo");
  }
  for (const key of CONTEXT_QUERY_KEYS) {
    url.searchParams.delete(key);
  }
  if (resolvedContext) {
    if (kind === "diff") {
      const selectionKind = parseSelectionKind(resolvedContext.selectionKind);
      const file = cleanQueryText(resolvedContext.file);
      const commit = cleanQueryText(resolvedContext.commit, 256);
      const compareBase = cleanQueryText(resolvedContext.compareBase, 256);
      const viewMode = parseViewMode(resolvedContext.viewMode);
      if (selectionKind) url.searchParams.set("selectionKind", selectionKind);
      if (file) url.searchParams.set("file", file);
      if (typeof resolvedContext.staged === "boolean") {
        url.searchParams.set("staged", resolvedContext.staged ? "1" : "0");
      }
      if (commit) url.searchParams.set("commit", commit);
      if (compareBase) url.searchParams.set("compareBase", compareBase);
      if (viewMode) url.searchParams.set("viewMode", viewMode);
    } else {
      const sessionId = cleanQueryText(resolvedContext.sessionId, 128);
      const launcher = parseLauncherKind(resolvedContext.launcher);
      const title = cleanQueryText(resolvedContext.title, 256);
      if (sessionId) url.searchParams.set("sessionId", sessionId);
      if (launcher) url.searchParams.set("launcher", launcher);
      if (title) url.searchParams.set("title", title);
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
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
  context?: PopoutContext;
}

export type PopoutWindowOptions = PopoutWindowDeps & PopoutContext;

function extractPopoutContext(options: PopoutWindowOptions): PopoutContext | undefined {
  const merged: PopoutContext = {
    ...(options.selectionKind !== undefined ? { selectionKind: options.selectionKind } : {}),
    ...(options.file !== undefined ? { file: options.file } : {}),
    ...(options.staged !== undefined ? { staged: options.staged } : {}),
    ...(options.commit !== undefined ? { commit: options.commit } : {}),
    ...(options.compareBase !== undefined ? { compareBase: options.compareBase } : {}),
    ...(options.viewMode !== undefined ? { viewMode: options.viewMode } : {}),
    ...(options.sessionId !== undefined ? { sessionId: options.sessionId } : {}),
    ...(options.launcher !== undefined ? { launcher: options.launcher } : {}),
    ...(options.title !== undefined ? { title: options.title } : {}),
    ...(options.context ?? {}),
  };
  return Object.keys(merged).length > 0 ? merged : undefined;
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  contextOrDeps: PopoutWindowOptions = {},
  maybeDeps?: PopoutWindowDeps,
): Promise<PopoutOpenResult> {
  const deps: PopoutWindowDeps = { ...contextOrDeps, ...maybeDeps };
  const context = extractPopoutContext({ ...contextOrDeps, ...(maybeDeps?.context ? { context: maybeDeps.context } : {}) });
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, context);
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
