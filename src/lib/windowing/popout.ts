import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

export type PopoutKind = "diff" | "terminal";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  /** Opaque UUID issued by `PopoutBroker` (`cmd_popout_register`), when present. */
  id?: string;
}

export interface DiffPopoutDescriptor {
  kind: "diff";
  repo_path: string;
  selection_kind: string;
  file_path: string | null;
  is_staged: boolean;
  commit_id: string | null;
  compare_base: string | null;
  view_mode: "unified" | "split";
  follow_main: boolean;
}

export interface TerminalPopoutDescriptor {
  kind: "terminal";
  repo_path: string;
  session_id: string;
  launcher: string;
  title: string | null;
  source_window_label: string;
}

export type PopoutDescriptor = DiffPopoutDescriptor | TerminalPopoutDescriptor;

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  popoutId?: string;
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
  const rawId = params.get("id");
  const id = rawId && rawId.trim() ? rawId.trim() : undefined;
  return id ? { kind: rawKind, repoPath, id } : { kind: rawKind, repoPath };
}

export function buildPopoutUrl(kind: PopoutKind, repoPath: string | null, baseHref?: string): string {
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.searchParams.set("popout", kind);
  url.searchParams.delete("id");
  if (repoPath && repoPath.trim()) {
    url.searchParams.set("repo", repoPath.trim());
  } else {
    url.searchParams.delete("repo");
  }
  return url.toString();
}

/**
 * Builds a compact brokered popout URL containing only `?popout=diff|terminal&id=<popout_id>`,
 * avoiding URL length and query-encoding limits on complex diff or terminal metadata.
 */
export function buildBrokeredPopoutUrl(
  kind: PopoutKind,
  popoutId: string,
  baseHref?: string,
): string {
  const origin =
    baseHref ??
    (typeof window !== "undefined" && window.location?.href
      ? window.location.href
      : "http://localhost/");
  const url = new URL(origin);
  url.search = "";
  url.searchParams.set("popout", kind);
  url.searchParams.set("id", popoutId.trim());
  return url.toString();
}

export function popoutWindowTitle(kind: PopoutKind, repoPath: string | null): string {
  const base = kind === "diff" ? "Waylode Diff" : "Waylode Terminal";
  if (!repoPath) return base;
  const leaf = repoPath.split(/[\\/]/).filter(Boolean).pop();
  return leaf ? `${base} — ${leaf}` : base;
}

export async function registerPopoutDescriptor(descriptor: PopoutDescriptor): Promise<string> {
  return invoke<string>("cmd_popout_register", { descriptor });
}

export async function claimPopoutDescriptor(popoutId: string): Promise<PopoutDescriptor | null> {
  return invoke<PopoutDescriptor | null>("cmd_popout_claim", { popoutId });
}

export interface PrepareTerminalTransferInput {
  sessionId: string;
  popoutId: string;
  sourceWindowLabel: string;
  targetWindowLabel?: string | null;
  repoPath: string;
  launcher: string;
  title: string | null;
}

export async function prepareTerminalTransfer(
  input: PrepareTerminalTransferInput,
): Promise<boolean> {
  return invoke<boolean>("cmd_terminal_transfer_prepare", {
    sessionId: input.sessionId,
    popoutId: input.popoutId,
    sourceWindowLabel: input.sourceWindowLabel,
    targetWindowLabel: input.targetWindowLabel ?? null,
    repoPath: input.repoPath,
    launcher: input.launcher,
    title: input.title,
  });
}

export interface PopoutWindowDeps {
  tauri?: boolean;
  createWebviewWindow?: (
    label: string,
    options: { url: string; title: string; width: number; height: number },
  ) => Promise<void> | void;
  openBrowserWindow?: (url: string, label: string) => unknown;
  baseHref?: string;
  /** Optional brokered popout ID; when set, URL uses `?popout=<kind>&id=<popoutId>`. */
  popoutId?: string;
}

export async function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  popoutCounter += 1;
  const label = `waylode-popout-${kind}-${popoutCounter}`;
  const url = deps.popoutId
    ? buildBrokeredPopoutUrl(kind, deps.popoutId, deps.baseHref)
    : buildPopoutUrl(kind, repoPath, deps.baseHref);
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
      return {
        opened: true,
        mode: "tauri",
        label,
        url,
        ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
      };
    } catch (err) {
      return {
        opened: false,
        mode: "tauri",
        label,
        url,
        ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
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
        return {
          opened: true,
          mode: "browser",
          label,
          url,
          ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
        };
      }
      return {
        opened: false,
        mode: "browser",
        label,
        url,
        ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
        reason: "Browser blocked the popout window.",
      };
    } catch (err) {
      return {
        opened: false,
        mode: "browser",
        label,
        url,
        ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  return {
    opened: false,
    mode: "unavailable",
    label,
    url,
    ...(deps.popoutId ? { popoutId: deps.popoutId } : {}),
    reason: "Windowing is unavailable in this environment.",
  };
}

/**
 * Registers a typed popout descriptor with the Rust `PopoutBroker` and opens
 * the detached window with `?popout=diff|terminal&id=<popout_id>`.
 */
export async function openBrokeredPopoutWindow(
  descriptor: PopoutDescriptor,
  deps: Omit<PopoutWindowDeps, "popoutId"> & {
    register?: (descriptor: PopoutDescriptor) => Promise<string>;
  } = {},
): Promise<PopoutOpenResult> {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri) {
    return openPopoutWindow(descriptor.kind, descriptor.repo_path, deps);
  }
  const register = deps.register ?? registerPopoutDescriptor;
  const popoutId = await register(descriptor);
  return openPopoutWindow(descriptor.kind, descriptor.repo_path, {
    ...deps,
    popoutId,
  });
}
