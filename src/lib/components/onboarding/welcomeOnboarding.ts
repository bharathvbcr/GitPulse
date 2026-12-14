import type { ImportedRepoEntry } from "../../settings/platformOps";
import type { FolderList } from "../../repos/trustedFolders";

export interface DiscoveredRepo {
  path: string;
  name: string;
  sources: string[];
  group: string | null;
}

export interface ParentRepoGroup {
  parentDir: string;
  parentLabel: string;
  repos: DiscoveredRepo[];
}

const DISMISS_STORAGE_KEY = "waylode.welcomeOnboardingDismissed.v1";

/** Returns the parent directory of a POSIX or Windows path, or null at a root/drive. */
export function parentDirectoryOf(rawPath: string): string | null {
  const trimmed = rawPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (cut <= 0) return null;
  const parent = trimmed.slice(0, cut);
  // Reject bare Windows drive prefixes like "C:" (drive-relative, not a folder).
  if (/^[A-Za-z]:$/.test(parent)) return null;
  return parent;
}

/** Last path segment for display, handling both `/` and `\` separators. */
export function folderDisplayName(rawPath: string): string {
  const trimmed = rawPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return rawPath;
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return cut >= 0 ? trimmed.slice(cut + 1) || trimmed : trimmed;
}

function normalizeKey(rawPath: string): string {
  const trimmed = rawPath.trim().replace(/[\\/]+$/, "");
  return trimmed.includes("\\") ? trimmed.replace(/\//g, "\\").toLowerCase() : trimmed;
}

/**
 * Groups discovered repositories that exist on disk by their shared parent
 * directory, deduplicating entries reported by multiple external tools.
 */
export function groupDiscoveredReposByParent(
  entries: readonly ImportedRepoEntry[],
): ParentRepoGroup[] {
  const byParent = new Map<
    string,
    { parentDir: string; repos: Map<string, DiscoveredRepo> }
  >();

  for (const entry of entries) {
    if (!entry.exists) continue;
    const trimmedPath = entry.path.trim();
    if (!trimmedPath) continue;
    const parentDir = parentDirectoryOf(trimmedPath);
    if (!parentDir) continue;

    const parentKey = normalizeKey(parentDir);
    let bucket = byParent.get(parentKey);
    if (!bucket) {
      bucket = { parentDir, repos: new Map() };
      byParent.set(parentKey, bucket);
    }

    const repoKey = normalizeKey(trimmedPath);
    const existing = bucket.repos.get(repoKey);
    if (existing) {
      if (entry.source && !existing.sources.includes(entry.source)) {
        existing.sources.push(entry.source);
      }
      if (!existing.group && entry.group) {
        existing.group = entry.group;
      }
    } else {
      bucket.repos.set(repoKey, {
        path: trimmedPath,
        name: entry.name.trim() || folderDisplayName(trimmedPath),
        sources: entry.source ? [entry.source] : [],
        group: entry.group ?? null,
      });
    }
  }

  return Array.from(byParent.values())
    .map(({ parentDir, repos }) => ({
      parentDir,
      parentLabel: folderDisplayName(parentDir),
      repos: Array.from(repos.values()).sort((a, b) => a.name.localeCompare(b.name)),
    }))
    .sort((a, b) => b.repos.length - a.repos.length || a.parentDir.localeCompare(b.parentDir));
}

/** First live trusted folder path, or null when none are live. */
export function firstLiveTrustedFolder(list: FolderList | null | undefined): string | null {
  if (!list?.folders?.length) return null;
  const first = list.folders.find((entry) => entry.live && entry.folder.trim().length > 0);
  return first ? first.folder : null;
}

/** Whether `targetDir` equals or sits inside any live trusted folder. */
export function isInsideTrustedFolder(
  targetDir: string,
  list: FolderList | null | undefined,
): boolean {
  const candidate = normalizeKey(targetDir);
  if (!candidate || !list?.folders?.length) return false;
  return list.folders.some((entry) => {
    if (!entry.live) return false;
    const folder = normalizeKey(entry.folder);
    if (!folder) return false;
    if (candidate === folder) return true;
    const sep = folder.includes("\\") ? "\\" : "/";
    return candidate.startsWith(`${folder}${sep}`);
  });
}

export function isWelcomeOnboardingDismissed(): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(DISMISS_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

export function dismissWelcomeOnboarding(): void {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(DISMISS_STORAGE_KEY, "1");
    }
  } catch {
    // Storage may be unavailable in restricted webviews; in-memory state still dismisses.
  }
}
