import { isTauri } from "../platform";
import type { ViewLoader } from "../components/LazyView.svelte";

export type PopoutKind =
  | "diff"
  | "terminal"
  | "files"
  | "mavi"
  | "agents"
  | "html-preview"
  | "worktrees"
  | "repo-map"
  | "tasks";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  filePath?: string;
  threadKey?: string;
}

export interface PopoutTargetOptions {
  filePath?: string | null;
  threadKey?: string | null;
}

export interface PopoutDescriptor {
  kind: PopoutKind;
  queryKey: PopoutKind;
  headerLabel: string;
  defaultSize: { width: number; height: number };
  title: (target: PopoutTarget) => string;
  load: ViewLoader;
  supportsFilePath?: boolean;
  supportsThreadKey?: boolean;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  reason?: string;
}

function pathLeaf(path: string | null | undefined): string | null {
  if (!path) return null;
  const leaf = path.split(/[\\/]/).filter(Boolean).pop();
  return leaf ?? null;
}

function formatPopoutTitle(base: string, target: PopoutTarget): string {
  const parts: string[] = [base];
  const fileLeaf = pathLeaf(target.filePath);
  if (fileLeaf) parts.push(fileLeaf);
  const repoLeaf = pathLeaf(target.repoPath);
  if (repoLeaf) parts.push(repoLeaf);
  return parts.join(" — ");
}

const loadDiffViewer: ViewLoader = () => import("../components/DiffViewer.svelte");
const loadTerminalPanel: ViewLoader = () => import("../components/TerminalPanel.svelte");
const loadFileViewer: ViewLoader = () => import("../components/FileViewer.svelte");
const loadMaviView: ViewLoader = () => import("../components/mavi/MaviView.svelte");
const loadAgentsView: ViewLoader = () => import("../components/AgentsView.svelte");
const loadHtmlPreviewViewer: ViewLoader = () => import("../components/files/HtmlPreviewViewer.svelte");
const loadWorktreesPanel: ViewLoader = () => import("../components/WorktreesPanel.svelte");
const loadRepoMapPanel: ViewLoader = () => import("../components/RepoMapPanel.svelte");
const loadTaskBoard: ViewLoader = () => import("../components/TaskBoard.svelte");

export const POPOUT_REGISTRY: Readonly<Record<PopoutKind, PopoutDescriptor>> = {
  diff: {
    kind: "diff",
    queryKey: "diff",
    headerLabel: "Detached Diff",
    defaultSize: { width: 1180, height: 820 },
    title: (target) => formatPopoutTitle("Waylode Diff", target),
    load: loadDiffViewer,
  },
  terminal: {
    kind: "terminal",
    queryKey: "terminal",
    headerLabel: "Detached Terminal",
    defaultSize: { width: 960, height: 620 },
    title: (target) => formatPopoutTitle("Waylode Terminal", target),
    load: loadTerminalPanel,
  },
  files: {
    kind: "files",
    queryKey: "files",
    headerLabel: "Detached Files",
    defaultSize: { width: 1200, height: 820 },
    title: (target) => formatPopoutTitle("Waylode Files", target),
    load: loadFileViewer,
    supportsFilePath: true,
  },
  mavi: {
    kind: "mavi",
    queryKey: "mavi",
    headerLabel: "Detached Mavi",
    defaultSize: { width: 1180, height: 820 },
    title: (target) => formatPopoutTitle("Waylode Mavi", target),
    load: loadMaviView,
    supportsThreadKey: true,
  },
  agents: {
    kind: "agents",
    queryKey: "agents",
    headerLabel: "Detached Agents",
    defaultSize: { width: 1120, height: 760 },
    title: (target) => formatPopoutTitle("Waylode Agents", target),
    load: loadAgentsView,
  },
  "html-preview": {
    kind: "html-preview",
    queryKey: "html-preview",
    headerLabel: "Detached HTML Preview",
    defaultSize: { width: 1120, height: 800 },
    title: (target) => formatPopoutTitle("Waylode HTML Preview", target),
    load: loadHtmlPreviewViewer,
    supportsFilePath: true,
  },
  worktrees: {
    kind: "worktrees",
    queryKey: "worktrees",
    headerLabel: "Detached Worktrees",
    defaultSize: { width: 900, height: 700 },
    title: (target) => formatPopoutTitle("Waylode Worktrees", target),
    load: loadWorktreesPanel,
  },
  "repo-map": {
    kind: "repo-map",
    queryKey: "repo-map",
    headerLabel: "Detached Code Map",
    defaultSize: { width: 1140, height: 780 },
    title: (target) => formatPopoutTitle("Waylode Code Map", target),
    load: loadRepoMapPanel,
  },
  tasks: {
    kind: "tasks",
    queryKey: "tasks",
    headerLabel: "Detached Tasks",
    defaultSize: { width: 1200, height: 820 },
    title: (target) => formatPopoutTitle("Waylode Tasks", target),
    load: loadTaskBoard,
  },
};

