import { get, writable, type Readable } from "svelte/store";
import type { PreviewViewMode } from "./previewLayout";
import { normalizeRepoRelativePath } from "./previewPath";

/** Default maximum path length accepted for a mode-override navigation request. */
export const DEFAULT_PREVIEW_MODE_MAX_PATH = 1024;
/** Default duration a one-shot view mode request remains collectable. */
export const DEFAULT_PREVIEW_MODE_TTL_MS = 30_000;
/** Default LRU capacity for remembered per-file view modes within a session. */
export const DEFAULT_MAX_REMEMBERED_MODES = 64;

export interface PreviewViewModeRequest {
  readonly repo: string | null;
  readonly path: string;
  readonly fallbackPath?: string;
  readonly mode: PreviewViewMode;
  readonly at: number;
  readonly nonce: number;
}

export interface PreviewModeStoreOptions {
  readonly matchesPath: (path: string | null | undefined) => boolean;
  readonly maxPathLength?: number;
  readonly ttlMs?: number;
  readonly maxRemembered?: number;
}

export interface PreviewModeStore {
  /** Subscribe-only view so mounted viewers react to right-click open requests. */
  readonly request: Readable<PreviewViewModeRequest | null>;
  requestViewMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now?: number,
    fallbackPath?: string,
  ): boolean;
  peekViewModeMatch(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): boolean;
  matchViewMode(
    request: PreviewViewModeRequest | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): { readonly mode: PreviewViewMode; readonly nonce: number } | null;
  clearViewModeIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): void;
  clearViewMode(): void;
  rememberViewMode(repo: string | null | undefined, path: string, mode: PreviewViewMode): void;
  recalledViewMode(repo: string | null | undefined, path: string): PreviewViewMode | null;
  clearRememberedViewModes(): void;
}

function normalizeRepoKey(repo: string | null | undefined): string | null {
  if (!repo) return null;
  const normalized = repo.trim().replace(/[\\/]+$/, "");
  return normalized || null;
}

/**
 * Creates an isolated one-shot mode-request store and 64-entry LRU remembered-mode
 * cache for a single previewable file format (e.g. HTML or SVG). Separate factory
 * instances ensure mode requests for one format never leak into another.
 */
export function createPreviewModeStore(options: PreviewModeStoreOptions): PreviewModeStore {
  const {
    matchesPath,
    maxPathLength = DEFAULT_PREVIEW_MODE_MAX_PATH,
    ttlMs = DEFAULT_PREVIEW_MODE_TTL_MS,
    maxRemembered = DEFAULT_MAX_REMEMBERED_MODES,
  } = options;

  const pendingMode = writable<PreviewViewModeRequest | null>(null);
  let nextModeNonce = 1;
  const rememberedModes = new Map<string, PreviewViewMode>();

  function rememberedModeKey(repo: string | null | undefined, path: string): string {
    return `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;
  }

  function requestViewMode(
    repo: string | null | undefined,
    path: string,
    mode: PreviewViewMode,
    now: number = Date.now(),
    fallbackPath?: string,
  ): boolean {
    const cleanPath = normalizeRepoRelativePath(path);
    if (!cleanPath || cleanPath.length > maxPathLength || !matchesPath(cleanPath)) return false;
    const cleanFallback = fallbackPath ? normalizeRepoRelativePath(fallbackPath) : undefined;
    pendingMode.set({
      repo: normalizeRepoKey(repo),
      path: cleanPath,
      ...(cleanFallback && cleanFallback !== cleanPath && matchesPath(cleanFallback)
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
    request: { subscribe: pendingMode.subscribe },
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
