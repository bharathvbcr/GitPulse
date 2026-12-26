// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Explorer filter language. Inspired by VS Code tree-find and GitHub-style
 * path pickers, but parsed in pure TypeScript so the 100k-path contract stays
 * testable without a webview.
 *
 * Text box:
 *   substring (default) | `*.ts` glob | `/regex/` | `~fuzzy`
 * Tokens mixed with the remainder:
 *   `is:staged` `is:unstaged` `is:untracked` `is:conflict` `is:modified`
 *   `ext:ts` (with or without a leading dot)
 *
 * Invalid regex fails closed: nothing matches, and `error` is set so the UI
 * can say why rather than pretending the tree is empty.
 */

import { fuzzyMatch } from "../branches/groupBranches";
import { hasUnboundedNesting } from "../text/lineSearch";

export type FileQueryKind = "all" | "substring" | "glob" | "regex" | "fuzzy";

export type FileStatusScope =
  | "all"
  | "staged"
  | "unstaged"
  | "untracked"
  | "conflict"
  | "modified";

export interface FileQuery {
  kind: FileQueryKind;
  /** Folded needle for substring/fuzzy; original source for glob/regex. */
  needle: string;
  regex: RegExp | null;
  status: FileStatusScope;
  /** Lowercase extension including the dot, e.g. `.ts`. Null means any. */
  ext: string | null;
  error: string | null;
}

const MAX_PATTERN_CHARS = 200;
const MAX_PATH_CHARS = 4096;

export interface ExplorerPathIntent {
  kind: "in-root" | "external";
  /** Cleaned path string to send to backend (no quotes, decoded file://, no :line:col) */
  rawPath: string;
  /** Relative path inside currentRoot when kind === "in-root" (empty string if exact root) */
  relativePath: string | null;
  /** Friendly folder display hint when kind === "external" */
  displayFolder: string;
  /** Friendly basename hint when kind === "external" */
  displayName: string;
  line: number | null;
  column: number | null;
}

const STATUS_TOKENS: Record<string, FileStatusScope> = {
  "is:staged": "staged",
  "is:unstaged": "unstaged",
  "is:untracked": "untracked",
  "is:conflict": "conflict",
  "is:conflicted": "conflict",
  "is:modified": "modified",
  "is:changed": "modified",
};

/**
 * Matches a single-segment `/body/flags` regex literal where `body` contains
 * no unescaped `/` (outside character classes) and `flags` only contains valid
 * explorer regex flags (`[ims]*`).
 *
 * Any `/`-prefixed string with an unescaped internal `/` (e.g.
 * `/Users/me/file.md`, `/Users/me/`) or a trailing segment that is not valid
 * flags (e.g. `/etc/hosts`, `/tmp/notes.md`) returns `null` so it can be
 * treated as a POSIX filesystem path rather than a regex.
 */
function parseRegexLiteral(input: string): { body: string; flags: string } | null {
  if (!input.startsWith("/") || input.length < 2) return null;
  let closeIdx = -1;
  let escaped = false;
  let inCharClass = false;
  for (let i = 1; i < input.length; i += 1) {
    const ch = input[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === "\\") {
      escaped = true;
      continue;
    }
    if (ch === "[" && !inCharClass) {
      inCharClass = true;
      continue;
    }
    if (ch === "]" && inCharClass) {
      inCharClass = false;
      continue;
    }
    if (ch === "/" && !inCharClass) {
      closeIdx = i;
      break;
    }
  }
  if (closeIdx <= 0) return null;
  const body = input.slice(1, closeIdx);
  const flags = input.slice(closeIdx + 1);
  if (!/^[ims]*$/.test(flags)) return null;
  return { body, flags };
}

interface UnwrappedPathCandidate {
  text: string;
  wasQuoted: boolean;
  wasFileUri: boolean;
  line: number | null;
  column: number | null;
}

