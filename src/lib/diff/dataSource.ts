/**
 * Unified data-source adapter contract for `DiffViewer.svelte`.
 *
 * Local reviews (working tree, commits, comparisons) and remote pull request
 * reviews share one diff engine (`DiffViewer`, `DiffFileRail`, `viewedFilesStore`,
 * `buildSplitRows`, `ImageDiffViewer`, syntax highlighting, word diffs, minimap,
 * and keyboard shortcuts) by reading reactive state and capabilities from a
 * `DiffDataSource` instead of coupling directly to `repoStore` and `graphStore`.
 */

import type { Readable } from "svelte/store";
import type { FileBlob } from "../files/types";
import type { FileRail, RailEntry } from "./fileRail";
import { gitHeaderSides, parseHeaderPath, stripSidePrefix } from "./gitPaths";

/** Capability flags gating local-only UI controls, shortcuts, and effects. */
export interface DiffDataSourceCapabilities {
  /** Whether any local repository mutation (staging, committing) is permitted. */
  readonly localMutations: boolean;
  /** Whether hunk/line/file staging controls and `s`/`u` shortcuts are active. */
  readonly canStage: boolean;
  /** Whether "Open in preferred editor" and `o` shortcut are active. */
  readonly canOpenInEditor: boolean;
  /** Whether DevMap codeintel queries, impact chips, blast radius, and Go-to-Definition run. */
  readonly supportsCodeintel: boolean;
  /** Whether toggling `-w` ignore-whitespace diff refetch is supported. */
  readonly supportsIgnoreWhitespace: boolean;
  /** Whether hunk context expansion via local file reads is supported. */
  readonly supportsExpandContext: boolean;
  /** Whether agent turn checkpoints tab (`⌥T`) is offered. */
  readonly supportsTurns: boolean;
  /** Whether popping DiffViewer out to a detached window is offered. */
  readonly supportsPopout: boolean;
  /** Whether commit-to-commit compare is offered in the rail's history tab. */
  readonly supportsCompare: boolean;
  /** Whether picking the local working tree is offered in the rail's history tab. */
  readonly supportsWorkingTree: boolean;
}

/** One commit entry surfaced by a data source (e.g. PR commits in the rail). */
export interface DiffCommitEntry {
  readonly oid: string;
  readonly shortOid: string;
  readonly summary: string;
  readonly author: string;
  readonly committedDate: string;
}

/** One side (old or new) of a resolved image diff blob. */
export interface DiffImageSide {
  readonly blob: FileBlob | null;
  readonly path: string;
  readonly readError: string | null;
}

/** Reactive snapshot consumed by `DiffViewer.svelte`. */
export interface DiffDataSourceState {
  readonly repoPath: string | null;
  readonly selectedDiff: string;
  readonly selectedDiffPending: boolean;
  readonly selectedDiffError: string | null;
  readonly selectedDiffTruncated: boolean;
  readonly selectedDiffTruncationReason: string | null;
  readonly selectedFilePath: string | null;
  readonly selectedCommitId: string | null;
  readonly selectedCompareBase: string | null;
  readonly selectedIsStaged: boolean;
  readonly selectedIgnoreWhitespace: boolean;
  readonly selectionKind: "file" | "commit" | "range" | "compare";
  readonly rail: FileRail;
  readonly filesError: string | null;
  readonly changeLabel: string;
  readonly comparingLabel: string | null;
  readonly viewedScopeKey: string;
  readonly reviewScopeKey: string;
  readonly commits: readonly DiffCommitEntry[];
  readonly emptyMergeCommit: boolean;
  /** Optional PR number for review comment agent dispatch metadata. */
  readonly prNumber?: number;
}

/** Adapter interface implemented by `LocalRepoDiffSource` and `GitHubPrDiffSource`. */
export interface DiffDataSource {
  readonly kind: "local" | "github-pr";
  readonly capabilities: DiffDataSourceCapabilities;
  readonly state: Readable<DiffDataSourceState>;
  openRailEntry(entry: RailEntry): void | Promise<void>;
  selectCommit(commitId: string | null): void | Promise<void>;
  retryDiff(): void | Promise<void>;
  retryFiles?(): void | Promise<void>;
  setIgnoreWhitespace?(ignore: boolean): void;
  loadImageBlobs(
    filePath: string,
    commitId: string | null,
    baseId: string | null,
  ): Promise<{ oldSide: DiffImageSide; newSide: DiffImageSide }>;
  dispose?(): void;
}

