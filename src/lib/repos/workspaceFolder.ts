// Pure helpers for default trusted workspace onboarding, clone path preview,
// and non-Git folder recovery.
//
// `repoNameFromUrl` mirrors `crate::engine::git_cli::repo_name_from_url` so
// `CloneModal` previews the exact checkout directory `GitWriter::clone_repo_with`
// will create.

import type { FolderListing } from "./trustedFolders";

/**
 * Derive the checkout directory name Git creates for `url`.
 *
 * Mirrors `crate::engine::git_cli::repo_name_from_url` in
 * `src-tauri/src/engine/git_cli.rs`: strips trailing `/` and `\`, strips
 * trailing `.git`, splits on both path separators, then splits on `:` for
 * SCP-style remotes (`git@host:owner/repo`) and Windows drive letters.
 */
export function repoNameFromUrl(url: string): string {
  const trimmed = url
    .trim()
    .replace(/[/\\]+$/, "")
    .replace(/(?:\.git)+$/, "");
  const segments = trimmed.split(/[/\\]/);
  const last = segments[segments.length - 1] ?? "";
  const colonParts = last.split(":");
  const candidate = colonParts[colonParts.length - 1] ?? "";
  return candidate.length > 0 ? candidate : "repo";
}

/**
 * Preview the resolved checkout path `GitWriter::clone_repo_with` will create
 * when cloning `url` into `targetDir`.
 *
 * Returns `null` when `targetDir` is blank. When `url` is blank, returns the
 * trimmed `targetDir` joined with a placeholder suffix only if requested; by
 * default returns `<targetDir>/<repoName>` once `url` has content, or
 * `<targetDir>` when `url` is empty.
 */
export function previewCloneDestination(targetDir: string, url: string): string | null {
  const rawDir = targetDir.trim();
  if (!rawDir) return null;
  const usesBackslash = rawDir.includes("\\") && !rawDir.includes("/");
  const sep = usesBackslash ? "\\" : "/";
  const isRootOnly = /^[/\\]+$/.test(rawDir) || /^[A-Za-z]:[/\\]+$/.test(rawDir);
  const base = isRootOnly ? rawDir.replace(/[/\\]+$/, sep) : rawDir.replace(/[/\\]+$/, "");
  const trimmedUrl = url.trim();
  if (!trimmedUrl) return base;
  const repoName = repoNameFromUrl(trimmedUrl);
  return isRootOnly ? `${base}${repoName}` : `${base}${sep}${repoName}`;
}

function normalizeForPrefix(path: string): string | null {
  const trimmed = path.trim();
  if (!trimmed) return null;
  let normalized = trimmed.replace(/\\/g, "/");
  // Collapse redundant slashes except leading UNC `//`.
  if (normalized.startsWith("//")) {
    normalized = "//" + normalized.slice(2).replace(/\/+/g, "/");
  } else {
    normalized = normalized.replace(/\/+/g, "/");
  }
  if (normalized.length > 1 && !/^[A-Za-z]:\/$/.test(normalized)) {
    normalized = normalized.replace(/\/+$/, "");
  }
  // Normalize Windows drive letter case (`C:/...` === `c:/...`).
  if (/^[A-Za-z]:(?:\/|$)/.test(normalized)) {
    normalized = normalized[0].toLowerCase() + normalized.slice(1);
  }
  return normalized;
}

/**
 * Component-wise containment check matching Rust's `Path::starts_with` semantics:
 * `/Users/alex/Projects2` is NOT inside `/Users/alex/Projects`, while
 * `/Users/alex/Projects` and `/Users/alex/Projects/app` ARE.
 */
export function isPathInsideFolder(candidatePath: string, folderPath: string): boolean {
  const candidate = normalizeForPrefix(candidatePath);
  const folder = normalizeForPrefix(folderPath);
  if (!candidate || !folder) return false;
  if (candidate === folder) return true;
  if (folder === "/" || /^[a-z]:\/$/.test(folder)) {
    return candidate.startsWith(folder);
  }
  return candidate.startsWith(`${folder}/`);
}

/**
 * Return the most specific live trusted folder covering `targetDir`, or `null`
 * if no live trusted folder covers it.
 */
export function coveringTrustedFolder(
  targetDir: string,
  folders: readonly FolderListing[],
): FolderListing | null {
  let best: FolderListing | null = null;
  let bestLen = -1;
  for (const entry of folders) {
    if (!entry.live) continue;
    if (!isPathInsideFolder(targetDir, entry.folder)) continue;
    const norm = normalizeForPrefix(entry.folder);
    const len = norm ? norm.length : 0;
    if (len > bestLen) {
      best = entry;
      bestLen = len;
    }
  }
  return best;
}

/**
 * Resolve the default workspace folder to prefill in `CloneModal`:
 * prefers a live trusted folder matching the stored preference, then the stored
 * preference itself when set, otherwise the first live trusted folder.
 */
export function resolveDefaultWorkspaceFolder(
  storedPreference: string | null,
  folders: readonly FolderListing[],
): string | null {
  const trimmed = typeof storedPreference === "string" ? storedPreference.trim() : "";
  if (trimmed) return trimmed;
  const firstLive = folders.find((entry) => entry.live);
  return firstLive ? firstLive.folder : null;
}

/**
 * Return the active trusted workspace folder to highlight in the banner:
 * prefers the stored preference if it is covered by a live trusted folder,
 * otherwise the first live trusted folder.
 */
export function activeTrustedWorkspaceFolder(
  storedPreference: string | null,
  folders: readonly FolderListing[],
): string | null {
  const trimmed = typeof storedPreference === "string" ? storedPreference.trim() : "";
  if (trimmed && coveringTrustedFolder(trimmed, folders)) {
    return trimmed;
  }
  const firstLive = folders.find((entry) => entry.live);
  return firstLive ? firstLive.folder : null;
}

const NOT_A_GIT_REPO = /^Not a Git repository:\s+\S/;

/**
 * True when `error` is the backend's exact refusal for an existing directory
 * that is not a Git repository (`validate_repo_path` in `git_cli.rs`).
 */
export function isNotAGitRepositoryError(error: unknown): boolean {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : typeof error === "object" && error !== null && "message" in error && typeof (error as { message: unknown }).message === "string"
          ? (error as { message: string }).message
          : "";
  return NOT_A_GIT_REPO.test(raw.trim());
}