/** Splits a trailing `:line` or `:line:column` off a path. */
export function stripLocationSuffix(input: string, allowBareWord: boolean): {
  text: string;
  line: number | null;
  column: number | null;
} {
  const match = /^([\s\S]+?):(\d+)(?::(\d+))?$/.exec(input);
  if (!match) return { text: input, line: null, column: null };
  const prefix = match[1];
  if (!prefix || prefix.endsWith("/") || prefix.endsWith("\\") || prefix.endsWith(":")) {
    return { text: input, line: null, column: null };
  }
  // Never misread a bare Windows drive prefix or filter token prefix (`is:`, `ext:`).
  if (/^[A-Za-z]$/.test(prefix)) return { text: input, line: null, column: null };
  if (!allowBareWord && /^(?:is|ext)$/i.test(prefix)) {
    return { text: input, line: null, column: null };
  }
  const line = Number.parseInt(match[2], 10);
  const column = match[3] !== undefined ? Number.parseInt(match[3], 10) : null;
  if (!Number.isSafeInteger(line) || line < 1) {
    return { text: input, line: null, column: null };
  }
  if (column !== null && (!Number.isSafeInteger(column) || column < 1)) {
    return { text: input, line: null, column: null };
  }
  return { text: prefix, line, column };
}

function decodeFileUri(input: string): string {
  const afterScheme = input.slice("file://".length);
  let decoded = afterScheme;
  try {
    decoded = decodeURIComponent(afterScheme);
  } catch {
    decoded = afterScheme;
  }
  if (/^localhost\//i.test(decoded)) {
    decoded = decoded.slice("localhost".length);
  }
  // `file:///C:/Users/...` -> `C:/Users/...`
  if (/^\/[A-Za-z]:(?:\/|$)/.test(decoded)) {
    return decoded.slice(1);
  }
  // `file://server/share/...` -> `//server/share/...`
  if (!decoded.startsWith("/") && !/^[A-Za-z]:(?:\/|$)/.test(decoded)) {
    return `//${decoded}`;
  }
  return decoded;
}

function unwrapPathCandidate(trimmed: string): UnwrappedPathCandidate {
  let text = trimmed;
  let wasQuoted = false;
  let line: number | null = null;
  let column: number | null = null;

  // Handle matching outer quotes around the entire string: `"..."` or `'...'`.
  if (
    text.length >= 2 &&
    ((text.startsWith('"') && text.endsWith('"')) ||
      (text.startsWith("'") && text.endsWith("'")))
  ) {
    wasQuoted = true;
    text = text.slice(1, -1).trim();
    const loc = stripLocationSuffix(text, true);
    text = loc.text;
    line = loc.line;
    column = loc.column;
  } else {
    // Handle quoted path followed by `:line` or `:line:col`: `"/a/b.ts":12:4`.
    const quotedWithLoc = /^(?:"([^"]+)"|'([^']+)'):(\d+)(?::(\d+))?$/.exec(text);
    if (quotedWithLoc) {
      const inner = (quotedWithLoc[1] ?? quotedWithLoc[2] ?? "").trim();
      const parsedLine = Number.parseInt(quotedWithLoc[3], 10);
      const parsedCol =
        quotedWithLoc[4] !== undefined ? Number.parseInt(quotedWithLoc[4], 10) : null;
      if (
        inner &&
        Number.isSafeInteger(parsedLine) &&
        parsedLine >= 1 &&
        (parsedCol === null || (Number.isSafeInteger(parsedCol) && parsedCol >= 1))
      ) {
        wasQuoted = true;
        text = inner;
        line = parsedLine;
        column = parsedCol;
      }
    } else if (!parseRegexLiteral(text)) {
      const loc = stripLocationSuffix(text, false);
      text = loc.text;
      line = loc.line;
      column = loc.column;
    }
  }

  let wasFileUri = false;
  if (/^file:\/\//i.test(text)) {
    wasFileUri = true;
    text = decodeFileUri(text);
    if (line === null) {
      const loc = stripLocationSuffix(text, true);
      text = loc.text;
      line = loc.line;
      column = loc.column;
    }
  }

  return { text, wasQuoted, wasFileUri, line, column };
}

function normalizePathSlashes(path: string): string {
  const replaced = path.replace(/\\/g, "/");
  const isUnc = replaced.startsWith("//") && replaced.length > 2 && replaced[2] !== "/";
  const collapsed = isUnc
    ? "//" + replaced.slice(2).replace(/\/{2,}/g, "/")
    : replaced.replace(/\/{2,}/g, "/");
  if (collapsed === "/" || collapsed === "~") return collapsed;
  if (collapsed === "~/") return "~";
  if (/^[A-Za-z]:\/$/.test(collapsed)) return collapsed;
  return collapsed.replace(/\/+$/, "");
}

function isWindowsDrivePath(path: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(path);
}

function isUncPath(path: string): boolean {
  return /^\\\\[^\\]/.test(path) || /^\/\/[^/]/.test(path);
}

function isHomePath(path: string): boolean {
  return path.startsWith("~/") || path.startsWith("~\\");
}

