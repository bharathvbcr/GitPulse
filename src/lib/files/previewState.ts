import { get, writable, type Readable } from "svelte/store";
import { normalizeRepoRelativePath } from "./previewPath";

export type PreviewViewMode = "preview" | "split" | "code";
export type PreviewSplitDirection = "horizontal" | "vertical";
export type PreviewToolbarLayout = "inline" | "stacked";
export type PreviewLayoutMode = "unmeasured" | "wide" | "compact";

/** Container width threshold for side-by-side vs stacked Split mode. */
export const PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH = 620;
/** Container width threshold for inline vs stacked toolbar switcher. */
export const PREVIEW_TOOLBAR_INLINE_MIN_WIDTH = 560;

export interface PreviewLayout {
  readonly mode: PreviewLayoutMode;
  readonly splitDirection: PreviewSplitDirection;
  readonly toolbar: PreviewToolbarLayout;
}

export interface PreviewSplitLayoutChoice {
  readonly direction: PreviewSplitDirection;
  readonly canToggle: boolean;
}

export interface PreviewLayoutOptions {
  readonly splitHorizontalMinWidth?: number;
  readonly toolbarInlineMinWidth?: number;
}

/** Resolves toolbar placement and split orientation from measured viewer width. */
export function resolvePreviewLayout(
  width: number,
  options: PreviewLayoutOptions = {},
): PreviewLayout {
  if (!Number.isFinite(width) || width <= 0) {
    return {
      mode: "unmeasured",
      splitDirection: "horizontal",
      toolbar: "inline",
    };
  }
  const splitMin = options.splitHorizontalMinWidth ?? PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH;
  const toolbarMin = options.toolbarInlineMinWidth ?? PREVIEW_TOOLBAR_INLINE_MIN_WIDTH;
  const splitDirection: PreviewSplitDirection = width >= splitMin ? "horizontal" : "vertical";
  const toolbar: PreviewToolbarLayout = width >= toolbarMin ? "inline" : "stacked";
  return {
    mode: splitDirection === "horizontal" && toolbar === "inline" ? "wide" : "compact",
    splitDirection,
    toolbar,
  };
}

/**
 * Resolves the effective Split mode orientation from the measured viewer width
 * and the user's preferred direction. Narrow panes always stack vertically;
 * wide panes allow toggling between side-by-side (`horizontal`) and stacked
 * (`vertical`).
 */
export function resolveSplitDirection(
  width: number,
  preferred: PreviewSplitDirection = "horizontal",
  options: PreviewLayoutOptions = {},
): PreviewSplitLayoutChoice {
  const canToggle = resolvePreviewLayout(width, options).splitDirection === "horizontal";
  return {
    direction: canToggle ? preferred : "vertical",
    canToggle,
  };
}

/** Normalizes a repository path key by trimming whitespace and trailing slashes. */
export function normalizeRepoKey(repo: string | null | undefined): string | null {
  if (!repo) return null;
  const normalized = repo.trim().replace(/[\\/]+$/, "");
  return normalized || null;
}

/** Formats a byte count for preview size notices and inspector chips. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

export interface PreviewViewModeRequest {
  readonly repo: string | null;
  readonly path: string;
  readonly fallbackPath?: string;
  readonly mode: PreviewViewMode;
  readonly at: number;
  readonly nonce: number;
}

export interface PreviewViewModeStoreOptions {
  readonly isMatchingFile: (path: string) => boolean;
  readonly maxPathLength?: number;
  readonly ttlMs?: number;
  readonly maxRemembered?: number;
}

export interface PreviewViewModeStore {
  readonly requestStore: Readable<PreviewViewModeRequest | null>;
  readonly requestViewMode: (
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now?: number,
    fallbackPath?: string,
  ) => boolean;
  readonly peekViewModeMatch: (
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => boolean;
  readonly matchViewMode: (
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => { readonly mode: PreviewViewMode; readonly nonce: number } | null;
  readonly clearViewModeIfMatches: (
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => void;
  readonly clearViewMode: () => void;
  readonly rememberViewMode: (
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
  ) => void;
  readonly recalledViewMode: (
    repo: string | null | undefined,
    path: string,
  ) => PreviewViewMode | null;
  readonly clearRememberedViewModes: () => void;
}

/**
 * Creates an isolated one-shot right-click mode request store and per-session
 * LRU remembered-mode cache for a specific preview format (e.g. HTML or SVG).
 */
