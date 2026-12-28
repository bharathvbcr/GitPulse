// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Parses GitHub fenced `suggestion` blocks in pull-request review comments,
 * builds diff previews against the thread's hunk context, and safely applies
 * suggestions to matching local checkout files.
 */

import { invoke } from "../ipc/invoke";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import type { FileBlob, SavedFile } from "../files/types";
import { unseenCharacters } from "../text/unseenCharacters";
import { formatError } from "../ui/formatError";

export type CommentSegment =
  | { readonly kind: "markdown"; readonly text: string }
  | {
      readonly kind: "suggestion";
      /** Raw suggested replacement lines (empty array deletes the target lines). */
      readonly lines: readonly string[];
      /** Joined suggested text for display or copy. */
      readonly code: string;
      /** 0-based index of this suggestion block inside the comment. */
      readonly index: number;
    };

export interface SuggestionDiffLine {
  readonly kind: "del" | "add";
  readonly text: string;
}

export interface BufferSuggestionTarget {
  /** 1-based inclusive start line in the file. */
  readonly startLine: number;
  /** 1-based inclusive end line in the file. */
  readonly endLine: number;
  /** Expected lines currently at `startLine..=endLine`, verified before writing. */
  readonly expectedOriginalLines: readonly string[] | null;
  /** Lines the diff shows right above `startLine`; they have to be there too. */
  readonly expectedLinesAbove?: readonly string[];
  /** Replacement lines from the fenced `suggestion` block. */
  readonly replacementLines: readonly string[];
}

export type ApplySuggestionBufferResult =
  | { readonly ok: true; readonly content: string }
  | {
      readonly ok: false;
      readonly reason: "invalid_range" | "unseen_characters" | "no_context" | "out_of_range" | "diverged";
      readonly message: string;
    };

export interface ApplySuggestionRequest {
  readonly filePath: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly expectedOriginalLines: readonly string[] | null;
  readonly expectedLinesAbove?: readonly string[];
  readonly replacementLines: readonly string[];
}

export type ApplyLocalSuggestionOutcome =
  | { readonly ok: true; readonly message: string }
  | { readonly ok: false; readonly message: string };

const OPENING_FENCE_RE = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*([^\s]*)[ \t]*$/;

/**
 * Splits a Markdown comment body into ordered prose segments and GitHub fenced
 * `suggestion` blocks. Non-suggestion code fences stay intact inside `markdown`
 * segments so MarkDev renders them normally.
 */
export function parseSuggestionBlocks(markdown: string): CommentSegment[] {
  if (!markdown) return [];
  const rawLines = markdown.replace(/\r\n/g, "\n").split("\n");
  const segments: CommentSegment[] = [];
  let mdLines: string[] = [];
  let suggestionIndex = 0;

  let inFence: { char: string; len: number; isSuggestion: boolean } | null = null;
  let suggestionLines: string[] = [];

  const flushMarkdown = () => {
    if (mdLines.length === 0) return;
    const text = mdLines.join("\n");
    if (text.trim().length > 0) {
      segments.push({ kind: "markdown", text });
    }
    mdLines = [];
  };

  for (const line of rawLines) {
    if (!inFence) {
      const match = OPENING_FENCE_RE.exec(line);
      if (match) {
        const fence = match[1];
        const info = match[2].toLowerCase();
        const isSuggestion = info === "suggestion";
        inFence = { char: fence[0], len: fence.length, isSuggestion };
        if (isSuggestion) {
          flushMarkdown();
          suggestionLines = [];
        } else {
          mdLines.push(line);
        }
      } else {
        mdLines.push(line);
      }
      continue;
    }

    // Check closing fence: same fence character, at least as long, nothing else on line.
    const trimmed = line.trim();
    const isClosing =
      trimmed.length >= inFence.len &&
      [...trimmed].every((ch) => ch === inFence!.char);

    if (isClosing) {
      if (inFence.isSuggestion) {
        segments.push({
          kind: "suggestion",
          lines: suggestionLines,
          code: suggestionLines.join("\n"),
          index: suggestionIndex++,
        });
        suggestionLines = [];
      } else {
        mdLines.push(line);
      }
      inFence = null;
      continue;
    }

    if (inFence.isSuggestion) {
      suggestionLines.push(line);
    } else {
      mdLines.push(line);
    }
  }

  // Unclosed suggestion fence: treat as plain markdown so we never apply a truncated block.
  if (inFence?.isSuggestion) {
    mdLines.push("```suggestion", ...suggestionLines);
  }
  flushMarkdown();
  return segments;
}

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

/**
 * Extracts the exact original lines for `[startLine..=endLine]` on `side`
 * (`"RIGHT"` or `"LEFT"`) from a thread's unified `diff_hunk`.
 *
 * Returns `null` when the hunk does not cover the requested line range.
 */
