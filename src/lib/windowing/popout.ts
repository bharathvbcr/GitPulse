// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { readSelectionParams, writeSelectionParams, type PopoutDiffSelection } from "./popoutSelection";

export type PopoutKind = "diff" | "terminal";

export interface PopoutTarget {
  kind: PopoutKind;
  repoPath: string | null;
  /** The diff a detached diff window opens on; absent when nothing was selected. */
  selection?: PopoutDiffSelection;
}

export interface PopoutOpenResult {
  opened: boolean;
  mode: "tauri" | "browser" | "unavailable";
  label: string;
  url: string;
  reason?: string;
}

let popoutCounter = 0;

/** FNV-1a, 64-bit, as 16 hex digits: a label may hold only letters, digits, `-` and `_`. */
function labelHash(input: string): string {
  let hash = 0xcbf29ce484222325n;
  for (let i = 0; i < input.length; i += 1) {
    hash = ((hash ^ BigInt(input.charCodeAt(i))) * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return hash.toString(16).padStart(16, "0");
}

/**
 * The window a popout opens in. A label must not depend on what this page has
 * opened so far: a reload of the main window forgets that, while the popouts it
 * opened stay on screen and a repeated label is refused.
 *
 * A diff is named by its repository and selection, so asking for one already
 * detached finds its window. Each terminal popout holds its own sessions, so
 * every one is a new window.
 */
function popoutWindowLabel(kind: PopoutKind, repoPath: string | null, selection?: PopoutDiffSelection): string {
  if (kind === "diff") {
    return `waylode-popout-diff-${labelHash(JSON.stringify([repoPath, selection ?? null]))}`;
  }
  popoutCounter += 1;
  return `waylode-popout-${kind}-${Date.now().toString(36)}-${popoutCounter}`;
}

/** Opens still running, by {@link openingKey}: a double click asks for the same window twice. */
const opening = new Map<string, Promise<PopoutOpenResult>>();

/** What is asked for, not the label: every terminal popout gets a label of its own. */
function openingKey(kind: PopoutKind, repoPath: string | null, deps: PopoutWindowDeps): string {
  return JSON.stringify([kind, repoPath, kind === "diff" ? (deps.selection ?? null) : null]);
}

export function parsePopoutQuery(search: string): PopoutTarget | null {
  if (!search) return null;
  const params = new URLSearchParams(search.startsWith("?") ? search.slice(1) : search);
  const rawKind = params.get("popout");
  if (rawKind !== "diff" && rawKind !== "terminal") return null;
  const rawRepo = params.get("repo");
  const repoPath = rawRepo && rawRepo.trim() ? rawRepo.trim() : null;
  const selection = rawKind === "diff" ? readSelectionParams(params) : null;
  return { kind: rawKind, repoPath, ...(selection ? { selection } : {}) };
}

export function buildPopoutUrl(
  kind: PopoutKind,
  repoPath: string | null,
  baseHref?: string,
  selection?: PopoutDiffSelection | null,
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
  if (kind === "diff" && selection) writeSelectionParams(url.searchParams, selection);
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
  /** The diff on screen, for the detached diff to open on. */
  selection?: PopoutDiffSelection | null;
}

export function openPopoutWindow(
  kind: PopoutKind,
  repoPath: string | null,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  const key = openingKey(kind, repoPath, deps);
  const running = opening.get(key);
  if (running) return running;
  const selection = kind === "diff" ? (deps.selection ?? undefined) : undefined;
  const label = popoutWindowLabel(kind, repoPath, selection);
  const open = openLabelled(label, kind, repoPath, selection, deps).finally(() => opening.delete(key));
  opening.set(key, open);
  return open;
}

/**
 * Opens a popout and hands `report` one sentence when it did not open. The
 * second click of a double click joins the first open, which reports for both.
 */
export async function openPopoutOrReport(
  kind: PopoutKind,
  repoPath: string | null,
  report: (message: string) => void,
  deps: PopoutWindowDeps = {},
): Promise<PopoutOpenResult> {
  const joined = opening.has(openingKey(kind, repoPath, deps));
  const result = await openPopoutWindow(kind, repoPath, deps);
  if (!result.opened && !joined) {
    const reason = result.reason?.trim();
    report(`Couldn't open the detached ${kind} window${reason ? `: ${reason}` : "."}`);
  }
  return result;
}

async function openLabelled(
  label: string,
  kind: PopoutKind,
  repoPath: string | null,
  selection: PopoutDiffSelection | undefined,
  deps: PopoutWindowDeps,
): Promise<PopoutOpenResult> {
  const url = buildPopoutUrl(kind, repoPath, deps.baseHref, selection);
  const title = popoutWindowTitle(kind, repoPath);
  const inTauri = deps.tauri ?? isTauri();

  if (inTauri) {
    try {
      const width = kind === "diff" ? 1180 : 960;
      const height = kind === "diff" ? 820 : 620;
      if (deps.createWebviewWindow) {
        await deps.createWebviewWindow(label, { url, title, width, height });
      } else {
        // Opened by the backend: on Windows the new webview must be given the
        // main window's browser arguments, which only it knows.
        await invoke("cmd_open_popout_window", {
          label,
          kind,
          repoPath,
          selection,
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
