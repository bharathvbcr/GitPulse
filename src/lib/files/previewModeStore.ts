import { get, writable, type Readable } from "svelte/store";
import { normalizeRepoRelativePath } from "./previewPath";

export type PreviewViewMode = "preview" | "split" | "code";

/** Maximum path length accepted for a mode-override navigation request. */
export const MAX_PREVIEW_MODE_PATH = 1024;
/** How long a one-shot preview mode request remains collectable. */
export const PREVIEW_MODE_TTL_MS = 30_000;
/** Maximum number of per-file view modes remembered per preview store instance. */
export const MAX_REMEMBERED_PREVIEW_MODES = 64;

export interface PreviewViewModeRequest<TMode extends string = PreviewViewMode> {
  readonly repo: string | null;
  readonly path: string;
  readonly fallbackPath?: string;
  readonly mode: TMode;
  readonly at: number;
  readonly nonce: number;
}

export interface PreviewModeStoreOptions {
  readonly isSupportedFile: (path: string | null | undefined) => boolean;
  readonly maxPathLength?: number;
  readonly ttlMs?: number;
  readonly maxRememberedModes?: number;
}

export interface PreviewModeStore<TMode extends string = PreviewViewMode> {
  readonly requestStore: Readable<PreviewViewModeRequest<TMode> | null>;
  readonly request: (
    repo: string | null | undefined,
    path: string,
    mode: TMode,
    now?: number,
    fallbackPath?: string,
  ) => boolean;
  readonly peekMatch: (
    request: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => boolean;
  readonly match: (
    request: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => { readonly mode: TMode; readonly nonce: number } | null;
  readonly clearIfMatches: (
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ) => void;
  readonly clear: () => void;
  readonly remember: (repo: string | null | undefined, path: string, mode: TMode) => void;
  readonly recalled: (repo: string | null | undefined, path: string) => TMode | null;
  readonly clearRemembered: () => void;
}

function normalizeRepoKey(repo: string | null | undefined): string | null {
  if (!repo) return null;
  const normalized = repo.trim().replace(/[\\/]+$/, "");
  return normalized || null;
}

/**
 * Creates an isolated one-shot mode-request store and bounded LRU remembered-mode
 * cache for a preview domain (e.g. HTML vs SVG) so mode requests never leak across
 * unrelated preview types.
 */
export function createPreviewModeStore<TMode extends string = PreviewViewMode>(
  options: PreviewModeStoreOptions,
): PreviewModeStore<TMode> {
  const {
    isSupportedFile,
    maxPathLength = MAX_PREVIEW_MODE_PATH,
    ttlMs = PREVIEW_MODE_TTL_MS,
    maxRememberedModes = MAX_REMEMBERED_PREVIEW_MODES,
  } = options;

  const pendingMode = writable<PreviewViewModeRequest<TMode> | null>(null);
  let nextModeNonce = 1;
  const rememberedModes = new Map<string, TMode>();

  const rememberedModeKey = (repo: string | null | undefined, path: string) =>
    `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;

  function request(
    repo: string | null | undefined,
    path: string,
    mode: TMode,
    now: number = Date.now(),
    fallbackPath?: string,
  ): boolean {
    const cleanPath = normalizeRepoRelativePath(path);
    if (!cleanPath || cleanPath.length > maxPathLength || !isSupportedFile(cleanPath)) return false;
    const cleanFallback = fallbackPath ? normalizeRepoRelativePath(fallbackPath) : undefined;
    pendingMode.set({
      repo: normalizeRepoKey(repo),
      path: cleanPath,
      ...(cleanFallback && cleanFallback !== cleanPath && isSupportedFile(cleanFallback)
        ? { fallbackPath: cleanFallback }
        : {}),
      mode,
      at: now,
      nonce: nextModeNonce++,
    });
    return true;
  }

  function peekMatch(
    current: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): boolean {
    if (!current || !path || now - current.at > ttlMs) return false;
    const cleanPath = normalizeRepoRelativePath(path);
    if (current.path !== cleanPath && current.fallbackPath !== cleanPath) return false;
    const cleanRepo = normalizeRepoKey(repo);
    if (current.repo && cleanRepo && current.repo !== cleanRepo) return false;
    return true;
  }

  function match(
    current: PreviewViewModeRequest<TMode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): { readonly mode: TMode; readonly nonce: number } | null {
    if (!peekMatch(current, repo, path, now) || !current) return null;
    return { mode: current.mode, nonce: current.nonce };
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

  function remember(repo: string | null | undefined, path: string, mode: TMode): void {
    if (!path) return;
    const key = rememberedModeKey(repo, path);
    if (rememberedModes.has(key)) rememberedModes.delete(key);
    rememberedModes.set(key, mode);
    if (rememberedModes.size > maxRememberedModes) {
      const oldest = rememberedModes.keys().next().value;
      if (oldest !== undefined) rememberedModes.delete(oldest);
    }
  }

  return {
    requestStore: { subscribe: pendingMode.subscribe },
    request,
    peekMatch,
    match,
    clearIfMatches,
    clear: () => pendingMode.set(null),
    remember,
    recalled: (repo, path) => (path ? (rememberedModes.get(rememberedModeKey(repo, path)) ?? null) : null),
    clearRemembered: () => rememberedModes.clear(),
  };
}