export function extractOriginalLinesFromHunk(
  diffHunk: string,
  startLine: number | null,
  endLine: number | null,
  side: string = "RIGHT",
): string[] | null {
  if (!diffHunk || endLine === null || endLine < 1) return null;
  const from = startLine !== null && startLine >= 1 && startLine <= endLine ? startLine : endLine;
  const count = endLine - from + 1;
  const rawLines = diffHunk.replace(/\r?\n$/, "").split(/\r?\n/);
  const wantLeft = side.toUpperCase() === "LEFT";

  const firstHeader = rawLines.length > 0 ? HUNK_HEADER_RE.exec(rawLines[0]) : null;
  if (firstHeader) {
    let oldNum = Number(firstHeader[1]);
    let newNum = Number(firstHeader[2]);
    const byLine = new Map<number, string>();

    for (let i = 1; i < rawLines.length; i += 1) {
      const line = rawLines[i];
      if (line.startsWith("@@")) {
        const nextHeader = HUNK_HEADER_RE.exec(line);
        if (nextHeader) {
          oldNum = Number(nextHeader[1]);
          newNum = Number(nextHeader[2]);
        }
        continue;
      }
      if (line.startsWith("\\")) continue;
      if (line.startsWith("+")) {
        if (!wantLeft) byLine.set(newNum, line.slice(1));
        newNum += 1;
      } else if (line.startsWith("-")) {
        if (wantLeft) byLine.set(oldNum, line.slice(1));
        oldNum += 1;
      } else {
        const content = line.startsWith(" ") ? line.slice(1) : line;
        if (wantLeft) byLine.set(oldNum, content);
        else byLine.set(newNum, content);
        oldNum += 1;
        newNum += 1;
      }
    }

    const out: string[] = [];
    for (let ln = from; ln <= endLine; ln += 1) {
      const found = byLine.get(ln);
      if (found === undefined) return null;
      out.push(found);
    }
    return out;
  }

  // Fallback when `diff_hunk` was tail-truncated without its `@@` header:
  // GitHub's review thread hunk always ends on `endLine`.
  const sideLines: string[] = [];
  for (const line of rawLines) {
    if (line.startsWith("\\") || line.startsWith("@@")) continue;
    if (line.startsWith("+")) {
      if (!wantLeft) sideLines.push(line.slice(1));
    } else if (line.startsWith("-")) {
      if (wantLeft) sideLines.push(line.slice(1));
    } else {
      sideLines.push(line.startsWith(" ") ? line.slice(1) : line);
    }
  }
  if (sideLines.length < count) return null;
  return sideLines.slice(sideLines.length - count);
}

/** Up to `count` lines the hunk shows right above `line`, nearest last; fewer where it starts sooner. */
export function linesAboveInHunk(diffHunk: string, line: number | null, side: string, count = 3): string[] {
  if (line === null) return [];
  for (let wanted = Math.min(count, line - 1); wanted > 0; wanted -= 1) {
    const found = extractOriginalLinesFromHunk(diffHunk, line - wanted, line - 1, side);
    if (found) return found;
  }
  return [];
}

/** Builds diff preview lines (removed original lines followed by added suggested lines). */
export function buildSuggestionDiffLines(
  originalLines: readonly string[] | null,
  replacementLines: readonly string[],
): SuggestionDiffLine[] {
  const diff: SuggestionDiffLine[] = [];
  if (originalLines) {
    for (const text of originalLines) {
      diff.push({ kind: "del", text });
    }
  }
  for (const text of replacementLines) {
    diff.push({ kind: "add", text });
  }
  return diff;
}

/** Line endings are the file's own, so a suggested line is taken without its carriage return. */
const withoutLineEnd = (line: string) => line.replace(/\r$/, "");

/** Why the lines of a suggestion must not go into a file, or null when they may. */
export function suggestionRefusal(replacementLines: readonly string[]): string | null {
  const found = unseenCharacters(replacementLines.map(withoutLineEnd));
  if (found.length === 0) return null;
  const named = found.slice(0, 3).join(", ") + (found.length > 3 ? ` and ${found.length - 3} more` : "");
  return `This suggestion contains characters that can't be seen or that change how the text reads (${named}), so Waylode won't apply it. If the change is right, type it in yourself.`;
}

/**
 * Applies a suggestion to an in-memory file buffer, verifying that the target
 * lines still match `expectedOriginalLines` before returning the patched text.
 * Preserves LF vs CRLF line endings and trailing newline.
 */
