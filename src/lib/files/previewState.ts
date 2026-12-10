import { get, writable, type Readable } from "svelte/store";
import { normalizeRepoRelativePath } from "./previewPath";

export type PreviewViewMode = "preview" | "split" | "code";
export type PreviewSplitDirection = "horizontal" | "vertical";
export type PreviewToolbarLayout = "inline" | "stacked";
export type PreviewLayoutMode = "unmeasured" | "wide" | "compact";

/** Default container width threshold for side-by-side vs stacked Split mode. */
export const PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH = 620;
/** Default container width threshold for inline vs stacked toolbar switcher. */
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

/** Resolves toolbar placement and split orientation from measured viewer width. */
export function resolvePreviewLayout(
  width: number,
  splitHorizontalMinWidth: number = PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH,
  toolbarInlineMinWidth: number = PREVIEW_TOOLBAR_INLINE_MIN_WIDTH,
): PreviewLayout {
  if (!Number.isFinite(width) || width <= 0) {
    return {
      mode: "unmeasured",
      splitDirection: "horizontal",
      toolbar: "inline",
    };
  }
  const splitDirection: PreviewSplitDirection =
    width >= splitHorizontalMinWidth ? "horizontal" : "vertical";
  const toolbar: PreviewToolbarLayout =
    width >= toolbarInlineMinWidth ? "inline" : "stacked";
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
  splitHorizontalMinWidth: number = PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH,
): PreviewSplitLayoutChoice {
  const canToggle = resolvePreviewLayout(width, splitHorizontalMinWidth).splitDirection === "horizontal";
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

/** Formats a byte count for preview size badges and size-limit notices. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

export interface PreviewViewModeRequest<TMode extends string = PreviewViewMode> {
  readonly repo: string | null;
  readonly path: string;
  readonly fallbackPath?: string;
  readonly mode: TMode;
  readonly at: number;
  readonly nonce: number;
}

export interface PreviewViewModeStoreOptions {
  readonly isValidFile: (path: string) => boolean;
  readonly maxPathLength: number;
  readonly ttlMs: number;
  readonly maxRemembered?: number;
}

export interface PreviewViewModeStore<TMode extends string = PreviewViewMode> {
  readonly request: Readable<PreviewViewModeRequest<TMode> | null>;
  requestViewMode(
    repo: string | null | undefined,
    path: string,
    mode: TMode,
    now?: number,
    fallbackPath?: string,
  ): boolean;
  peekViewModeMatch(
    request: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): boolean;
  matchViewMode(
    request: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): { readonly mode: TMode; readonly nonce: number } | null;
  clearViewModeIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): void;
  clearViewMode(): void;
  rememberViewMode(repo: string | null | undefined, path: string, mode: TMode): void;
  recalledViewMode(repo: string | null | undefined, path: string): TMode | null;
  clearRememberedViewModes(): void;
}

const DEFAULT_MAX_REMEMBERED_MODES = 64;

/**
 * Creates an isolated one-shot mode-request store and per-session remembered
 * view-mode cache for a preview format (HTML, SVG, etc.).
 */
export function createPreviewViewModeStore<TMode extends string = PreviewViewMode>(
  options: PreviewViewModeStoreOptions,
): PreviewViewModeStore<TMode> {
  const { isValidFile, maxPathLength, ttlMs } = options;
  const maxRemembered = options.maxRemembered ?? DEFAULT_MAX_REMEMBERED_MODES;

  const pendingMode = writable<PreviewViewModeRequest<TMode> | null>(null);
  let nextModeNonce = 1;
  const rememberedModes = new Map<string, TMode>();

  const request: Readable<PreviewViewModeRequest<TMode> | null> = {
    subscribe: pendingMode.subscribe,
  };

  function rememberedModeKey(repo: string | null | undefined, path: string): string {
    return `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;
  }

  function requestViewMode(
    repo: string | null | undefined,
    path: string,
    mode: TMode,
    now: number = Date.now(),
    fallbackPath?: string,
  ): boolean {
    const cleanPath = normalizeRepoRelativePath(path);
    if (!cleanPath || cleanPath.length > maxPathLength || !isValidFile(cleanPath)) return false;
    const cleanFallback = fallbackPath ? normalizeRepoRelativePath(fallbackPath) : undefined;
    pendingMode.set({
      repo: normalizeRepoKey(repo),
      path: cleanPath,
      ...(cleanFallback && cleanFallback !== cleanPath && isValidFile(cleanFallback)
        ? { fallbackPath: cleanFallback }
        : {}),
      mode,
      at: now,
      nonce: nextModeNonce++,
    });
    return true;
  }

  function peekViewModeMatch(
    pending: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): boolean {
    if (!pending || !path) return false;
    if (now - pending.at > ttlMs) return false;
    const cleanPath = normalizeRepoRelativePath(path);
    if (pending.path !== cleanPath && pending.fallbackPath !== cleanPath) return false;
    const cleanRepo = normalizeRepoKey(repo);
    if (pending.repo && cleanRepo && pending.repo !== cleanRepo) return false;
    return true;
  }

  function matchViewMode(
    pending: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): { readonly mode: TMode; readonly nonce: number } | null {
    if (!pending) return null;
    if (now - pending.at > ttlMs) return null;
    if (!peekViewModeMatch(pending, repo, path, now)) return null;
    return { mode: pending.mode, nonce: pending.nonce };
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

  function rememberViewMode(
    repo: string | null | undefined,
    path: string,
    mode: TMode,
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
  ): TMode | null {
    if (!path) return null;
    return rememberedModes.get(rememberedModeKey(repo, path)) ?? null;
  }

  function clearRememberedViewModes(): void {
    rememberedModes.clear();
  }

  return {
    request,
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
