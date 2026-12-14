import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

export type PopoutKind =
  | "diff"
  | "terminal"
  | "explorer"
  | "agents"
  | "mavi"
  | "fleet"
  | "preview";

export const POPOUT_KINDS: readonly PopoutKind[] = [
  "diff",
  "terminal",
  "explorer",
  "agents",
  "mavi",
  "fleet",
  "preview",
] as const;

const POPOUT_KIND_SET = new Set<string>(POPOUT_KINDS);

export function isPopoutKind(value: string | null | undefined): value is PopoutKind {
  return typeof value === "string" && POPOUT_KIND_SET.has(value);
}

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  filePath?: string | null;
  previewUrl?: string | null;
}

export interface PopoutOpenOptions {
  filePath?: string | null;
  previewUrl?: string | null;
}

export interface PopoutWindowSize {
  width: number;
  height: number;
  minWidth: number;
  minHeight: number;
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
  if (!isPopoutKind(rawKind)) return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  const rawFile = params.get("file");
  const filePath = rawFile && rawFile.trim() ? rawFile.trim() : null;
  const rawUrl = params.get("url");
  const previewUrl = rawUrl && rawUrl.trim() ? rawUrl.trim() : null;
  const target: PopoutTarget = { kind: rawKind, repoPath };
  if (filePath !== null) target.filePath = filePath;
  if (previewUrl !== null) target.previewUrl = previewUrl;
  return target;
}

export function currentPopoutTarget(): PopoutTarget | null {
  if (typeof window === "undefined") return null;
  return parsePopoutQuery(window.location.search);
}

export function isDetachedSurface(kind?: PopoutKind): boolean {
  const target = currentPopoutTarget();
  if (!target) return false;
  return kind ? target.kind === kind : true;
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHref?: string,
  options?: PopoutOpenOptions,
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
  if (options?.filePath && options.filePath.trim()) {
    url.searchParams.set("file", options.filePath.trim());
  } else {
    url.searchParams.delete("file");
  }
  if (options?.previewUrl && options.previewUrl.trim()) {
    url.searchParams.set("url", options.previewUrl.trim());
  } else {
    url.searchParams.delete("url");
  }
  return url.toString();
}

export function buildPopoutRelativeUrl(
  kind: PopoutKind,
  repoPath: string | null,
  options?: PopoutOpenOptions,
): string {
  const params = new URLSearchParams();
  params.set("popout", kind);
  if (repoPath && repoPath.trim()) {
    params.set("repo", repoPath.trim());
  }
  if (options?.filePath && options.filePath.trim()) {
    params.set("file", options.filePath.trim());
  }
  if (options?.previewUrl && options.previewUrl.trim()) {
    params.set("url", options.previewUrl.trim());
  }
  return `index.html?${params.toString()}`;
}

const POPOUT_TITLES: Record<PopoutKind, string> = {
  diff: "Waylode Diff",
  terminal: "Waylode Terminal",
  explorer: "Waylode Explorer",
  agents: "Waylode Agents",
  mavi: "Waylode Mavi",
  fleet: "Waylode Fleet",
  preview: "Waylode Preview",
};

const POPOUT_SIZES: Record<PopoutKind, PopoutWindowSize> = {
  diff: { width: 1180, height: 820, minWidth: 760, minHeight: 520 },
  terminal: { width: 960, height: 620, minWidth: 600, minHeight: 420 },
  explorer: { width: 1120, height: 780, minWidth: 720, minHeight: 520 },
  agents: { width: 1160, height: 780, minWidth: 760, minHeight: 520 },
  mavi: { width: 1180, height: 820, minWidth: 780, minHeight: 540 },
  fleet: { width: 1200, height: 800, minWidth: 800, minHeight: 540 },
  preview: { width: 1100, height: 780, minWidth: 680, minHeight: 500 },
};

export function popoutWindowSize(kind: PopoutKind): PopoutWindowSize {
  return { ...POPOUT_SIZES[kind] };
}

export function popoutWindowTitle(
  kind: PopoutKind,
  repoPath: string | null,
  filePath?: string | null,
): string {
  const base = POPOUT_TITLES[kind];
  if (kind === "preview" && filePath && filePath.trim()) {
    const fileLeaf = filePath.split(/[\\/]/).filter(Boolean).pop();
    if (fileLeaf) return `${base} — ${fileLeaf}`;
  }
  if (!repoPath) return base;
  const leaf = repoPath.split(/[\\/]/).filter(Boolean).pop();
  return leaf ? `${base} — ${leaf}` : base;
}

export interface PopoutWindowDeps extends PopoutOpenOptions {
  tauri?: boolean;
  createWebviewWindow?: (
    label: string,
    options: {
      url: string;
      title: string;
      width: number;
      height: number;
      minWidth?: number;
      minHeight?: number;
    },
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
  const options: PopoutOpenOptions = {
    filePath: deps.filePath ?? null,
    previewUrl: deps.previewUrl ?? null,
  };
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, options);
  const relativeUrl = buildPopoutRelativeUrl(kind, repoPath, options);
  const title = popoutWindowTitle(kind, repoPath, options.filePath);
  const { width, height, minWidth, minHeight } = popoutWindowSize(kind);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width,
          height,
          minWidth,
          minHeight,
        });
      } else {
        await invoke("cmd_open_popout_window", {
          label,
          url: relativeUrl,
          title,
          width,
          height,
          minWidth,
          minHeight,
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
