import type { PullRequestFile, PullRequestFilePatch } from "../github/types";

export interface DiffSurfaceFile {
  path: string;
  oldPath: string | null;
  status: string;
  additions: number;
  deletions: number;
  patch: string | null;
  patchOmitted: boolean;
  patchTruncated?: boolean;
  unavailableReason?: string | null;
}

/**
 * Merges paginated `PullRequestFile` entries with any on-demand patches fetched
 * via `cmd_github_pr_file_patch`.
 */
export function normalizePullRequestFiles(
  files: readonly PullRequestFile[],
  loadedPatches?: ReadonlyMap<string, PullRequestFilePatch>,
): DiffSurfaceFile[] {
  return files.map((file) => {
    const loaded = loadedPatches?.get(file.filename);
    const patch = file.patch ?? loaded?.patch ?? null;
    const patchOmitted = file.patch_omitted && patch === null;
    return {
      path: file.filename,
      oldPath: file.previous_filename,
      status: file.status,
      additions: file.additions,
      deletions: file.deletions,
      patch,
      patchOmitted,
      patchTruncated: loaded?.truncated ?? false,
      unavailableReason: loaded?.unavailable_reason ?? null,
    };
  });
}

function quoteIfNeeded(filePath: string): string {
  return /\s/.test(filePath) ? `"${filePath.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"` : filePath;
}

function formatFileHeader(file: DiffSurfaceFile): string[] {
  const oldPath = file.oldPath ?? file.path;
  const newPath = file.path;
  const aRef = quoteIfNeeded(`a/${oldPath}`);
  const bRef = quoteIfNeeded(`b/${newPath}`);
  const lines: string[] = [`diff --git ${aRef} ${bRef}`];
  if (file.status === "added") {
    lines.push("new file mode 100644");
    lines.push("--- /dev/null");
    lines.push(`+++ ${bRef}`);
  } else if (file.status === "removed" || file.status === "deleted") {
    lines.push("deleted file mode 100644");
    lines.push(`--- ${aRef}`);
    lines.push("+++ /dev/null");
  } else if (file.status === "renamed" && file.oldPath) {
    lines.push(`rename from ${file.oldPath}`);
    lines.push(`rename to ${file.path}`);
    lines.push(`--- ${aRef}`);
    lines.push(`+++ ${bRef}`);
  } else {
    lines.push(`--- ${aRef}`);
    lines.push(`+++ ${bRef}`);
  }
  return lines;
}

/**
 * Synthesizes a single unified diff document from normalized `DiffSurfaceFile[]`
 * so the shared `parseUnifiedDiff` + `buildOutline` + `VirtualList` engine can
 * render multi-file PRs with full syntax highlighting, split view, search, and minimap.
 */
export function buildUnifiedDiffFromFiles(files: readonly DiffSurfaceFile[]): string {
  if (files.length === 0) return "";
  const chunks: string[] = [];

  for (const file of files) {
    const rawPatch = file.patch?.trimEnd();
    if (rawPatch) {
      if (rawPatch.startsWith("diff --git ")) {
        chunks.push(rawPatch);
      } else {
        chunks.push([...formatFileHeader(file), rawPatch].join("\n"));
      }
      continue;
    }

    const header = formatFileHeader(file);
    if (file.unavailableReason) {
      header.push(`\\ ${file.unavailableReason}`);
    } else if (file.patchOmitted) {
      header.push("\\ Patch omitted by GitHub for this file — use Load patch to fetch it on demand.");
    } else if (file.status === "renamed") {
      header.push("\\ File renamed with no textual changes.");
    } else {
      header.push("\\ No textual diff available for this file.");
    }
    chunks.push(header.join("\n"));
  }

  return `${chunks.join("\n")}\n`;
}
