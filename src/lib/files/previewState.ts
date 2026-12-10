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
export function resolvePreviewSplitDirection(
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

export interface PreviewViewModeStore {
  readonly request: Readable<PreviewViewModeRequest | null>;
  requestMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now?: number,
    fallbackPath?: string,
  ): boolean;
  peekMatch(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): boolean;
  match(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): { readonly mode: PreviewViewMode; readonly nonce: number } | null;
  clearIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): void;
  clear(): void;
  remember(repo: string | null | undefined, path: string, mode: PreviewViewMode): void;
  recall(repo: string | null | undefined, path: string): PreviewViewMode | null;
  clearRemembered(): void;
}

export interface PreviewViewModeStoreConfig {
  readonly matchesFile: (path: string | null | undefined) => boolean;
  readonly maxPathLength?: number;
  readonly ttlMs?: number;
  readonly maxRemembered?: number;
}

function normalizeRepoKey(repo: string | null | undefined): string | null {
  if (!repo) return null;
  const normalized = repo.trim().replace(/[\\/]+$/, "");
  return normalized || null;
}

function rememberedModeKey(repo: string | null | undefined, path: string): string {
  return `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;
}

/**
 * Creates an isolated one-shot mode-request store and per-session remembered
 * mode cache for a preview viewer format (HTML, SVG, etc.).
 */
export function createPreviewViewModeStore(
  config: PreviewViewModeStoreConfig,
): PreviewViewModeStore {
  const maxPathLength = config.maxPathLength ?? 1024;
  const ttlMs = config.ttlMs ?? 30_000;
  const maxRemembered = config.maxRemembered ?? 64;

  const pendingMode = writable<PreviewViewModeRequest | null>(null);
  let nextModeNonce = 1;
  const rememberedModes = new Map<string, PreviewViewMode>();

  const request: Readable<PreviewViewModeRequest | null> = {
    subscribe: pendingMode.subscribe,
  };

  function requestMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now: number = Date.now(),
    fallbackPath?: string,
  ): boolean {
    const cleanPath = normalizeRepoRelativePath(path);
    if (!cleanPath || cleanPath.length > maxPathLength || !config.matchesFile(cleanPath)) {
      return false;
    }
    const cleanFallback = fallbackPath ? normalizeRepoRelativePath(fallbackPath) : undefined;
    pendingMode.set({
      repo: normalizeRepoKey(repo),
      path: cleanPath,
      ...(cleanFallback && cleanFallback !== cleanPath && config.matchesFile(cleanFallback)
        ? { fallbackPath: cleanFallback }
        : {}),
      mode,
      at: now,
      nonce: nextModeNonce++,
    });
    return true;
  }

  function peekMatch(
    req: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): boolean {
    if (!req || !path) return false;
    if (now - req.at > ttlMs) return false;
    const cleanPath = normalizeRepoRelativePath(path);
    if (req.path !== cleanPath && req.fallbackPath !== cleanPath) return false;
    const cleanRepo = normalizeRepoKey(repo);
    if (req.repo && cleanRepo && req.repo !== cleanRepo) return false;
    return true;
  }

  function match(
    req: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): { readonly mode: PreviewViewMode; readonly nonce: number } | null {
    if (!req) return null;
    if (now - req.at > ttlMs) return null;
    if (!peekMatch(req, repo, path, now)) return null;
    return { mode: req.mode, nonce: req.nonce };
  }

  function clearIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): void {
    const current = get(pendingMode);
    if (!current) return;
    if (now - current.at > ttlMs || peekMatch(current, repo, path, now)) {
      pendingMode.set(null);
    }
  }

  function clear(): void {
    pendingMode.set(null);
  }

  function remember(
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

  function recall(
    repo: string | null | undefined,
    path: string,
  ): PreviewViewMode | null {
    if (!path) return null;
    return rememberedModes.get(rememberedModeKey(repo, path)) ?? null;
  }

  function clearRemembered(): void {
    rememberedModes.clear();
  }

  return {
    request,
    requestMode,
    peekMatch,
    match,
    clearIfMatches,
    clear,
    remember,
    recall,
    clearRemembered,
  };
}