export function applySuggestionToBuffer(
  fileContent: string,
  target: BufferSuggestionTarget,
): ApplySuggestionBufferResult {
  if (target.startLine < 1 || target.endLine < target.startLine) {
    return {
      ok: false,
      reason: "invalid_range",
      message: "Suggestion does not reference a valid line range.",
    };
  }
  const refusal = suggestionRefusal(target.replacementLines);
  if (refusal) return { ok: false, reason: "unseen_characters", message: refusal };
  if (!target.expectedOriginalLines || target.expectedOriginalLines.length === 0) {
    return {
      ok: false,
      reason: "no_context",
      message: "Original diff context is unavailable; apply this suggestion manually.",
    };
  }
  const expectedCount = target.endLine - target.startLine + 1;
  if (target.expectedOriginalLines.length !== expectedCount) {
    return {
      ok: false,
      reason: "no_context",
      message: "Original diff context does not match the suggested line range.",
    };
  }

  const eol = fileContent.includes("\r\n") ? "\r\n" : "\n";
  const hasTrailingNewline = fileContent.endsWith("\n");
  const normalized = fileContent.replace(/\r\n/g, "\n");
  const body = hasTrailingNewline ? normalized.slice(0, -1) : normalized;
  const lines = body.length === 0 && !hasTrailingNewline ? [] : body.split("\n");

  if (target.endLine > lines.length) {
    return {
      ok: false,
      reason: "out_of_range",
      message: `Local file has only ${lines.length} line${lines.length === 1 ? "" : "s"}; cannot apply suggestion at line ${target.endLine}.`,
    };
  }

  const sliceStart = target.startLine - 1;
  for (let i = 0; i < expectedCount; i += 1) {
    const actual = lines[sliceStart + i];
    const expected = target.expectedOriginalLines[i].replace(/\r$/, "");
    if (actual !== expected) {
      return {
        ok: false,
        reason: "diverged",
        message: `Local line ${target.startLine + i} no longer matches the pull request diff.`,
      };
    }
  }

  // A line such as `}` is the same in many places, so what stands above it decides.
  const above = target.expectedLinesAbove ?? [];
  const aboveStart = sliceStart - above.length;
  if (aboveStart < 0 || above.some((text, i) => lines[aboveStart + i] !== text.replace(/\r$/, ""))) {
    return {
      ok: false,
      reason: "diverged",
      message: `The lines above line ${target.startLine} are not the ones in the pull request diff.`,
    };
  }

  const nextLines = [
    ...lines.slice(0, sliceStart),
    ...target.replacementLines.map(withoutLineEnd),
    ...lines.slice(target.endLine),
  ];
  const nextBody = nextLines.join(eol);
  const nextContent = nextLines.length > 0 && hasTrailingNewline ? `${nextBody}${eol}` : nextBody;
  return { ok: true, content: nextContent };
}

function isSafeRelativeRepoPath(filePath: string): boolean {
  if (!filePath || filePath.includes("\0") || filePath.startsWith("/") || filePath.startsWith("\\")) {
    return false;
  }
  const parts = filePath.split(/[\\/]/);
  return parts.every((part) => part !== "" && part !== "." && part !== "..");
}

/**
 * Reads the target file from the local checkout, verifies that the target lines
 * still match the pull request diff context, and writes the suggestion via the
 * policy-gated `cmd_write_file_content` IPC command with optimistic concurrency.
 */
export async function applySuggestionToLocalFile(
  repoPath: string,
  request: ApplySuggestionRequest,
): Promise<ApplyLocalSuggestionOutcome> {
  if (!repoPath.trim()) {
    return { ok: false, message: "No local repository checkout is open." };
  }
  if (!isSafeRelativeRepoPath(request.filePath)) {
    return { ok: false, message: "Refused to write outside the repository checkout." };
  }

  let blob: FileBlob;
  try {
    blob = await invoke<FileBlob>("cmd_get_file_blob", {
      repoPath,
      filePath: request.filePath,
      commitId: null,
      withDigest: true,
    });
  } catch (error) {
    return { ok: false, message: `Couldn't read ${request.filePath} in local checkout. ${formatError(error)}` };
  }

  if (blob.disk_base === "absent" || blob.text == null) {
    return { ok: false, message: `${request.filePath} does not exist in the local checkout.` };
  }
  if (blob.is_binary) {
    return { ok: false, message: `Cannot apply a text suggestion to binary file ${request.filePath}.` };
  }
  if (blob.invalid_utf8_bytes > 0) {
    return { ok: false, message: `${request.filePath} is not valid UTF-8; apply this suggestion manually.` };
  }

  const patched = applySuggestionToBuffer(blob.text, {
    startLine: request.startLine,
    endLine: request.endLine,
    expectedOriginalLines: request.expectedOriginalLines,
    expectedLinesAbove: request.expectedLinesAbove,
    replacementLines: request.replacementLines,
  });
  if (!patched.ok) {
    return { ok: false, message: patched.message };
  }

  try {
    const saved = await invoke<Guarded<SavedFile>>("cmd_write_file_content", {
      repoPath,
      filePath: request.filePath,
      content: patched.content,
      expectedBase: blob.disk_base ?? null,
      // The host checks the change for unseen characters again.
      outsideText: true,
    });
    harnessStore.recordVerdict(saved.policy, repoPath);
    const range =
      request.endLine > request.startLine
        ? `${request.filePath}:${request.startLine}-${request.endLine}`
        : `${request.filePath}:${request.startLine}`;
    return { ok: true, message: `Applied suggestion to ${range}.` };
  } catch (error) {
    return { ok: false, message: `Couldn't save ${request.filePath}. ${formatError(error)}` };
  }
}