function isParentRelativePath(path: string): boolean {
  return path === ".." || path.startsWith("../") || path.startsWith("..\\");
}

function isPosixAbsolutePath(
  candidate: UnwrappedPathCandidate,
  originalTrimmed: string,
): boolean {
  if (!candidate.text.startsWith("/")) return false;
  if (candidate.wasFileUri) return true;
  if (!candidate.wasQuoted && parseRegexLiteral(originalTrimmed)) return false;
  if (candidate.wasQuoted && candidate.text.length > 1) return true;
  // Require at least a second `/` (e.g. `/etc/hosts`, `/Users/me/file.md`, `/Users/me/`)
  // so typing `/App` while composing a regex does not jump into external path mode.
  return candidate.text.indexOf("/", 1) !== -1;
}

function pathDisplayParts(cleanedPath: string): { displayFolder: string; displayName: string } {
  const trimmed =
    cleanedPath.length > 1 && !/^[A-Za-z]:\/$/.test(cleanedPath)
      ? cleanedPath.replace(/\/+$/, "")
      : cleanedPath;
  if (!trimmed || trimmed === "/" || trimmed === "~" || /^[A-Za-z]:\/$/.test(trimmed)) {
    return { displayFolder: trimmed, displayName: trimmed };
  }
  const lastSlash = trimmed.lastIndexOf("/");
  if (lastSlash === -1) {
    return { displayFolder: "", displayName: trimmed };
  }
  const displayName = trimmed.slice(lastSlash + 1);
  const rawParent = trimmed.slice(0, lastSlash);
  if (!rawParent) {
    return { displayFolder: "/", displayName };
  }
  if (/^[A-Za-z]:$/.test(rawParent)) {
    return { displayFolder: `${rawParent}/`, displayName };
  }
  return { displayFolder: rawParent, displayName };
}

function stripRootPrefix(normalizedPath: string, currentRoot: string | null): string | null {
  if (!currentRoot) return null;
  const normalizedRoot = normalizePathSlashes(currentRoot.trim());
  if (!normalizedRoot) return null;

  // Fold Windows drive letter casing so `c:/repo/a.ts` matches `C:/repo`.
  const foldDrive = (p: string): string =>
    /^[A-Za-z]:\//.test(p) ? p[0].toLowerCase() + p.slice(1) : p;
  const cmpPath = foldDrive(normalizedPath);
  const cmpRoot = foldDrive(normalizedRoot);

  if (cmpPath === cmpRoot) return "";

  let suffix: string | null = null;
  if (cmpRoot === "/" && cmpPath.startsWith("/")) {
    suffix = normalizedPath.slice(1);
  } else if (cmpRoot.endsWith("/") && cmpPath.startsWith(cmpRoot)) {
    suffix = normalizedPath.slice(normalizedRoot.length);
  } else if (cmpPath.startsWith(`${cmpRoot}/`)) {
    suffix = normalizedPath.slice(normalizedRoot.length + 1);
  }
  if (suffix === null) return null;

  const segments = suffix.split("/").filter((seg) => seg !== "" && seg !== ".");
  // Let the backend canonicalize paths containing `..` instead of guessing in-root containment.
  if (segments.some((seg) => seg === "..")) return null;
  return segments.join("/");
}

/**
 * Normalizes a relative path filter string: strips outer quotes and optional
 * `:line[:col]`, converts Windows backslashes to `/`, collapses repeated `/`
 * and `.` segments, and trims leading `./` and trailing `/`.
 */
export function normalizeFilterRelativePath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const unwrapped = unwrapPathCandidate(trimmed);
  const normalized = unwrapped.text.replace(/\\/g, "/");
  const segments = normalized.split("/").filter((seg) => seg !== "" && seg !== ".");
  return segments.join("/");
}

function hasFilterModifierToken(trimmed: string): boolean {
  for (const token of trimmed.split(/\s+/)) {
    const folded = token.toLowerCase();
    if (STATUS_TOKENS[folded] || folded.startsWith("ext:")) return true;
  }
  return false;
}

/**
 * Classifies an Explorer search input as an in-root or external filesystem path
 * intent, or returns `null` when the input is an ordinary filter query (empty,
 * regex, fuzzy, glob, status/ext filter, or plain filename/substring search).
 */
