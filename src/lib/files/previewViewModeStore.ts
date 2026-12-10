import { get, writable, type Readable } from "svelte/store";
import { normalizeRepoRelativePath } from "./previewPath";

export interface PreviewViewModeRequest<Mode> {
  readonly repo: string | null;
  readonly path: string;
  readonly fallbackPath?: string;
  readonly mode: Mode;
  readonly at: number;
  readonly nonce: number;
}

export interface PreviewViewModeStoreOptions {
  readonly matchesPath: (path: string) => boolean;
  readonly maxPathLength: number;
  readonly ttlMs: number;
  readonly maxRememberedModes?: number;
}

export interface PreviewViewModeStore<Mode> {
  readonly requestStore: Readable<PreviewViewModeRequest<Mode> | null>;
  request(
    repo: string | null | undefined,
    path: string,
    mode: Mode,
    now?: number,
    fallbackPath?: string,
  ): boolean;
  peekMatch(
    request: PreviewViewModeRequest<Mode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): boolean;
  match(
    request: PreviewViewModeRequest<Mode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): { readonly mode: Mode; readonly nonce: number } | null;
  clearIfMatches(
    repo: string | null | undefined,
    path: string | null | undefined,
    now?: number,
  ): void;
  clear(): void;
  remember(repo: string | null | undefined, path: string, mode: Mode): void;
  recalled(repo: string | null | undefined, path: string): Mode | null;
  clearRemembered(): void;
}

const DEFAULT_MAX_REMEMBERED_MODES = 64;

function normalizeRepoKey(repo: string | null | undefined): string | null {
  if (!repo) return null;
  const normalized = repo.trim().replace(/[\\/]+$/, "");
  return normalized || null;
}

function rememberedModeKey(repo: string | null | undefined, path: string): string {
  return `${normalizeRepoKey(repo) ?? ""}\0${normalizeRepoRelativePath(path)}`;
}

/**
 * Creates an isolated one-shot view-mode request store and per-session LRU
 * remembered-mode cache for a previewable file format (e.g. SVG or HTML).
 */
export function createPreviewViewModeStore<Mode>(
  options: PreviewViewModeStoreOptions,
): PreviewViewModeStore<Mode> {
  const { matchesPath, maxPathLength, ttlMs } = options;
  const maxRememberedModes = options.maxRememberedModes ?? DEFAULT_MAX_REMEMBERED_MODES;

  const pendingMode = writable<PreviewViewModeRequest<Mode> | null>(null);
  let nextModeNonce = 1;
  const rememberedModes = new Map<string, Mode>();

  const requestStore: Readable<PreviewViewModeRequest<Mode> | null> = {
    subscribe: pendingMode.subscribe,
  };

  function request(
    repo: string | null | undefined,
    path: string,
    mode: Mode,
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

  function peekMatch(
    req: PreviewViewModeRequest<Mode> | null,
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
    req: PreviewViewModeRequest<Mode> | null,
    repo: string | null | undefined,
    path: string | null | undefined,
    now: number = Date.now(),
  ): { readonly mode: Mode; readonly nonce: number } | null {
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

  function remember(repo: string | null | undefined, path: string, mode: Mode): void {
    if (!path || maxRememberedModes <= 0) return;
    const key = rememberedModeKey(repo, path);
    if (rememberedModes.has(key)) rememberedModes.delete(key);
    rememberedModes.set(key, mode);
    if (rememberedModes.size > maxRememberedModes) {
      const oldest = rememberedModes.keys().next().value;
      if (oldest !== undefined) rememberedModes.delete(oldest);
    }
  }

  function recalled(repo: string | null | undefined, path: string): Mode | null {
    if (!path) return null;
    return rememberedModes.get(rememberedModeKey(repo, path)) ?? null;
  }

  function clearRemembered(): void {
    rememberedModes.clear();
  }

  return {
    requestStore,
    request,
    peekMatch,
    match,
    clearIfMatches,
    clear,
    remember,
    recalled,
    clearRemembered,
  };
}
