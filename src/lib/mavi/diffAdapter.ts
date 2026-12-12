/**
 * Adapts Mavi's attributed `ChangeEdit` hunks and unattributed
 * `cmd_mavi_file_diff` patches into unified diff inputs for `<CoreDiffView>`.
 *
 * Unapplied edits (`proposed`, `denied`, `failed`, `not_applied`), edits built
 * from tool input (`fromInput`), and remote SSH sessions (`isLocal === false`)
 * are marked read-only so local Git mutations stay disabled.
 */
import type { ChangeEdit, ChangeState } from "./changes";
import type { MaviHunk } from "./types";

export interface AdaptedMaviDiff {
  /** Unified diff text accepted by `<CoreDiffView>`. */
  readonly diff: string;
  /** Repo-relative (or remote) path for syntax detection, patch building, and comments. */
  readonly filePath: string;
  /** False for unnumbered `fromInput` proposed edits where line numbers are not yet known. */
  readonly numbered: boolean;
  /** True when local Git staging/discard mutations must be disabled. */
  readonly readOnly: boolean;
  /** True when the patch represents a binary file diff. */
  readonly binary: boolean;
  /** True when the backend truncated the patch (e.g. 256 KiB cap). */
  readonly truncated: boolean;
  /** Human-readable reason when `truncated` is true. */
  readonly truncationReason?: string;
}

const READ_ONLY_EDIT_STATES: ReadonlySet<ChangeState> = new Set([
  "proposed",
  "denied",
  "failed",
  "not_applied",
]);

const UNNUMBERED_HUNK_HEADER = "@@ -0,0 +0,0 @@ Proposed: line numbers are known once it is applied";

function formatGitHeaderPath(prefix: "a" | "b", filePath: string): string {
  const clean = filePath.replace(/^\/+/, "");
  return `${prefix}/${clean}`;
}

function normalizeHunkLine(raw: string): string {
  if (raw.startsWith("+") || raw.startsWith("-") || raw.startsWith(" ") || raw.startsWith("\\")) {
    return raw;
  }
  return ` ${raw}`;
}

/**
 * Serializes `MaviHunk[]` into a standard unified diff string that
 * `parseUnifiedDiff` and `buildFilePatchFromLines` consume directly.
 */
export function hunksToUnifiedDiff(
  filePath: string,
  hunks: readonly MaviHunk[],
  options: {
    numbered?: boolean;
    isNewFile?: boolean;
    isDeletedFile?: boolean;
  } = {},
): string {
  if (hunks.length === 0) return "";
  const numbered = options.numbered ?? true;
  const oldPath = options.isNewFile ? "/dev/null" : formatGitHeaderPath("a", filePath);
  const newPath = options.isDeletedFile ? "/dev/null" : formatGitHeaderPath("b", filePath);

  const out: string[] = [
    `diff --git ${formatGitHeaderPath("a", filePath)} ${formatGitHeaderPath("b", filePath)}`,
    `--- ${oldPath}`,
    `+++ ${newPath}`,
  ];

  for (const hunk of hunks) {
    const hasCoords = numbered && (hunk.oldStart > 0 || hunk.newStart > 0);
    const header = hasCoords
      ? `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`
      : UNNUMBERED_HUNK_HEADER;
    out.push(header);
    for (const line of hunk.lines) {
      out.push(normalizeHunkLine(line));
    }
  }

  return `${out.join("\n")}\n`;
}

/** Whether an attributed `ChangeEdit` must be rendered read-only (no local Git mutations). */
export function isEditReadOnly(edit: Pick<ChangeEdit, "state" | "fromInput">, isLocal: boolean): boolean {
  if (!isLocal) return true;
  if (edit.fromInput) return true;
  return READ_ONLY_EDIT_STATES.has(edit.state);
}

/**
 * Converts an attributed `ChangeEdit` into `<CoreDiffView>` input.
 */
export function adaptChangeEdit(
  filePath: string,
  edit: ChangeEdit,
  options: {
    isLocal: boolean;
    isNewFile?: boolean;
    isDeletedFile?: boolean;
  },
): AdaptedMaviDiff {
  const numbered = !edit.fromInput;
  const readOnly = isEditReadOnly(edit, options.isLocal);
  const isNewFile = options.isNewFile ?? (edit.toolName === "Write" && edit.hunks[0]?.oldLines === 0);
  const diff = hunksToUnifiedDiff(filePath, edit.hunks, {
    numbered,
    isNewFile,
    isDeletedFile: options.isDeletedFile,
  });

  return {
    diff,
    filePath,
    numbered,
    readOnly,
    binary: false,
    truncated: false,
  };
}

/**
 * Converts a raw `cmd_mavi_file_diff` unified patch string into `<CoreDiffView>` input
 * without static line truncation.
 */
export function adaptFilePatch(
  filePath: string,
  rawPatch: string,
  options: {
    isLocal: boolean;
    truncated?: boolean;
    truncationReason?: string;
  },
): AdaptedMaviDiff {
  const binary = /^Binary files /m.test(rawPatch) || /^GIT binary patch$/m.test(rawPatch);
  const truncated = Boolean(options.truncated);
  return {
    diff: rawPatch,
    filePath,
    numbered: true,
    readOnly: !options.isLocal,
    binary,
    truncated,
    truncationReason: truncated ? (options.truncationReason ?? "was cut at 256 KiB") : undefined,
  };
}

/**
 * Converts a raw list of `MaviHunk`s into a compact read-only `<CoreDiffView>` input
 * (used by `MaviApproval` and `MaviToolGroup` inline previews).
 */
export function adaptMaviHunks(
  filePath: string,
  hunks: readonly MaviHunk[],
  options: {
    numbered?: boolean;
    readOnly?: boolean;
  } = {},
): AdaptedMaviDiff {
  const numbered = options.numbered ?? true;
  return {
    diff: hunksToUnifiedDiff(filePath, hunks, { numbered }),
    filePath,
    numbered,
    readOnly: options.readOnly ?? true,
    binary: false,
    truncated: false,
  };
}