export function classifyExplorerPathInput(
  raw: string,
  currentRoot: string | null,
): ExplorerPathIntent | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_PATH_CHARS) return null;

  const candidate = unwrapPathCandidate(trimmed);
  if (!candidate.text || candidate.text.length > MAX_PATH_CHARS) return null;

  // Absolute, home, UNC, file://, or parent-relative filesystem paths are
  // classified before filter tokens, regex, fuzzy, or glob checks.
  const isExternalStyle =
    candidate.wasFileUri ||
    isHomePath(candidate.text) ||
    isWindowsDrivePath(candidate.text) ||
    isUncPath(candidate.text) ||
    isParentRelativePath(candidate.text) ||
    isPosixAbsolutePath(candidate, trimmed);

  if (isExternalStyle) {
    const cleaned = normalizePathSlashes(candidate.text);
    const relativeInsideRoot =
      !isHomePath(candidate.text) && !isParentRelativePath(cleaned)
        ? stripRootPrefix(cleaned, currentRoot)
        : null;

    if (relativeInsideRoot !== null) {
      const display = relativeInsideRoot
        ? pathDisplayParts(relativeInsideRoot)
        : pathDisplayParts(cleaned);
      return {
        kind: "in-root",
        rawPath: cleaned,
        relativePath: relativeInsideRoot,
        displayFolder: display.displayFolder,
        displayName: display.displayName,
        line: candidate.line,
        column: candidate.column,
      };
    }

    const display = pathDisplayParts(cleaned);
    return {
      kind: "external",
      rawPath: cleaned,
      relativePath: null,
      displayFolder: display.displayFolder,
      displayName: display.displayName,
      line: candidate.line,
      column: candidate.column,
    };
  }

  // Non-quoted regex literals, partial `/...` prefixes (e.g. typing `/App`),
  // fuzzy queries (`~foo`), filter tokens (`is:*`, `ext:*`), and globs
  // (`*.ts`, `src/**`) stay ordinary filter queries.
  if (!candidate.wasQuoted) {
    if (candidate.text.startsWith("/")) return null;
    if (parseRegexLiteral(trimmed)) return null;
    if (trimmed.startsWith("~")) return null;
    if (hasFilterModifierToken(trimmed)) return null;
    if (/[*?]/.test(candidate.text)) return null;
  }

  // Relative filesystem path inside the current root: `./...`, `.\...`,
  // `a/b`, `a\b`, `file.ts:42`, or explicitly quoted `"file.ts"`.
  const hasPathSignal =
    candidate.wasQuoted ||
    candidate.line !== null ||
    candidate.text.startsWith("./") ||
    candidate.text.startsWith(".\\") ||
    candidate.text.includes("/") ||
    candidate.text.includes("\\");

  if (!hasPathSignal) return null;

  const relativePath = normalizeFilterRelativePath(candidate.text);
  if (!relativePath) {
    // Bare `./` refers to the current root.
    if (candidate.text === "." || candidate.text === "./" || candidate.text === ".\\") {
      const display = currentRoot ? pathDisplayParts(normalizePathSlashes(currentRoot)) : { displayFolder: "", displayName: "" };
      return {
        kind: "in-root",
        rawPath: "",
        relativePath: "",
        displayFolder: display.displayFolder,
        displayName: display.displayName,
        line: candidate.line,
        column: candidate.column,
      };
    }
    return null;
  }

  // `./../other/file.md` escapes the current root -> resolve externally via backend.
  if (relativePath === ".." || relativePath.startsWith("../")) {
    const display = pathDisplayParts(relativePath);
    return {
      kind: "external",
      rawPath: relativePath,
      relativePath: null,
      displayFolder: display.displayFolder,
      displayName: display.displayName,
      line: candidate.line,
      column: candidate.column,
    };
  }

  const display = pathDisplayParts(relativePath);
  return {
    kind: "in-root",
    rawPath: relativePath,
    relativePath,
    displayFolder: display.displayFolder,
    displayName: display.displayName,
    line: candidate.line,
    column: candidate.column,
  };
}

export function emptyFileQuery(): FileQuery {
  return {
    kind: "all",
    needle: "",
    regex: null,
    status: "all",
    ext: null,
    error: null,
  };
}

function queryFromPathIntent(
  intent: ExplorerPathIntent,
  status: FileStatusScope,
  ext: string | null,
): FileQuery {
  if (intent.kind === "in-root") {
    const rel = intent.relativePath ?? "";
    if (!rel) {
      return { kind: "all", needle: "", regex: null, status, ext, error: null };
    }
    return {
      kind: "substring",
      needle: rel.toLowerCase(),
      regex: null,
      status,
      ext,
      error: null,
    };
  }
  return {
    kind: "substring",
    needle: intent.rawPath.toLowerCase(),
    regex: null,
    status,
    ext,
    error: null,
  };
}

