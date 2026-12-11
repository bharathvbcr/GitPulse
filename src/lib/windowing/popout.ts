import { isTauri } from "../platform";

export const POPOUT_SURFACE_KINDS = [
  "diff",
  "terminal",
  "files",
  "mavi",
  "agents",
  "html-preview",
  "worktrees",
  "repo-map",
  "tasks",
] as const;

export type PopoutSurfaceKind = (typeof POPOUT_SURFACE_KINDS)[number];
export type PopoutKind = PopoutSurfaceKind | "workspace";

export interface PopoutSurfaceSpec {
  kind: PopoutSurfaceKind;
  label: string;
  shortLabel: string;
  windowTitle: string;
  defaultWidth: number;
  defaultHeight: number;
  description: string;
  requiresRepo: boolean;
}

export const POPOUT_SURFACES: Record<PopoutSurfaceKind, PopoutSurfaceSpec> = {
  diff: {
    kind: "diff",
    label: "Diff Viewer",
    shortLabel: "Diff",
    windowTitle: "Waylode Diff",
    defaultWidth: 1180,
    defaultHeight: 820,
    description: "Inspect working-tree and commit diffs",
    requiresRepo: true,
  },
  terminal: {
    kind: "terminal",
    label: "Terminal",
    shortLabel: "Terminal",
    windowTitle: "Waylode Terminal",
    defaultWidth: 960,
    defaultHeight: 620,
    description: "Interactive shell and embedded loopback browser previews",
    requiresRepo: false,
  },
  files: {
    kind: "files",
    label: "Files & Editor",
    shortLabel: "Files",
    windowTitle: "Waylode Files",
    defaultWidth: 1120,
    defaultHeight: 780,
    description: "Browse repository files and edit code",
    requiresRepo: true,
  },
  mavi: {
    kind: "mavi",
    label: "Mavi Agents",
    shortLabel: "Mavi",
    windowTitle: "Waylode Mavi",
    defaultWidth: 1180,
    defaultHeight: 820,
    description: "Conversational coding agent threads",
    requiresRepo: false,
  },
  agents: {
    kind: "agents",
    label: "Agents Plane",
    shortLabel: "Agents",
    windowTitle: "Waylode Agents",
    defaultWidth: 1120,
    defaultHeight: 780,
    description: "Monitor active agent checkouts, sessions, and runs",
    requiresRepo: false,
  },
  "html-preview": {
    kind: "html-preview",
    label: "HTML Preview",
    shortLabel: "HTML",
    windowTitle: "Waylode HTML Preview",
    defaultWidth: 1040,
    defaultHeight: 760,
    description: "Sandboxed static HTML preview and split editor",
    requiresRepo: true,
  },
  worktrees: {
    kind: "worktrees",
    label: "Worktrees",
    shortLabel: "Worktrees",
    windowTitle: "Waylode Worktrees",
    defaultWidth: 960,
    defaultHeight: 720,
    description: "Manage Git worktrees and parallel agent checkouts",
    requiresRepo: true,
  },
  "repo-map": {
    kind: "repo-map",
    label: "Code Map",
    shortLabel: "Code Map",
    windowTitle: "Waylode Code Map",
    defaultWidth: 1120,
    defaultHeight: 780,
    description: "Explore architecture areas, symbols, and docs",
    requiresRepo: true,
  },
  tasks: {
    kind: "tasks",
    label: "Task Board",
    shortLabel: "Tasks",
    windowTitle: "Waylode Tasks",
    defaultWidth: 1200,
    defaultHeight: 820,
    description: "Track and orchestrate repository tasks",
    requiresRepo: false,
  },
};

export const POPOUT_SURFACE_LIST: readonly PopoutSurfaceSpec[] = POPOUT_SURFACE_KINDS.map(
  (kind) => POPOUT_SURFACES[kind],
);

export function isPopoutSurfaceKind(value: string | null | undefined): value is PopoutSurfaceKind {
  return typeof value === "string" && value in POPOUT_SURFACES;
}

export function isPopoutKind(value: string | null | undefined): value is PopoutKind {
  return value === "workspace" || isPopoutSurfaceKind(value);
}

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  layoutId?: string;
  filePath?: string;
  threadKey?: string;
}

export interface PopoutUrlOptions {
  layoutId?: string | null;
  filePath?: string | null;
  threadKey?: string | null;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  reason?: string;
}

let popoutCounter = 0;

function trimOrNull(value: string | null | undefined): string | null {
  if (!value) return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (!isPopoutKind(rawKind)) return null;
  const repoPath = trimOrNull(params.get("repo"));
  const target: PopoutTarget = { kind: rawKind, repoPath };
  const layoutId = trimOrNull(params.get("layout"));
  if (layoutId) target.layoutId = layoutId;
  const filePath = trimOrNull(params.get("file"));
  if (filePath) target.filePath = filePath;
  const threadKey = trimOrNull(params.get("thread"));
  if (threadKey) target.threadKey = threadKey;
  return target;
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHref?: string,
  options: PopoutUrlOptions = {},
): string {
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", kind);
  const cleanRepo = trimOrNull(repoPath);
  if (cleanRepo) {
    url.searchParams.set("repo", cleanRepo);
  } else {
    url.searchParams.delete("repo");
  }
  const cleanLayout = trimOrNull(options.layoutId);
  if (cleanLayout) {
    url.searchParams.set("layout", cleanLayout);
  } else {
    url.searchParams.delete("layout");
  }
  const cleanFile = trimOrNull(options.filePath);
  if (cleanFile) {
    url.searchParams.set("file", cleanFile);
  } else {
    url.searchParams.delete("file");
  }
  const cleanThread = trimOrNull(options.threadKey);
  if (cleanThread) {
    url.searchParams.set("thread", cleanThread);
  } else {
    url.searchParams.delete("thread");
  }
  return url.toString();
}

export function popoutWindowTitle(
  kind: PopoutKind,
  repoPath: string | null,
  layoutName?: string | null,
): string {
  const base =
    kind === "workspace"
      ? trimOrNull(layoutName)
        ? `Waylode Workspace: ${trimOrNull(layoutName)}`
        : "Waylode Workspace"
      : POPOUT_SURFACES[kind].windowTitle;
  if (!repoPath) return base;
  const leaf = repoPath.split(/[\\/]/).filter(Boolean).pop();
  return leaf ? `${base} — ${leaf}` : base;
}

export function popoutWindowSize(kind: PopoutKind): { width: number; height: number } {
  if (kind === "workspace") {
    return { width: 1360, height: 860 };
  }
  const spec = POPOUT_SURFACES[kind];
  return { width: spec.defaultWidth, height: spec.defaultHeight };
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
  layoutId?: string | null;
  layoutName?: string | null;
  filePath?: string | null;
  threadKey?: string | null;
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  // Keep the `waylode-popout-*` prefix so `src-tauri/capabilities/popout.json`
  // governs IPC access consistently across all detached windows.
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, {
    layoutId: deps.layoutId,
    filePath: deps.filePath,
    threadKey: deps.threadKey,
  });
  const title = popoutWindowTitle(kind, repoPath, deps.layoutName);
  const { width, height } = popoutWindowSize(kind);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, {
          url,
          title,
          width,
          height,
        });
      } else {
        const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
        const win = new WebviewWindow(label, {
          url,
          title,
          width,
          height,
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
