import { invoke } from "../ipc/invoke";
import type { InvokeFn } from "../stores/graphStore";
import { isFullyTrusted, type TrustPreview } from "./repositoryTrust";
import { announceTrustGranted } from "./trustExtension";
import type { FolderListing } from "./trustedFolders";

/** Mirrors `CloneDestinationPreview` in `src-tauri/src/engine/git_writer.rs`. */
export interface CloneDestinationPreview {
  resolved_path: string;
  exists: boolean;
  is_git_repo: boolean;
  target_is_repo: boolean;
  trusted_folder: string | null;
}

export const LAST_CLONE_DIR_STORAGE_KEY = "waylode:last-clone-dir";

export interface CloneStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function browserStorage(): CloneStorageLike | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** Reads the last-used clone parent directory from storage, or null when unset. */
export function loadLastCloneDir(storage: CloneStorageLike | null = browserStorage()): string | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(LAST_CLONE_DIR_STORAGE_KEY);
    const trimmed = raw?.trim() ?? "";
    return trimmed.length > 0 ? trimmed : null;
  } catch {
    return null;
  }
}

/** Persists the last-used clone parent directory so future clones prefill it. */
export function saveLastCloneDir(
  dir: string,
  storage: CloneStorageLike | null = browserStorage(),
): void {
  const trimmed = dir.trim();
  if (!storage || !trimmed) return;
  try {
    storage.setItem(LAST_CLONE_DIR_STORAGE_KEY, trimmed);
  } catch {
    // Quota or private-mode failure must never block a clone.
  }
}

/**
 * Extracts the single directory name a clone of `url` will land in.
 *
 * Mirrors `repo_name_from_url` in `src-tauri/src/engine/git_cli.rs` so the
 * live preview agrees with the backend on HTTPS, SSH (`git@host:org/repo.git`),
 * Windows local paths (`C:\src\repo`), and trailing slashes.
 */
export function repoNameFromUrl(url: string): string {
  const trimmed = url.trim().replace(/[\\/]+$/, "").replace(/\.git$/, "");
  const lastSegment = trimmed.split(/[\\/]/).pop() ?? "";
  const afterColon = lastSegment.split(":").pop() ?? "";
  return afterColon.length > 0 ? afterColon : "repo";
}

/** Joins a destination parent directory and repository folder name preserving path separator style. */
export function joinClonePath(parentDir: string, repoName: string): string {
  const trimmed = parentDir.trim();
  if (!trimmed) return repoName;
  const separator = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/";
  const base = trimmed.replace(/[\\/]+$/, "");
  if (!base) return `${separator}${repoName}`;
  return `${base}${separator}${repoName}`;
}

/**
 * Computes the local preview of the checkout path before the backend confirms
 * filesystem existence. When `targetIsParentDir` is true (the common case when
 * the user picks or prefills a parent projects directory), appends
 * `repoNameFromUrl(url)` just as `GitWriter::clone_repo_with` does.
 */
export function previewClonePath(
  url: string,
  targetDir: string,
  targetIsParentDir = true,
): string {
  const trimmedTarget = targetDir.trim();
  if (!trimmedTarget) return "";
  const trimmedUrl = url.trim();
  if (!targetIsParentDir || !trimmedUrl) return trimmedTarget;
  return joinClonePath(trimmedTarget, repoNameFromUrl(trimmedUrl));
}

function normalizeForPrefix(path: string): string {
  const unified = path.replace(/\\/g, "/").replace(/\/+$/, "");
  return unified;
}

/**
 * Returns the most specific live trusted folder that covers `resolvedPath`, or
 * null when no live trusted folder covers it.
 */
export function findCoveringTrustedFolder(
  resolvedPath: string,
  folders: readonly FolderListing[],
): FolderListing | null {
  const candidate = normalizeForPrefix(resolvedPath);
  if (!candidate) return null;
  let best: FolderListing | null = null;
  for (const entry of folders) {
    if (!entry.live) continue;
    const prefix = normalizeForPrefix(entry.folder);
    if (!prefix) continue;
    const matches = candidate === prefix || candidate.startsWith(`${prefix}/`);
    if (matches && (!best || prefix.length > normalizeForPrefix(best.folder).length)) {
      best = entry;
    }
  }
  return best;
}

/**
 * Selects the initial destination directory for `CloneModal` in priority order:
 * 1. Last-used clone parent directory
 * 2. First live trusted folder from `cmd_list_trusted_folders`
 * 3. Default home projects path from `cmd_default_clone_dir`
 */
export function pickDefaultCloneDir(options: {
  lastUsed: string | null;
  trustedFolders: readonly FolderListing[];
  homeDefault: string | null;
}): string {
  const lastUsed = options.lastUsed?.trim();
  if (lastUsed) return lastUsed;
  const firstTrusted = options.trustedFolders.find((entry) => entry.live && entry.folder.trim());
  if (firstTrusted) return firstTrusted.folder.trim();
  const homeDefault = options.homeDefault?.trim();
  if (homeDefault) return homeDefault;
  return "";
}

export interface CloneAndTrustOptions {
  url: string;
  targetDir: string;
  branch: string | null;
  depth: number | null;
  recurseSubmodules: boolean;
  progressId: string;
  trustAfterClone: boolean;
  coveredByTrustedFolder: boolean;
  onTrustConfirming?: () => void;
  openRepo: (path: string) => Promise<boolean>;
  invokeFn?: InvokeFn;
  storage?: CloneStorageLike | null;
}

/**
 * Clones a repository, optionally completes native trust confirmation before
 * opening the tab, and then hydrates the repository in `repoStore`.
 *
 * Trust always passes through the backend's native OS confirmation boundary
 * (`cmd_grant_repository_trust` -> `repository_trust::grant_confirmed`).
 */
export async function executeCloneAndTrust(options: CloneAndTrustOptions): Promise<string> {
  const invokeFn = options.invokeFn ?? invoke;
  const trimmedTarget = options.targetDir.trim();
  const clonedPath = await invokeFn<string>("cmd_clone_repo", {
    url: options.url.trim(),
    targetDir: trimmedTarget,
    options: {
      branch: options.branch,
      depth: options.depth,
      recurse_submodules: options.recurseSubmodules,
    },
    progressId: options.progressId,
  });

  saveLastCloneDir(trimmedTarget, options.storage);

  if (options.trustAfterClone && !options.coveredByTrustedFolder) {
    options.onTrustConfirming?.();
    const preview = await invokeFn<TrustPreview>("cmd_repository_trust", {
      repoPath: clonedPath,
    });
    if (!isFullyTrusted(preview)) {
      await invokeFn("cmd_grant_repository_trust", {
        repoPath: preview.path,
        expectedIdentity: preview.identity,
      });
      announceTrustGranted(preview.path);
    }
  }

  await options.openRepo(clonedPath);
  return clonedPath;
}