/** Parsed per-file section extracted from a combined unified patch. */
export interface PatchFileSection {
  readonly entry: RailEntry;
  readonly patch: string;
  readonly binary: boolean;
}

/**
 * Splits a combined unified git diff (such as `gh pr diff` or a GitHub commit
 * diff) into per-file unified diff slices and `RailEntry` metadata, preserving
 * the exact `diff --git` header and hunks so `DiffViewer`'s `parseCache` and
 * `buildOutline` see canonical git diff text.
 */
export function splitPatchByFile(rawPatch: string): PatchFileSection[] {
  if (!rawPatch || !rawPatch.trim()) return [];
  const rawLines = rawPatch.split(/\r?\n/);
  const chunks: string[][] = [];
  let current: string[] | null = null;

  for (const line of rawLines) {
    if (line.startsWith("diff --git ")) {
      if (current) chunks.push(current);
      current = [line];
    } else if (current) {
      current.push(line);
    } else if (line.trim().length > 0) {
      current = [line];
    }
  }
  if (current) chunks.push(current);

  const sections: PatchFileSection[] = [];
  for (const chunk of chunks) {
    let path = "";
    let oldPath: string | undefined;
    let statusCode = "M";
    let additions = 0;
    let deletions = 0;
    let binary = false;
    let inHunk = false;

    for (const line of chunk) {
      if (line.startsWith("diff --git ")) {
        const sides = gitHeaderSides(line);
        if (sides) {
          path = sides[1];
          if (sides[0] !== sides[1]) oldPath = sides[0];
        }
        continue;
      }
      if (!inHunk) {
        if (line.startsWith("new file mode ")) {
          statusCode = "A";
          continue;
        }
        if (line.startsWith("deleted file mode ")) {
          statusCode = "D";
          continue;
        }
        if (line.startsWith("rename from ")) {
          statusCode = "R";
          oldPath = line.slice("rename from ".length).trim();
          continue;
        }
        if (line.startsWith("rename to ")) {
          statusCode = "R";
          path = line.slice("rename to ".length).trim();
          continue;
        }
        if (line.startsWith("copy from ")) {
          statusCode = "C";
          oldPath = line.slice("copy from ".length).trim();
          continue;
        }
        if (line.startsWith("copy to ")) {
          statusCode = "C";
          path = line.slice("copy to ".length).trim();
          continue;
        }
        if (
          line === "GIT binary patch" ||
          (line.startsWith("Binary files ") && line.endsWith(" differ"))
        ) {
          binary = true;
          continue;
        }
        if (line.startsWith("--- ")) {
          const parsed = parseHeaderPath(line);
          if (parsed === "/dev/null") {
            statusCode = "A";
          } else if (parsed) {
            const stripped = stripSidePrefix(parsed, "a");
            if (!path) path = stripped;
            if (!oldPath && path !== stripped) oldPath = stripped;
          }
          continue;
        }
        if (line.startsWith("+++ ")) {
          const parsed = parseHeaderPath(line);
          if (parsed === "/dev/null") {
            statusCode = "D";
          } else if (parsed) {
            path = stripSidePrefix(parsed, "b");
          }
          continue;
        }
      }
      if (line.startsWith("@@ ")) {
        inHunk = true;
        continue;
      }
      if (inHunk) {
        if (line.startsWith("+") && !line.startsWith("+++ ")) {
          additions += 1;
        } else if (line.startsWith("-") && !line.startsWith("--- ")) {
          deletions += 1;
        }
      }
    }

    if (!path) path = oldPath ?? "patch";
    sections.push({
      entry: {
        path,
        oldPath: oldPath && oldPath !== path ? oldPath : undefined,
        statusCode,
        additions,
        deletions,
        isStaged: false,
      },
      patch: chunk.join("\n"),
      binary,
    });
  }

  return sections;
}