export function parseFileQuery(raw: string, currentRoot?: string | null): FileQuery {
  const trimmed = raw.trim();
  if (!trimmed) return emptyFileQuery();

  // Check whole-input path intent first so spaces inside pasted paths are preserved
  // and deep filesystem paths (>200 chars) are not rejected by the regex/glob cap.
  if (trimmed.length > MAX_PATH_CHARS) {
    return {
      kind: "regex",
      needle: trimmed,
      regex: null,
      status: "all",
      ext: null,
      error: `Filter is longer than ${MAX_PATH_CHARS} characters`,
    };
  }

  const wholePathIntent = classifyExplorerPathInput(trimmed, currentRoot ?? null);
  if (wholePathIntent) {
    return queryFromPathIntent(wholePathIntent, "all", null);
  }

  let status: FileStatusScope = "all";
  let ext: string | null = null;
  const rest: string[] = [];

  for (const token of trimmed.split(/\s+/)) {
    const folded = token.toLowerCase();
    const mapped = STATUS_TOKENS[folded];
    if (mapped) {
      status = mapped;
      continue;
    }
    if (folded.startsWith("ext:")) {
      const value = folded.slice("ext:".length).replace(/^\./, "");
      if (value) ext = `.${value}`;
      continue;
    }
    rest.push(token);
  }

  const pattern = rest.join(" ").trim();
  if (!pattern) {
    return { kind: "all", needle: "", regex: null, status, ext, error: null };
  }

  // Handle paths combined with `is:*` / `ext:*` tokens (e.g. `is:staged ./src/a.ts`).
  const remainderPathIntent = classifyExplorerPathInput(pattern, currentRoot ?? null);
  if (remainderPathIntent) {
    return queryFromPathIntent(remainderPathIntent, status, ext);
  }

  if (pattern.length > MAX_PATTERN_CHARS) {
    return {
      kind: "regex",
      needle: pattern,
      regex: null,
      status,
      ext,
      error: `Filter is longer than ${MAX_PATTERN_CHARS} characters`,
    };
  }

  const regexLiteral = parseRegexLiteral(pattern);
  if (regexLiteral) {
    const compiled = compileRegex(regexLiteral.body, regexLiteral.flags);
    return {
      kind: "regex",
      needle: pattern,
      regex: compiled.regex,
      status,
      ext,
      error: compiled.error,
    };
  }

  if (pattern.startsWith("~")) {
    return {
      kind: "fuzzy",
      needle: pattern.slice(1).trim().toLowerCase(),
      regex: null,
      status,
      ext,
      error: null,
    };
  }

  if (/[*?]/.test(pattern)) {
    const compiled = globToRegExp(pattern);
    return {
      kind: "glob",
      needle: pattern,
      regex: compiled.regex,
      status,
      ext,
      error: compiled.error,
    };
  }

  return {
    kind: "substring",
    needle: pattern.toLowerCase(),
    regex: null,
    status,
    ext,
    error: null,
  };
}

export function matchesFileQuery(path: string, query: FileQuery): boolean {
  if (query.error) return false;
  if (query.ext) {
    const lower = path.toLowerCase();
    if (!lower.endsWith(query.ext)) return false;
  }
  if (query.kind === "all") return true;

  const lower = path.toLowerCase();
  const base = lower.slice(lower.lastIndexOf("/") + 1);

  switch (query.kind) {
    case "substring":
      return lower.includes(query.needle) || base.includes(query.needle);
    case "fuzzy":
      return query.needle.length === 0 || fuzzyMatch(query.needle, path);
    case "glob":
      if (!query.regex) return false;
      return query.regex.test(path) || query.regex.test(base);
    case "regex":
      return query.regex ? query.regex.test(path) : false;
    default:
      return true;
  }
}

/** Wall-clock ceiling for one filter pass over the path list. */
export const DEFAULT_FILTER_MAX_MILLIS = 200;

export interface FilteredPaths {
  paths: readonly string[];
  /**
   * True when the wall-clock budget stopped the scan before the end, so
   * `paths` is a prefix of the answer rather than the answer. The explorer
   * says so rather than presenting a partial tree as a complete one.
   */
  truncated: boolean;
}