export const POPOUT_KINDS: readonly PopoutKind[] = Object.keys(POPOUT_REGISTRY) as PopoutKind[];

export function isPopoutKind(value: string | null | undefined): value is PopoutKind {
  return typeof value === "string" && Object.prototype.hasOwnProperty.call(POPOUT_REGISTRY, value);
}

export function getPopoutDescriptor(kind: PopoutKind): PopoutDescriptor {
  return POPOUT_REGISTRY[kind];
}

let popoutCounter = 0;

function normalizeParam(value: string | null | undefined): string | null {
  if (!value) return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (!isPopoutKind(rawKind)) return null;
  const descriptor = POPOUT_REGISTRY[rawKind];
  const repoPath = normalizeParam(params.get("repo"));
  const target: PopoutTarget = { kind: rawKind, repoPath };
  if (descriptor.supportsFilePath) {
    const filePath = normalizeParam(params.get("file"));
    if (filePath) target.filePath = filePath;
  }
  if (descriptor.supportsThreadKey) {
    const threadKey = normalizeParam(params.get("thread"));
    if (threadKey) target.threadKey = threadKey;
  }
  return target;
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHrefOrOptions?: string | (PopoutTargetOptions & { baseHref?: string }),
  extraOptions?: PopoutTargetOptions,
): string {
  const descriptor = POPOUT_REGISTRY[kind];
  const baseHref = typeof baseHrefOrOptions === "string" ? baseHrefOrOptions : baseHrefOrOptions?.baseHref;
  const options: PopoutTargetOptions =
    typeof baseHrefOrOptions === "object" && baseHrefOrOptions !== null
      ? baseHrefOrOptions
      : (extraOptions ?? {});

  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", descriptor.queryKey);

  const normalizedRepo = normalizeParam(repoPath);
  if (normalizedRepo) {
    url.searchParams.set("repo", normalizedRepo);
  } else {
    url.searchParams.delete("repo");
  }

  const normalizedFile = descriptor.supportsFilePath ? normalizeParam(options.filePath) : null;
  if (normalizedFile) {
    url.searchParams.set("file", normalizedFile);
  } else {
    url.searchParams.delete("file");
  }

  const normalizedThread = descriptor.supportsThreadKey ? normalizeParam(options.threadKey) : null;
  if (normalizedThread) {
    url.searchParams.set("thread", normalizedThread);
  } else {
    url.searchParams.delete("thread");
  }

  return url.toString();
}

export function popoutWindowTitle(
  kind: PopoutKind,
  repoPath: string | null,
  options?: PopoutTargetOptions,
): string {
  const descriptor = POPOUT_REGISTRY[kind];
  const target: PopoutTarget = { kind, repoPath };
  const filePath = descriptor.supportsFilePath ? normalizeParam(options?.filePath) : null;
  if (filePath) target.filePath = filePath;
  const threadKey = descriptor.supportsThreadKey ? normalizeParam(options?.threadKey) : null;
  if (threadKey) target.threadKey = threadKey;
  return descriptor.title(target);
}

export interface PopoutWindowDeps extends PopoutTargetOptions {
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
  const descriptor = POPOUT_REGISTRY[kind];
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const targetOptions: PopoutTargetOptions = {
    filePath: deps.filePath,
    threadKey: deps.threadKey,
  };
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, targetOptions);
  const title = popoutWindowTitle(kind, repoPath, targetOptions);
  const { width, height } = descriptor.defaultSize;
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
