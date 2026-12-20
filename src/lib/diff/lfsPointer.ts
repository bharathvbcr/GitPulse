// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { AnnotatedDiffLine } from "./wordDiff";

/** Canonical Git LFS v1 pointer specification URL. */
export const LFS_SPEC_V1 = "https://git-lfs.github.com/spec/v1";

const VERSION_LINE = `version ${LFS_SPEC_V1}`;
const OID_PREFIX = "oid sha256:";
const SIZE_PREFIX = "size ";
const STRICT_OID_RE = /^[0-9a-f]{64}$/;
const STRICT_SIZE_RE = /^(?:0|[1-9][0-9]*)$/;
const EXT_KEY_RE = /^ext-[0-9]+-[a-z0-9.-]+ \S+$/;

/**
 * Maximum number of content lines allowed in a single-side LFS pointer.
 * Standard v1 pointers are 3 lines (`version`, `oid`, `size`), plus optional
 * `ext-*` metadata lines. Capping scanning avoids walking large text diffs.
 */
const MAX_POINTER_LINES = 32;

/** Parsed metadata for one side of a Git LFS v1 pointer file. */
export interface LfsPointer {
  readonly version: string;
  readonly oid: string;
  readonly size: number;
}

/** Parsed old and new LFS pointer descriptors for a single-file diff. */
export interface LfsPointerDiff {
  readonly oldPointer: LfsPointer | null;
  readonly newPointer: LfsPointer | null;
}

/**
 * Validates that an LFS object ID is an exact 64-character lowercase hex SHA-256
 * digest with no path separators, dots, uppercase letters, or non-hex characters.
 */
export function isValidLfsOid(oid: string): boolean {
  return oid.length === 64 && STRICT_OID_RE.test(oid);
}

/**
 * Parses raw pointer lines (without diff +/-/space prefixes) into an {@link LfsPointer}.
 *
 * Exits on the very first non-empty line if it is not the canonical LFS v1
 * `version` header so ordinary text files pay near-zero cost.
 */
export function parseLfsPointerText(rawLines: readonly string[]): LfsPointer | null {
  if (rawLines.length === 0 || rawLines.length > MAX_POINTER_LINES) return null;

  let firstIdx = 0;
  while (firstIdx < rawLines.length && rawLines[firstIdx] === "") {
    firstIdx += 1;
  }
  if (firstIdx >= rawLines.length) return null;

  // Fast exit: the first line of every Git LFS v1 pointer must be `version <spec>`.
  const firstLine = rawLines[firstIdx].replace(/\r$/, "");
  if (firstLine !== VERSION_LINE) return null;

  let oid: string | null = null;
  let size: number | null = null;

  for (let i = firstIdx + 1; i < rawLines.length; i += 1) {
    const line = rawLines[i].replace(/\r$/, "");
    if (line === "") continue;

    if (line.startsWith(OID_PREFIX)) {
      if (oid !== null) return null;
      const candidate = line.slice(OID_PREFIX.length);
      if (!isValidLfsOid(candidate)) return null;
      oid = candidate;
      continue;
    }

    if (line.startsWith(SIZE_PREFIX)) {
      if (size !== null) return null;
      const rawSize = line.slice(SIZE_PREFIX.length);
      if (!STRICT_SIZE_RE.test(rawSize)) return null;
      const parsed = Number(rawSize);
      if (!Number.isSafeInteger(parsed) || parsed < 0) return null;
      size = parsed;
      continue;
    }

    if (EXT_KEY_RE.test(line)) {
      continue;
    }

    // Any unknown or malformed line disqualifies the file as an LFS pointer.
    return null;
  }

  if (oid === null || size === null) return null;
  return {
    version: LFS_SPEC_V1,
    oid,
    size,
  };
}

/**
 * Detects whether a single-file parsed diff represents a Git LFS v1 pointer
 * addition, deletion, or modification.
 *
 * Designed for O(1) early exit on large non-pointer text diffs: as soon as the
 * first content line of either side is not the LFS v1 `version` line, or body
 * lines exceed {@link MAX_POINTER_LINES}, detection aborts immediately without
 * scanning the rest of the diff.
 */
export function detectLfsPointerDiff(lines: readonly AnnotatedDiffLine[]): LfsPointerDiff | null {
  if (lines.length === 0) return null;

  let fileHeaders = 0;
  const oldLines: string[] = [];
  const newLines: string[] = [];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];

    if (line.type === "meta") {
      if (line.content.startsWith("diff --git ")) {
        fileHeaders += 1;
        if (fileHeaders > 1) return null;
      }
      continue;
    }

    if (line.type === "binary") return null;
    if (line.type === "hdr") continue;

    // Strip the leading unified diff marker (' ', '+', '-').
    const body = line.content.length > 0 ? line.content.slice(1) : "";

    if (line.type === "ctx") {
      if (oldLines.length === 0 && body.replace(/\r$/, "") !== VERSION_LINE) return null;
      if (newLines.length === 0 && body.replace(/\r$/, "") !== VERSION_LINE) return null;
      oldLines.push(body);
      newLines.push(body);
    } else if (line.type === "del") {
      if (oldLines.length === 0 && body.replace(/\r$/, "") !== VERSION_LINE) return null;
      oldLines.push(body);
    } else if (line.type === "add") {
      if (newLines.length === 0 && body.replace(/\r$/, "") !== VERSION_LINE) return null;
      newLines.push(body);
    }

    if (oldLines.length > MAX_POINTER_LINES || newLines.length > MAX_POINTER_LINES) {
      return null;
    }
  }

  if (oldLines.length === 0 && newLines.length === 0) return null;

  const oldPointer = oldLines.length > 0 ? parseLfsPointerText(oldLines) : null;
  const newPointer = newLines.length > 0 ? parseLfsPointerText(newLines) : null;

  // If a side had content lines that failed strict LFS v1 validation, treat the
  // diff as regular text rather than masking non-pointer edits behind a card.
  if (oldLines.length > 0 && oldPointer === null) return null;
  if (newLines.length > 0 && newPointer === null) return null;

  if (!oldPointer && !newPointer) return null;
  return { oldPointer, newPointer };
}