/**
 * Filters the path list, under a wall-clock budget.
 *
 * The budget is the backstop behind {@link compileRegex}'s static refusal,
 * and it exists because that refusal cannot be complete. Classifying
 * catastrophic backtracking in general is undecidable in practice; the
 * predicate is an approximation tuned against measurements taken on V8, while
 * the shipped app runs on WKWebView's JavaScriptCore, whose regex engine
 * optimizes different shapes. A pattern that slips through therefore costs
 * one path's worth of backtracking instead of a hundred thousand — the
 * difference between a slow filter and a dead window.
 *
 * It cannot make a single `test` call return sooner: a JavaScript regex is
 * not interruptible. Both defences are needed, and neither is claimed to be
 * sufficient alone.
 */
export function filterPathsByFileQuery(
  paths: readonly string[],
  query: FileQuery,
  options: { maxMillis?: number } = {},
): FilteredPaths {
  if (query.error) return { paths: [], truncated: false };
  // The input itself, not a copy: see `mergeListedAndStatusPaths`.
  if (query.kind === "all" && !query.ext) return { paths, truncated: false };
  const deadline = Date.now() + Math.max(1, options.maxMillis ?? DEFAULT_FILTER_MAX_MILLIS);
  const kept: string[] = [];
  for (let i = 0; i < paths.length; i += 1) {
    // Checked every 256 paths, matching `lineSearch`: `Date.now()` on a
    // 100,000-path loop is itself measurable, and the overshoot is not.
    if ((i & 0xff) === 0 && i > 0 && Date.now() > deadline) {
      return { paths: kept, truncated: true };
    }
    if (matchesFileQuery(paths[i], query)) kept.push(paths[i]);
  }
  return { paths: kept, truncated: false };
}

/**
 * Compiles a user-typed `/pattern/flags`, refusing the shapes that hang.
 *
 * A quantified group wrapping an unbounded quantifier — `(a+)+`, `(\w+)+`,
 * `([a-z]+)*` — backtracks exponentially, and every compiled pattern here is
 * then run against **every path in the repository** by
 * {@link filterPathsByFileQuery}, whose stated contract is 100,000 paths. A
 * JavaScript regex is not interruptible: once `test` has started, no timeout,
 * budget or worker cancellation can shorten it. Refusing to compile is the
 * only thing that keeps the window responsive.
 *
 * Measured on this module before the guard: ONE 45-character path took 1.4 s
 * for `(a+)+$` and 2.7 s for `(\w+)+$`; fifty of them took 9 s.
 *
 * The predicate is imported rather than reimplemented — `lineSearch` already
 * makes this exact call for the diff and file-viewer search boxes, and it is
 * the same question with the same answer. This box was simply never wired to
 * it, so the one search surface that scans the most strings was the one left
 * unguarded.
 */
function compileRegex(
  body: string,
  flags: string,
): { regex: RegExp | null; error: string | null } {
  if (!body) return { regex: null, error: "Empty regular expression" };
  if (hasUnboundedNesting(body)) {
    return {
      regex: null,
      error: "Pattern can backtrack exponentially — remove the nested repeat",
    };
  }
  const safeFlags = flags.replace(/[^ims]/g, "");
  try {
    return { regex: new RegExp(body, safeFlags), error: null };
  } catch {
    return { regex: null, error: "Invalid regular expression" };
  }
}

/**
 * Converts a glob to a case-insensitive regex. `*` does not cross `/`;
 * `**` does. Character classes are treated as literals so a hostile `[a-z]*`
 * cannot become an unbounded regex.
 */
export function globToRegExp(glob: string): { regex: RegExp | null; error: string | null } {
  if (!glob || glob.length > MAX_PATTERN_CHARS) {
    return { regex: null, error: "Invalid glob" };
  }
  let source = "^";
  for (let i = 0; i < glob.length; i += 1) {
    const ch = glob[i];
    if (ch === "*" && glob[i + 1] === "*") {
      source += ".*";
      i += 1;
      if (glob[i + 1] === "/") i += 1;
      continue;
    }
    if (ch === "*") {
      source += "[^/]*";
      continue;
    }
    if (ch === "?") {
      source += "[^/]";
      continue;
    }
    if (/[.+^${}()|[\]\\]/.test(ch)) {
      source += `\\${ch}`;
      continue;
    }
    source += ch;
  }
  source += "$";
  try {
    return { regex: new RegExp(source, "i"), error: null };
  } catch {
    return { regex: null, error: "Invalid glob" };
  }
}
