// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { isCaseInsensitiveFs } from "../repos/paths";
import { isPromptLauncher } from "./launchRequests";
import type { LauncherKind } from "./tabs";

const SAFE_UNQUOTED_SHELL_PATH = /^[A-Za-z0-9_./:@+][A-Za-z0-9_./:@+-]*$/;

/** Strips embedded NUL bytes that cannot cross POSIX argv/PTY boundaries safely. */
function stripNul(value: string): string {
  return value.replace(/\0+/g, "");
}

/**
 * Formats one path for safe insertion into an interactive POSIX shell.
 *
 * Clean relative/absolute paths without spaces, shell metacharacters, or a
 * leading `-` stay unquoted for readability; everything else is wrapped in
 * POSIX single quotes with internal `'` escaped as `'\''`.
 */
export function posixShellQuote(rawPath: string): string {
  const clean = stripNul(rawPath);
  if (clean.length === 0) return "''";
  if (SAFE_UNQUOTED_SHELL_PATH.test(clean)) return clean;
  return `'${clean.replace(/'/g, "'\\''")}'`;
}

/**
 * Forward slashes, and a Windows path without the `\\?\` prefix that
 * canonicalizing adds: the repository carries it and a dropped file does not.
 * A path that starts with `/` is POSIX, where a backslash is part of a name.
 */
function normalizeSlashes(path: string): string {
  const clean = stripNul(path);
  if (/^\/(?!\/)/.test(clean)) return clean;
  return clean
    .replace(/\\/g, "/")
    .replace(/^\/\/[?.]\/UNC\//i, "//")
    .replace(/^\/\/[?.]\//, "");
}

/** One path segment as the file system compares it. */
function segmentKey(segment: string, caseInsensitive: boolean): string {
  const composed = segment.normalize("NFC");
  return caseInsensitive ? composed.toLowerCase() : composed;
}

function isAbsoluteAnyPlatform(path: string): boolean {
  return path.startsWith("/") || /^[A-Za-z]:\//.test(path);
}

function drivePrefixOf(path: string): string | null {
  return /^[A-Za-z]:\//.test(path) ? path[0].toLowerCase() : null;
}

function normalizePosixSegments(path: string): string[] | null {
  const out: string[] = [];
  const body = /^[A-Za-z]:\//.test(path) ? path.slice(2) : path;
  for (const part of body.split("/")) {
    if (!part || part === ".") continue;
    if (part === "..") {
      if (out.length === 0) return null;
      out.pop();
      continue;
    }
    out.push(part);
  }
  return out;
}

/**
 * Returns the clean slash-separated repository-relative path when `filePath`
 * resides inside `repoPath`, or `null` when it lies outside `repoPath`
 * (including `..` traversals that climb out of `repoPath`).
 */
export function relativeToRepo(
  filePath: string,
  repoPath: string,
  caseInsensitive = isCaseInsensitiveFs(),
): string | null {
  const normFile = normalizeSlashes(filePath);
  if (!normFile.trim()) return null;

  if (!isAbsoluteAnyPlatform(normFile)) {
    if (normFile === "." || normFile === "./") return ".";
    const segs = normalizePosixSegments(normFile);
    if (!segs) return null;
    return segs.length > 0 ? segs.join("/") : ".";
  }

  const normRepo = normalizeSlashes(repoPath).trim();
  if (!normRepo || !isAbsoluteAnyPlatform(normRepo)) return null;
  if (drivePrefixOf(normFile) !== drivePrefixOf(normRepo)) return null;
  const repoSegs = normalizePosixSegments(normRepo);
  const fileSegs = normalizePosixSegments(normFile);
  if (!repoSegs || !fileSegs || repoSegs.length === 0) return null;
  if (fileSegs.length < repoSegs.length) return null;
  for (let i = 0; i < repoSegs.length; i++) {
    if (segmentKey(fileSegs[i], caseInsensitive) !== segmentKey(repoSegs[i], caseInsensitive)) return null;
  }
  const relSegs = fileSegs.slice(repoSegs.length);
  return relSegs.length > 0 ? relSegs.join("/") : ".";
}

/**
 * Formats a file path (and optional 1-based line range) as an `@path` token
 * understood by Claude Code, Antigravity (`agy`), Codex, and Grok CLI.
 */
export function formatAgentReference(
  targetPath: string,
  repoPath: string,
  range?: { startLine: number; endLine?: number },
): string {
  const cleanTarget = stripNul(targetPath);
  if (!cleanTarget.trim()) return "";
  const display = relativeToRepo(cleanTarget, repoPath) ?? normalizeSlashes(cleanTarget);
  let suffix = "";
  if (range && Number.isFinite(range.startLine) && range.startLine >= 1) {
    const start = Math.floor(range.startLine);
    const end =
      range.endLine !== undefined && Number.isFinite(range.endLine)
        ? Math.floor(range.endLine)
        : start;
    suffix = end > start ? `#L${start}-L${end}` : `#L${start}`;
  }
  const combined = `${display}${suffix}`;
  if (/[\s"'`$\\]/.test(combined)) {
    const escaped = combined.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
    return `@"${escaped}"`;
  }
  return `@${combined}`;
}

/**
 * Quotes a path for a Windows shell. Double quotes are what `cmd.exe` knows,
 * and PowerShell reads them too; inside them PowerShell still expands `$` and
 * the backtick, so a path with either is single-quoted, which only it can run.
 */
export function windowsShellQuote(rawPath: string): string {
  const clean = stripNul(rawPath);
  if (/^[A-Za-z0-9_.:\\/@+][A-Za-z0-9_.:\\/@+-]*$/.test(clean)) return clean;
  return /[$`]/.test(clean) ? `'${clean.replace(/'/g, "''")}'` : `"${clean}"`;
}

/**
 * Formats one or more dropped/pasted file paths for the target terminal
 * session, trailing with a single space so multiple drops compose cleanly.
 *
 * `cwd` is the folder the session is in. A relative path is read from there, so
 * a path is shortened against it and stays absolute when it lies outside.
 */
export function formatDroppedPathsForSession(
  paths: readonly string[],
  options: { launcher: LauncherKind; repoPath: string; cwd?: string | null; windows?: boolean },
): string {
  const valid = paths.map(stripNul).filter((p) => p.trim().length > 0);
  if (valid.length === 0) return "";
  const base = options.cwd || options.repoPath;

  if (isPromptLauncher(options.launcher)) {
    const refs = valid.map((p) => formatAgentReference(p, base)).filter((r) => r.length > 0);
    return refs.length > 0 ? `${refs.join(" ")} ` : "";
  }

  const quote = options.windows ? windowsShellQuote : posixShellQuote;
  return `${valid.map((p) => quote(relativeToRepo(p, base) ?? p)).join(" ")} `;
}
