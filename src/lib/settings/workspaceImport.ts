import type { FolderPreview } from "../repos/trustedFolders";
import type { ImportedRepoEntry } from "./platformOps";

export interface ImportedRepoGroup {
  key: string;
  parentPath: string | null;
  label: string;
  repositories: ImportedRepoEntry[];
}

/**
 * Extracts the parent directory of a repository path for grouping and
 * trusted-folder inspection. Returns null for root paths, bare Windows drives
 * (`C:`), or paths inside a `.git` directory.
 */
export function parentDirOf(repoPath: string): string | null {
  const trimmed = repoPath.replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (cut <= 0) return null;
  const parent = trimmed.slice(0, cut);
  if (!parent || /^[A-Za-z]:$/.test(parent) || parent.split(/[\\/]/).includes(".git")) {
    return null;
  }
  return parent;
}

/**
 * Groups discovered repositories by parent directory in first-seen order.
 */
export function groupImportedRepositories(repositories: readonly ImportedRepoEntry[]): ImportedRepoGroup[] {
  const groups = new Map<string, ImportedRepoGroup>();
  for (const repo of repositories) {
    const parentPath = parentDirOf(repo.path);
    const key = parentPath ?? "__other__";
    let group = groups.get(key);
    if (!group) {
      group = {
        key,
        parentPath,
        label: parentPath ?? "Other locations",
        repositories: [],
      };
      groups.set(key, group);
    }
    group.repositories.push(repo);
  }
  return Array.from(groups.values());
}

/**
 * Whether a parent folder inspected by `cmd_inspect_trusted_folder` may be
 * offered a Trust folder button. Refused folders and already-trusted folders
 * never receive a Trust folder button.
 */
export function isFolderTrustEligible(preview: FolderPreview | null | undefined): preview is FolderPreview {
  return Boolean(preview && !preview.refused && !preview.trusted);
}

/**
 * Opens multiple selected existing repositories in order. Continues through
 * individual open failures and reports how many succeeded and failed.
 */
export async function openSelectedRepositories(
  paths: readonly string[],
  openRepo: (path: string) => Promise<boolean | void>,
): Promise<{ opened: number; failed: number }> {
  let opened = 0;
  let failed = 0;
  for (const path of paths) {
    try {
      const result = await openRepo(path);
      if (result === false) {
        failed += 1;
      } else {
        opened += 1;
      }
    } catch {
      failed += 1;
    }
  }
  return { opened, failed };
}