export function createPreviewViewModeStore(
  options: PreviewViewModeStoreOptions,
): PreviewViewModeStore {
  const maxPathLength = options.maxPathLength ?? 1024;
  const ttlMs = options.ttlMs ?? 30_000;
  const maxRemembered = options.maxRemembered ?? 64;
  const { isMatchingFile } = options;

  const pendingMode = writable<PreviewViewModeRequest | null>(null);
  let nextModeNonce = 1;

  const requestStore: Readable<PreviewViewModeRequest | null> = {
    subscribe: pendingMode.subscribe,
  };

  function requestViewMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now: number = Date.now(),
    fallbackPath?: string,
  ): boolean {
    const cleanPath = normalizeRepoRelativePath(path);
    if (!cleanPath || cleanPath.length > maxPathLength || !isMatchingFile(cleanPath)) return false;
    const cleanFallback = fallbackPath ? normalizeRepoRelativePath(fallbackPath) : undefined;
    pendingMode.set({
      repo: normalizeRepoKey(repo),
      path: cleanPath,
      ...(cleanFallback && cleanFallback !== cleanPath && isMatchingFile(cleanFallback)
        ? { fallbackPath: cleanFallback }
        : {}),
      mode,
      at: now,
      nonce: nextModeNonce++,
    });
    return true;
  }

  function peekViewModeMatch(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): boolean {
    if (!request || !path) return false;
    if (now - request.at > ttlMs) return false;
    const cleanPath = normalizeRepoRelativePath(path);
    if (request.path !== cleanPath && request.fallbackPath !== cleanPath) return false;
    const cleanRepo = normalizeRepoKey(repo);
    if (request.repo && cleanRepo && request.repo !== cleanRepo) return false;
    return true;
  }

  function matchViewMode(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): { readonly mode: PreviewViewMode; readonly nonce: number } | null {
    if (!request) return null;
    if (now - request.at > ttlMs) return null;
    if (!peekViewModeMatch(request, repo, path, now)) return null;
    return { mode: request.mode, nonce: request.nonce };
  }

  function clearViewModeIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): void {
    const current = get(pendingMode);
    if (!current) return;
    if (now - current.at > ttlMs || peekViewModeMatch(current, repo, path, now)) {
      pendingMode.set(null);
    }
  }

  function clearViewMode(): void {
    pendingMode.set(null);
  }

  const rememberedModes = new Map<string, PreviewViewMode>();

  function rememberedModeKey(repo: string | null | undefined, path: string): string {
    return `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;
  }

  function rememberViewMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
  ): void {
    if (!path) return;
    const key = rememberedModeKey(repo, path);
    if (rememberedModes.has(key)) rememberedModes.delete(key);
    rememberedModes.set(key, mode);
    if (rememberedModes.size > maxRemembered) {
      const oldest = rememberedModes.keys().next().value;
      if (oldest !== undefined) rememberedModes.delete(oldest);
    }
  }

  function recalledViewMode(
    repo: string | null | undefined,
    path: string,
  ): PreviewViewMode | null {
    if (!path) return null;
    return rememberedModes.get(rememberedModeKey(repo, path)) ?? null;
  }

  function clearRememberedViewModes(): void {
    rememberedModes.clear();
  }

  return {
    requestStore,
    requestViewMode,
    peekViewModeMatch,
    matchViewMode,
    clearViewModeIfMatches,
    clearViewMode,
    rememberViewMode,
    recalledViewMode,
    clearRememberedViewModes,
  };
}
