// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Linkification for terminal output: which spans of a rendered line are
 * openable, and what opening them is allowed to mean.
 *
 * Terminal output is the least trusted text in the application. It is
 * whatever a shell, an agent CLI, a build tool, or a `curl` of a hostile
 * server decided to print, and a linkifier turns it into one click away from
 * the OS URL dispatcher and the repository's own file viewer. So the rules
 * here are allowlists that fail closed, not denylists:
 *
 *  - A URL is only a link when its scheme is one this module names. Anything
 *    else — `javascript:`, `data:`, `file:`, a registered app handler like
 *    `vscode:` or `smb:` — is not decorated, not hoverable, and not openable.
 *    Output that contains one renders as ordinary text, which is the honest
 *    result: refusing to linkify is visible, whereas a scheme check that only
 *    ran at click time would look identical to a safe link until it fired.
 *  - A file reference only resolves inside the session's repository. An
 *    absolute path elsewhere on disk, or a relative path that climbs out with
 *    `..`, resolves to null and never becomes a link. Terminal output naming
 *    `/etc/passwd` must not become a one-click read of it.
 *
 * Scanning is hand-rolled rather than regex-driven. Every pass over the text
 * is a single left-to-right walk with no backtracking, so a pathological line
 * costs time linear in its length instead of exponential in its structure —
 * the terminal's line length is attacker-chosen, which is exactly the input
 * that makes a nested-quantifier regex a freeze.
 */

/**
 * Schemes GitPulse will hand to the OS opener. Deliberately just the two web
 * schemes: every other scheme reaches a handler chosen by whatever is
 * installed on the machine, which is not a decision terminal output gets to
 * make. Compared lowercase; schemes are case-insensitive.
 */
export const OPENABLE_URL_SCHEMES: ReadonlySet<string> = new Set(["http", "https"]);

/**
 * How much of one logical (wrap-joined) line is scanned. A wrapped line can
 * be thousands of columns by thousands of rows; the cost of scanning it lands
 * on a mousemove, so the work is capped and the cap is reported rather than
 * being allowed to read as "this line has no links".
 */
export const MAX_SCAN_LENGTH = 8192;

/** Links reported for one logical line. A line of nothing but URLs is a
 * legitimate output shape and must not be able to allocate without bound. */
export const MAX_LINKS_PER_LINE = 64;

/** Longest URL that is still a URL. Beyond this the span is left as text. */
export const MAX_URL_LENGTH = 2048;

/** Longest path that is still a path, before any `:line:column` suffix. */
export const MAX_PATH_LENGTH = 1024;

export type TerminalLinkKind = "url" | "file";

export interface DetectedLink {
  /** Inclusive start index into the scanned text. */
  start: number;
  /** Exclusive end index into the scanned text. */
  end: number;
  /** The exact substring `[start, end)`. */
  text: string;
  kind: TerminalLinkKind;
}

export interface FileTarget {
  /** The path as written, separators untouched. */
  path: string;
  /** 1-based line, when the reference carried one. */
  line: number | null;
  /** 1-based column, when the reference carried one. */
  column: number | null;
}

export interface ResolvedFile {
  /** Repository-relative POSIX path — what `repoStore.selectFilePath` takes. */
  path: string;
  line: number | null;
  column: number | null;
}

const CHAR_COLON = 58;
const CHAR_SLASH = 47;
const CHAR_BACKSLASH = 92;
const CHAR_DOT = 46;

/**
 * Characters that end a bare token. Whitespace, control characters, Unicode
 * box-drawing glyphs (`U+2500..U+257F`), and common agent TUI bullets/prompts
 * are handled by code point so the set stays small and the test stays a
 * comparison rather than a lookup.
 *
 * The brackets and quotes are here because output quotes and parenthesises
 * paths constantly — `(src/a.ts:3)`, `"src/b.ts"`, `[src/c.ts]` — and the
 * delimiter is never part of the name. `=` is here so `--out=dist/x.js`
 * yields the path rather than the flag.
 */
const TOKEN_DELIMITERS = new Set([
  '"', "'", "`", "<", ">", "|", "(", ")", "[", "]", "{", "}", ",", ";", "*", "?", "=", "&",
]);

/** Common TUI chrome bullets/prompts (e.g. Claude Code) that often abut paths. */
const TUI_DELIMITER_CODES = new Set([
  0x23bf, // ⎿
  0x23fa, // ⏺
  0x2022, // •
  0x276f, // ❯
  0x203a, // ›
  0x2026, // …
]);

/** True for Unicode Box Drawing characters (`U+2500..U+257F`: `│`, `╭`, `─`, …). */
function isBoxDrawing(code: number): boolean {
  return code >= 0x2500 && code <= 0x257f;
}

/** True for space, tab, and every C0/C1 control code. */
function isBlankOrControl(code: number): boolean {
  return code <= 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f);
}

function isTokenChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    !isBlankOrControl(code) &&
    !isBoxDrawing(code) &&
    !TUI_DELIMITER_CODES.has(code) &&
    !TOKEN_DELIMITERS.has(ch)
  );
}

/**
 * Characters that end a URL. A much smaller set than `TOKEN_DELIMITERS`,
 * because almost everything that delimits a *path* is legal inside a URL:
 * `?`, `=`, `&` and `;` carry the query, `(` and `)` appear in article
 * titles, `,` in matrix parameters. Ending the scan at those truncates real
 * URLs silently — `https://x/a?b=1` becomes `https://x/a`, which still opens
 * and still looks right, so the loss is invisible at the click.
 *
 * What remains are characters that cannot appear unescaped in a URL and do
 * appear around one: the quote forms output wraps links in, the angle
 * brackets of `<https://…>`, the pipe of a shell, box-drawing borders, and
 * the backslash of a Windows path. The unbalanced tail is the trim's job, not
 * the scan's.
 */
const URL_TERMINATORS = new Set(['"', "'", "`", "<", ">", "|", "\\"]);

/**
 * `devmap clones` reports this and `isTokenChar` as one structural group, and
 * they are deliberately not merged. They are the same *shape* asking different
 * questions — where a path ends, and where a URL ends — and collapsing them
 * behind a which-set parameter would produce exactly the helper whose argument
 * means "actually do the other thing". The single shared implementation is
 * what truncated `https://x/a?b=1` to `https://x/a` before these were split.
 */
function isUrlChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return !isBlankOrControl(code) && !isBoxDrawing(code) && !URL_TERMINATORS.has(ch);
}

/** `a`-`z`, `A`-`Z`, `0`-`9`, `+`, `-`, `.` — RFC 3986 scheme characters. */
function isSchemeChar(code: number): boolean {
  return (
    (code >= 97 && code <= 122) ||
    (code >= 65 && code <= 90) ||
    (code >= 48 && code <= 57) ||
    code === 43 ||
    code === 45 ||
    code === 46
  );
}

function isAsciiLetter(code: number): boolean {
  return (code >= 97 && code <= 122) || (code >= 65 && code <= 90);
}

function isDigit(code: number): boolean {
  return code >= 48 && code <= 57;
}

/**
 * Drops the punctuation a sentence leaves stuck to the end of a URL.
 *
 * The bracket rule is the reason this is not a simple trailing-character
 * strip: `https://en.wikipedia.org/wiki/Shell_(computing)` ends in `)` that
 * belongs to the URL, while `(see https://example.com)` ends in one that does
 * not. Counting tells them apart — a closer is dropped only when the span
 * holds no opener to match it.
 */
function trimUrlTail(url: string): string {
  // Bracket counts for the whole string up front, then decremented as the
  // tail is stripped, so `counts` always describes `url.slice(0, end)`.
  // Recounting inside the loop instead would be quadratic in the URL length,
  // and the URL length comes from terminal output — a line of 2048 `)` would
  // buy four million character comparisons on a mousemove.
  const counts = new Map<string, number>([
    ["(", 0], [")", 0], ["[", 0], ["]", 0], ["{", 0], ["}", 0],
  ]);
  for (let i = 0; i < url.length; i++) {
    const existing = counts.get(url[i]);
    if (existing !== undefined) counts.set(url[i], existing + 1);
  }
  let end = url.length;
  for (;;) {
    if (end === 0) break;
    const ch = url[end - 1];
    if (ch === "." || ch === "," || ch === ";" || ch === ":" || ch === "!" || ch === "?" || ch === "'" || ch === '"') {
      end -= 1;
      continue;
    }
    const opener = ch === ")" ? "(" : ch === "]" ? "[" : ch === "}" ? "{" : null;
    if (opener && (counts.get(ch) ?? 0) > (counts.get(opener) ?? 0)) {
      counts.set(ch, (counts.get(ch) ?? 0) - 1);
      end -= 1;
      continue;
    }
    break;
  }
  return url.slice(0, end);
}

/**
 * Whether this URL may be handed to the OS opener.
 *
 * Parsed with the platform `URL` rather than string-matched: `http:/\/\x`
 * and percent-encoded scheme tricks are the whole reason a prefix comparison
 * is not enough. A URL that will not parse is not openable.
 */
export function isOpenableUrl(url: string): boolean {
  if (!url || url.length > MAX_URL_LENGTH) return false;
  // A control character or space inside the string means it was never one
  // token to begin with; `URL` tolerates some of them by stripping.
  for (let i = 0; i < url.length; i++) {
    if (isBlankOrControl(url.charCodeAt(i))) return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  // `protocol` keeps the trailing colon and is already lowercased.
  return OPENABLE_URL_SCHEMES.has(parsed.protocol.slice(0, -1));
}

/**
 * Cuts a sentence that names a parsed web address around the part that says whose site it is:
 * a user name, if there is one, the host and the port. Its end decides, so that has to stay in sight.
 */
export function splitAtHost(title: string): { before: string; host: string; after: string } {
  const from = title.indexOf("//") + 2;
  const to = title.indexOf("/", from);
  return { before: title.slice(0, from), host: title.slice(from, to), after: title.slice(to) };
}

function parsePositiveLineCol(digits: string): number | null {
  if (digits.length === 0 || digits.length > 9) return null;
  for (let i = 0; i < digits.length; i++) {
    if (!isDigit(digits.charCodeAt(i))) return null;
  }
  const value = Number(digits);
  return value >= 1 ? value : null;
}

/**
 * Parses a GitHub/Claude hash line anchor after `#`:
 * `L42`, `L42-L50`, `L42-50`, `L42C5`, `L42:5`, `L42C5-L50C10`.
 * Strictly linear and bounded — zero regex backtracking.
 */
function parseHashAnchor(frag: string): { line: number; column: number | null } | null {
  if (frag.length < 2 || frag.length > 32) return null;
  if (frag[0] !== "L" && frag[0] !== "l") return null;
  let pos = 1;
  while (pos < frag.length && isDigit(frag.charCodeAt(pos))) pos += 1;
  const line = parsePositiveLineCol(frag.slice(1, pos));
  if (line === null) return null;
  if (pos === frag.length) return { line, column: null };

  const consumeRangeEnd = (start: number): boolean => {
    if (start >= frag.length || frag[start] !== "-") return false;
    let idx = start + 1;
    if (idx < frag.length && (frag[idx] === "L" || frag[idx] === "l")) idx += 1;
    const endLineStart = idx;
    while (idx < frag.length && isDigit(frag.charCodeAt(idx))) idx += 1;
    if (parsePositiveLineCol(frag.slice(endLineStart, idx)) === null) return false;
    if (idx === frag.length) return true;
    if (frag[idx] === "C" || frag[idx] === "c" || frag[idx] === ":") {
      const endColStart = idx + 1;
      let colIdx = endColStart;
      while (colIdx < frag.length && isDigit(frag.charCodeAt(colIdx))) colIdx += 1;
      return colIdx === frag.length && parsePositiveLineCol(frag.slice(endColStart, colIdx)) !== null;
    }
    return false;
  };

  const sep = frag[pos];
  if (sep === "C" || sep === "c" || sep === ":") {
    const colStart = pos + 1;
    let colEnd = colStart;
    while (colEnd < frag.length && isDigit(frag.charCodeAt(colEnd))) colEnd += 1;
    const column = parsePositiveLineCol(frag.slice(colStart, colEnd));
    if (column === null) return null;
    if (colEnd === frag.length) return { line, column };
    return consumeRangeEnd(colEnd) ? { line, column } : null;
  }
  if (sep === "-") {
    return consumeRangeEnd(pos) ? { line, column: null } : null;
  }
  return null;
}

/**
 * Splits a `path:line:column`, `path#L<line>(-L<end>|C<col>|:<col>)`, or
 * `path(line[,col])` reference. Returns null when the token is not plausibly
 * a path at all, so callers never have to re-validate.
 *
 * A token qualifies when it contains a separator (`src/a.ts`, `.\a.rs`, `~/a`)
 * or when a line suffix makes the intent explicit (`main.rs:42`, `main.rs#L42`).
 * A bare word is left alone: linkifying every word in `cargo build` would be
 * noise, and noise in a security-relevant affordance trains people to click
 * past it.
 */
export function parseFileTarget(token: string): FileTarget | null {
  if (!token || token.length > MAX_PATH_LENGTH + 32) return null;
  // A URL is not a path, even though `https://x/y.ts` looks like one once the
  // scheme is ignored. URLs are claimed by the URL pass before this runs; this
  // is the guard for the case where they are not.
  if (token.includes("://")) return null;
  if (token.includes("\0")) return null;

  let path = token;
  let line: number | null = null;
  let column: number | null = null;

  // 1. GitHub/Claude hash anchor (`path#L42`, `path#L42-L50`, `path#L42C5`, `path#L42:5`).
  const hashIdx = path.lastIndexOf("#");
  if (hashIdx > 0 && hashIdx < path.length - 1) {
    const anchor = parseHashAnchor(path.slice(hashIdx + 1));
    if (anchor) {
      line = anchor.line;
      column = anchor.column;
      path = path.slice(0, hashIdx);
    }
  }

  // 2. Compiler/TS parenthesized location (`path(12)` or `path(12,5)`).
  if (line === null && path.endsWith(")")) {
    const openParen = path.lastIndexOf("(");
    if (openParen > 0) {
      const inner = path.slice(openParen + 1, path.length - 1);
      if (inner.length >= 1 && inner.length <= 20) {
        const comma = inner.indexOf(",");
        if (comma === -1) {
          const parsedLine = parsePositiveLineCol(inner);
          if (parsedLine !== null) {
            line = parsedLine;
            path = path.slice(0, openParen);
          }
        } else {
          const parsedLine = parsePositiveLineCol(inner.slice(0, comma));
          const parsedCol = parsePositiveLineCol(inner.slice(comma + 1));
          if (parsedLine !== null && parsedCol !== null) {
            line = parsedLine;
            column = parsedCol;
            path = path.slice(0, openParen);
          }
        }
      }
    }
  }

  // 3. Two trailing `:N` groups at most, taken from the right. Bounded digit
  // runs keep an absurd `a.ts:99999999999999` from becoming a line number
  // instead of failing to be one.
  if (line === null) {
    for (let pass = 0; pass < 2; pass++) {
      const colon = path.lastIndexOf(":");
      if (colon <= 0 || colon === path.length - 1) break;
      const value = parsePositiveLineCol(path.slice(colon + 1));
      if (value === null) break;
      // Groups are consumed right to left, so the first one found is the
      // rightmost. In `a.ts:12:5` that is the column: the second pass demotes
      // the value already held into `column` and keeps the newer, leftward one
      // as the line. One group alone is always a line.
      if (line === null) line = value;
      else { column = line; line = value; }
      path = path.slice(0, colon);
    }
  }

  if (!path || path.length > MAX_PATH_LENGTH) return null;
  // A Windows drive prefix is not a line number, and `C:` alone is not a path.
  if (path.length === 2 && path[1] === ":" && isAsciiLetter(path.charCodeAt(0))) return null;

  /**
   * Anything carrying a URI scheme is a URI, not a path — and the `://` test
   * above is too narrow to say so. `data:text/html,<script>…` has no
   * authority, so it slipped past, and then read as a relative path because
   * it happens to contain a `/`: the activation path would have called it a
   * file inside the repository. Any scheme-shaped prefix is refused here, so
   * the URL allowlist cannot be walked around by dropping the slashes.
   *
   * The one exception is a Windows drive, which is a single letter — a real
   * scheme is at least two characters, so the two never collide.
   */
  const firstColon = path.indexOf(":");
  if (firstColon > 1) {
    let schemeLike = isAsciiLetter(path.charCodeAt(0));
    for (let i = 1; schemeLike && i < firstColon; i++) {
      if (!isSchemeChar(path.charCodeAt(i))) schemeLike = false;
    }
    if (schemeLike) return null;
  }

  const hasSeparator = path.includes("/") || path.includes("\\");
  const hasExtension = (() => {
    const dot = path.lastIndexOf(".");
    if (dot <= 0 || dot === path.length - 1) return false;
    const ext = path.slice(dot + 1);
    if (ext.length > 12) return false;
    for (let i = 0; i < ext.length; i++) {
      const code = ext.charCodeAt(i);
      if (!isAsciiLetter(code) && !isDigit(code)) return false;
    }
    return true;
  })();

  if (!hasSeparator && !(hasExtension && line !== null)) return null;
  // Separators with nothing between them: `/`, `//`, `../..`, `\\`.
  let hasName = false;
  for (let i = 0; i < path.length; i++) {
    const code = path.charCodeAt(i);
    if (code !== CHAR_SLASH && code !== CHAR_BACKSLASH && code !== CHAR_DOT) { hasName = true; break; }
  }
  if (!hasName) return null;
  // A protocol-relative reference is a URL missing its scheme, not a path.
  if (path.startsWith("//") || path.startsWith("\\\\")) return null;

  return { path, line, column };
}

/**
 * Normalizes a path to POSIX separators with `.` and `..` resolved, without
 * touching the filesystem. Returns null when `..` climbs above the root of
 * the path, which for a relative path is the signal that it escapes.
 */
function normalizeSegments(path: string): string[] | null {
  const out: string[] = [];
  for (const segment of path.replace(/\\/g, "/").split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (out.length === 0) return null;
      out.pop();
      continue;
    }
    out.push(segment);
  }
  return out;
}

function isAbsolute(path: string): boolean {
  if (path.startsWith("/") || path.startsWith("\\")) return true;
  // `C:/x` and `C:\x`.
  return path.length >= 3 && path[1] === ":" && isAsciiLetter(path.charCodeAt(0)) &&
    (path[2] === "/" || path[2] === "\\");
}

function isHomePath(path: string): boolean {
  return path.startsWith("~/") || path.startsWith("~\\");
}

function driveOf(path: string): string | null {
  return isAbsolute(path) && path[1] === ":" ? path[0].toLowerCase() : null;
}

interface NormalizedAbsPath {
  drive: string | null;
  segments: string[];
  canonical: string;
}

function normalizeAbsPath(raw: string): NormalizedAbsPath | null {
  if (!isAbsolute(raw)) return null;
  const drive = driveOf(raw);
  const body = drive !== null ? raw.slice(2) : raw;
  const segments = normalizeSegments(body);
  if (!segments) return null;
  const prefix = drive !== null ? `${raw[0].toUpperCase()}:/` : "/";
  const canonical = segments.length > 0 ? `${prefix}${segments.join("/")}` : prefix;
  return { drive, segments, canonical };
}

function joinAbsAndRelative(baseAbs: string, relPath: string): NormalizedAbsPath | null {
  const base = normalizeAbsPath(baseAbs);
  if (!base) return null;
  const combinedBody =
    base.segments.length > 0 ? `${base.segments.join("/")}/${relPath}` : relPath;
  const segments = normalizeSegments(combinedBody);
  if (!segments) return null;
  const prefix = base.drive !== null ? `${baseAbs[0].toUpperCase()}:/` : "/";
  const canonical = segments.length > 0 ? `${prefix}${segments.join("/")}` : prefix;
  return { drive: base.drive, segments, canonical };
}

/**
 * Refuses sensitive OS system prefixes and bare filesystem/drive roots even
 * when `allowExternalPaths` is enabled. Segment-matched and case-insensitive
 * so `/etcetera/foo` and `/Users/dev/repo` stay allowed while `/etc`,
 * `/private/etc`, `/proc`, `/sys`, `/dev`, `/`, `C:/`, and `C:\Windows\System32`
 * are always blocked.
 */
export function isBlockedSystemPath(rawPath: string): boolean {
  if (!isAbsolute(rawPath)) return false;
  const abs = normalizeAbsPath(rawPath);
  if (!abs || abs.segments.length === 0) return true;
  if (abs.drive !== null) {
    const s0 = abs.segments[0].toLowerCase();
    const s1 = abs.segments[1]?.toLowerCase();
    return s0 === "windows" && s1 === "system32";
  }
  const s0 = abs.segments[0].toLowerCase();
  if (s0 === "etc" || s0 === "proc" || s0 === "sys" || s0 === "dev") return true;
  const s1 = abs.segments[1]?.toLowerCase();
  return s0 === "private" && s1 === "etc";
}

/**
 * Resolves a file reference against the session's repository, or refuses.
 *
 * Containment is the whole point, and it is checked on the *normalized
 * segment lists* rather than on strings. A string prefix test says
 * `/repo-evil/x` is inside `/repo`, and says `/repo/../etc/passwd` is too;
 * comparing resolved segments says neither is. An absolute path on a
 * different Windows drive, or a `~/...` home path, is refused for the same
 * reason.
 */
export function resolveRepoFile(
  repoPath: string,
  target: FileTarget,
  cwdSubdir?: string | null,
): ResolvedFile | null {
  if (!repoPath) return null;
  if (isHomePath(target.path)) return null;
  const rootSegments = normalizeSegments(repoPath);
  if (!rootSegments) return null;

  let segments: string[] | null;
  if (isAbsolute(target.path)) {
    const targetDrive = driveOf(target.path);
    const rootDrive = driveOf(repoPath);
    if (targetDrive !== rootDrive) return null;
    segments = normalizeSegments(target.path);
    if (!segments) return null;
    if (segments.length <= rootSegments.length) return null;
    for (let i = 0; i < rootSegments.length; i++) {
      if (segments[i] !== rootSegments[i]) return null;
    }
    segments = segments.slice(rootSegments.length);
  } else if (cwdSubdir) {
    if (isAbsolute(cwdSubdir) || isHomePath(cwdSubdir)) return null;
    const subSegments = normalizeSegments(cwdSubdir);
    if (!subSegments) return null;
    const combined =
      subSegments.length > 0 ? `${subSegments.join("/")}/${target.path}` : target.path;
    segments = normalizeSegments(combined);
    if (!segments || segments.length === 0) return null;
  } else {
    segments = normalizeSegments(target.path);
    // `normalizeSegments` returns null exactly when `..` climbed out.
    if (!segments || segments.length === 0) return null;
  }

  return { path: segments.join("/"), line: target.line, column: target.column };
}

/**
 * Finds every openable span in one logical line, left to right.
 *
 * URLs are claimed first and files only fill the gaps, so the `y.ts:1` tail
 * of a URL never becomes a second, overlapping link. Both passes are single
 * walks; neither can revisit a character.
 */
export function detectTerminalLinks(text: string): DetectedLink[] {
  const links: DetectedLink[] = [];
  if (!text) return links;
  const limit = Math.min(text.length, MAX_SCAN_LENGTH);

  // Pass 1: URLs, located by their `://` and then walked back to the scheme.
  for (let i = 0; i + 2 < limit && links.length < MAX_LINKS_PER_LINE; i++) {
    if (text.charCodeAt(i) !== CHAR_COLON) continue;
    if (text.charCodeAt(i + 1) !== CHAR_SLASH || text.charCodeAt(i + 2) !== CHAR_SLASH) continue;
    let start = i;
    while (start > 0 && isSchemeChar(text.charCodeAt(start - 1))) start -= 1;
    // A scheme is at least one character and must begin with a letter.
    if (start === i || !isAsciiLetter(text.charCodeAt(start))) continue;
    // Do not re-claim a span already inside a link (`http://a/http://b`).
    const previous = links[links.length - 1];
    if (previous && start < previous.end) continue;
    let end = i + 3;
    // Stop at the length cap rather than consuming an unbounded run and
    // discarding it afterwards: the trim and the `URL` parse that follow both
    // cost time proportional to what they are handed.
    const ceiling = Math.min(limit, start + MAX_URL_LENGTH + 1);
    while (end < ceiling && isUrlChar(text[end])) end += 1;
    if (end - start > MAX_URL_LENGTH) continue;
    const raw = trimUrlTail(text.slice(start, end));
    if (!isOpenableUrl(raw)) continue;
    links.push({ start, end: start + raw.length, text: raw, kind: "url" });
    i = start + raw.length - 1;
  }

  // Pass 2: file references, in the gaps the URL pass left.
  const gaps: Array<[number, number]> = [];
  let cursor = 0;
  for (const link of links) {
    if (link.start > cursor) gaps.push([cursor, link.start]);
    cursor = link.end;
  }
  if (cursor < limit) gaps.push([cursor, limit]);

  const files: DetectedLink[] = [];
  for (const [from, to] of gaps) {
    let i = from;
    while (i < to && links.length + files.length < MAX_LINKS_PER_LINE) {
      if (!isTokenChar(text[i])) { i += 1; continue; }
      let end = i;
      while (end < to && isTokenChar(text[end])) end += 1;
      // Sentence punctuation clings to paths exactly as it does to URLs, but
      // a path's own trailing `.` is never meaningful, so a plain strip is
      // right here where the bracket-counting rule was needed above.
      let stop = end;
      while (stop > i) {
        const ch = text[stop - 1];
        if (ch === "." || ch === ":" || ch === "!") { stop -= 1; continue; }
        break;
      }
      const token = text.slice(i, stop);
      const target = parseFileTarget(token);
      if (target) files.push({ start: i, end: stop, text: token, kind: "file" });
      i = end;
    }
  }

  if (files.length) {
    links.push(...files);
    links.sort((a, b) => a.start - b.start);
  }
  return links;
}

/** True when a logical line was longer than the scanner will read. Callers
 * report this rather than presenting a capped scan as a complete one. */
export function scanWasTruncated(text: string): boolean {
  return text.length > MAX_SCAN_LENGTH;
}

/**
 * How many wrapped rows may be joined into one logical line. A single
 * `cat` of a minified bundle wraps across the entire 5,000-row scrollback;
 * walking all of it on every mousemove is the cost this bounds.
 */
export const MAX_WRAP_ROWS = 64;

/** One row of the terminal buffer, as the linkifier needs to see it. */
export interface LinkBufferRow {
  /** True when this row continues the row above rather than starting a line. */
  isWrapped: boolean;
  /** The row's text. One string index per rendered character. */
  text: string;
  /**
   * `columns[i]` is the 1-based buffer column of `text[i]`.
   *
   * This exists because the two are not the same number. A double-width
   * character — CJK, most emoji — is one index in the string and two cells in
   * the grid, so a link range computed from string offsets lands progressively
   * further left as a line accumulates wide characters, and the underline
   * ends up under the wrong text.
   */
  columns: number[];
  /**
   * Optional display cell width (`1` for narrow, `2` for wide) for each index
   * in `text`. Populated by xterm's buffer reader so cell hit-testing knows
   * exact glyph spans even at the last cell of a row.
   */
  widths?: number[];
}

/** Random access to the buffer by 1-based absolute row. */
export interface LinkBuffer {
  row(index: number): LinkBufferRow | null;
}

export interface LogicalLine {
  text: string;
  /** `cells[i]` is the buffer position of `text[i]`, both 1-based. */
  cells: Array<{ x: number; y: number }>;
  /** True when the join stopped at a cap instead of at the line's real end. */
  truncated: boolean;
}

/**
 * Joins the wrapped rows around `row` into the one logical line a link may
 * span, carrying each character's buffer position along with it.
 *
 * Both directions are bounded. Climbing to the start of a wrap run and
 * descending to its end are each capped at `MAX_WRAP_ROWS`, and the joined
 * text is capped at `MAX_SCAN_LENGTH`; hitting any of them sets `truncated`
 * so a partial line is never mistaken for a whole one.
 */
export function logicalLineAt(buffer: LinkBuffer, row: number): LogicalLine {
  const text: string[] = [];
  const cells: Array<{ x: number; y: number }> = [];
  let truncated = false;

  let start = row;
  let climbed = 0;
  for (;;) {
    const current = buffer.row(start);
    if (!current?.isWrapped) break;
    if (climbed >= MAX_WRAP_ROWS) { truncated = true; break; }
    const above = buffer.row(start - 1);
    if (!above) break;
    start -= 1;
    climbed += 1;
  }

  let length = 0;
  for (let offset = 0; offset <= MAX_WRAP_ROWS; offset++) {
    const current = buffer.row(start + offset);
    if (!current) break;
    // The first row of the run is the line's own start; later rows only
    // belong to it while they are continuations.
    if (offset > 0 && !current.isWrapped) break;
    for (let i = 0; i < current.text.length; i++) {
      if (length >= MAX_SCAN_LENGTH) { truncated = true; break; }
      text.push(current.text[i]);
      cells.push({ x: current.columns[i] ?? i + 1, y: start + offset });
      length += 1;
    }
    if (length >= MAX_SCAN_LENGTH) { truncated = true; break; }
    if (offset === MAX_WRAP_ROWS) {
      // Only a truncation if the run actually continues past the cap.
      if (buffer.row(start + offset + 1)?.isWrapped) truncated = true;
    }
  }

  return { text: text.join(""), cells, truncated };
}

export interface LinkRange {
  start: { x: number; y: number };
  end: { x: number; y: number };
}

export interface PositionedLink extends DetectedLink {
  range: LinkRange;
}

/**
 * Places each detected span on the grid.
 *
 * `end` is inclusive of the link's last cell, which is xterm's convention for
 * `IBufferRange` — an exclusive end would underline one cell too many.
 */
export function positionLinks(line: LogicalLine, links: DetectedLink[]): PositionedLink[] {
  const placed: PositionedLink[] = [];
  for (const link of links) {
    const first = line.cells[link.start];
    const last = line.cells[link.end - 1];
    if (!first || !last) continue;
    placed.push({ ...link, range: { start: { ...first }, end: { ...last } } });
  }
  return placed;
}

/** The whole read path for one row: join, scan, place. */
export function linksForRow(buffer: LinkBuffer, row: number): PositionedLink[] {
  const line = logicalLineAt(buffer, row);
  if (!line.text) return [];
  return positionLinks(line, detectTerminalLinks(line.text));
}

export interface ResolveLinkOptions {
  /** Allow resolving exact repo roots, other open repos, `~/` home paths, and non-system external filesystem paths. */
  allowExternalPaths?: boolean;
  /** Other open repository paths in Waylode (from `repoStore.openTabs`) for instant cross-repo matching. */
  openRepoPaths?: readonly string[];
  /** Actual shell CWD from OSC 7 even when outside `repoPath`. */
  cwdPath?: string | null;
  /** Case-insensitive path prefix matching (macOS/Windows). */
  caseInsensitive?: boolean;
}

export type LinkAction =
  | { kind: "url"; url: string }
  | {
      kind: "file";
      path: string;
      line: number | null;
      column: number | null;
      fallbackPath?: string;
      /** Matched repository root when resolved into another open repo (omitted for session's own repoPath). */
      repoPath?: string;
    }
  | {
      /** Repo root, directory, home path, or external filesystem path resolved via `cmd_resolve_path_target` on click. */
      kind: "external";
      /** Cleaned path (POSIX, ~/, Windows drive, or joined relative-from-cwd) without :line:col. */
      rawPath: string;
      line: number | null;
      column: number | null;
      /** Matched open repo root (or current repoPath) when path is that root or inside it. */
      repoPath?: string;
      /** Repo-relative path inside `repoPath` (`""` when path IS the repo root itself). */
      repoRelativePath?: string;
    }
  | { kind: "refused"; reason: string };

function isExplicitCwdRelativePath(rawPath: string): boolean {
  return (
    rawPath.startsWith("./") ||
    rawPath.startsWith(".\\") ||
    rawPath.startsWith("../") ||
    rawPath.startsWith("..\\")
  );
}

/**
 * Strips `a/` or `b/` git-diff header prefixes to provide a `fallbackPath`
 * when no other fallback is set, so clicking `a/src/lib/app.ts` or
 * `b/src/lib/app.ts` in `git diff` output opens `src/lib/app.ts`.
 */
function gitDiffFallbackPath(rawTargetPath: string, resolvedPath: string): string | undefined {
  const normalizedRaw = rawTargetPath.replace(/\\/g, "/");
  if (!normalizedRaw.startsWith("a/") && !normalizedRaw.startsWith("b/")) return undefined;
  if (!resolvedPath.startsWith("a/") && !resolvedPath.startsWith("b/")) return undefined;
  const stripped = resolvedPath.slice(2);
  return stripped.length > 0 && stripped !== resolvedPath ? stripped : undefined;
}

interface RepoRootMatch {
  exact: boolean;
  relSegments: string[];
  rootDepth: number;
}

function matchRepoRoot(
  abs: NormalizedAbsPath,
  candidateRoot: string,
  caseInsensitive: boolean,
): RepoRootMatch | null {
  if (!candidateRoot) return null;
  const root = normalizeAbsPath(candidateRoot);
  if (!root || root.segments.length === 0) return null;
  if (abs.drive !== root.drive) return null;
  if (abs.segments.length < root.segments.length) return null;
  for (let i = 0; i < root.segments.length; i++) {
    const a = caseInsensitive ? abs.segments[i].toLowerCase() : abs.segments[i];
    const b = caseInsensitive ? root.segments[i].toLowerCase() : root.segments[i];
    if (a !== b) return null;
  }
  return {
    exact: abs.segments.length === root.segments.length,
    relSegments: abs.segments.slice(root.segments.length),
    rootDepth: root.segments.length,
  };
}

function resolveAbsAgainstRepos(
  abs: NormalizedAbsPath,
  target: FileTarget,
  repoPath: string,
  openRepoPaths: readonly string[] | undefined,
  caseInsensitive: boolean,
  cwdNormForFallback?: NormalizedAbsPath | null,
): LinkAction {
  type BestMatch = RepoRootMatch & { matchedRoot: string; isCurrentRepo: boolean };
  let best: BestMatch | null = null;

  if (repoPath) {
    const currentMatch = matchRepoRoot(abs, repoPath, caseInsensitive);
    if (currentMatch) {
      best = { ...currentMatch, matchedRoot: repoPath, isCurrentRepo: true };
    }
  }

  if (openRepoPaths) {
    for (const openRoot of openRepoPaths) {
      if (!openRoot) continue;
      const candidate = matchRepoRoot(abs, openRoot, caseInsensitive);
      if (!candidate) continue;
      if (!best || candidate.rootDepth > best.rootDepth) {
        best = { ...candidate, matchedRoot: openRoot, isCurrentRepo: false };
      }
    }
  }

  if (best) {
    if (best.exact) {
      return {
        kind: "external",
        rawPath: abs.canonical,
        line: target.line,
        column: target.column,
        repoPath: best.matchedRoot,
        repoRelativePath: "",
      };
    }
    const rel = best.relSegments.join("/");
    let fallbackPath: string | undefined;
    if (!isAbsolute(target.path) && !isHomePath(target.path)) {
      if (cwdNormForFallback && !isExplicitCwdRelativePath(target.path)) {
        const cwdInMatched = matchRepoRoot(cwdNormForFallback, best.matchedRoot, caseInsensitive);
        if (cwdInMatched && cwdInMatched.relSegments.length > 0) {
          const rootJoined = joinAbsAndRelative(best.matchedRoot, target.path);
          const rootMatch = rootJoined ? matchRepoRoot(rootJoined, best.matchedRoot, caseInsensitive) : null;
          if (rootMatch && !rootMatch.exact) {
            const rootRel = rootMatch.relSegments.join("/");
            if (rootRel !== rel) fallbackPath = rootRel;
          }
        }
      }
      if (!fallbackPath) {
        fallbackPath = gitDiffFallbackPath(target.path, rel);
      }
    }
    return {
      kind: "file",
      path: rel,
      line: target.line,
      column: target.column,
      ...(fallbackPath ? { fallbackPath } : {}),
      ...(best.isCurrentRepo ? {} : { repoPath: best.matchedRoot }),
    };
  }

  return {
    kind: "external",
    rawPath: abs.canonical,
    line: target.line,
    column: target.column,
  };
}

/**
 * The single place that decides what clicking a link span is allowed to do.
 *
 * Both routes into activation come here: the spans this module detected, and
 * the OSC 8 hyperlinks the program embedded in its own output. The second is
 * the reason the check cannot live in the detector — an OSC 8 target is never
 * scanned, it arrives as an escape sequence with an arbitrary URI attached,
 * and `https://good.example` may be the *text* while the target is something
 * else entirely. Judging the target, here, at the moment of activation, is
 * what makes the two paths obey one rule.
 *
 * When `options?.allowExternalPaths` is omitted or false (the default), file
 * targets remain strictly confined to `repoPath`. When `allowExternalPaths` is
 * true, exact repo roots, other open repos, `~/` home paths, and non-system
 * external paths resolve to `"file"` or `"external"` actions while OS system
 * paths (`/etc`, `/private/etc`, `/proc`, `/sys`, `/dev`, bare roots,
 * `C:\Windows\System32`) remain strictly refused.
 *
 * A refusal carries its reason so the UI can say why nothing happened.
 * Silence would be indistinguishable from a click that missed.
 */
export function resolveLinkAction(
  text: string,
  repoPath: string,
  cwdSubdir?: string | null,
  options?: ResolveLinkOptions,
): LinkAction {
  const trimmed = text.trim();
  if (!trimmed) return { kind: "refused", reason: "Empty link." };
  // A path can never carry an http(s) scheme, so asking the URL question
  // first costs nothing and keeps the two branches mutually exclusive.
  // As the browser reads it, so that what is shown, what is asked about and what is opened are one address:
  // the system's parser may read the text another way, and look-alike letters are spelled out here.
  if (isOpenableUrl(trimmed)) return { kind: "url", url: new URL(trimmed).href };
  const target = parseFileTarget(trimmed);
  if (!target) {
    return {
      kind: "refused",
      reason: "Waylode only opens http and https links, and files inside this repository.",
    };
  }

  const allowExternal = Boolean(options?.allowExternalPaths);
  const caseInsensitive = Boolean(options?.caseInsensitive);

  if (!allowExternal) {
    const resolved = resolveRepoFile(repoPath, target, cwdSubdir);
    if (resolved) {
      let fallbackPath: string | undefined;
      if (cwdSubdir && !isAbsolute(target.path) && !isExplicitCwdRelativePath(target.path)) {
        const rootCandidate = resolveRepoFile(repoPath, target, null);
        if (rootCandidate && rootCandidate.path !== resolved.path) {
          fallbackPath = rootCandidate.path;
        }
      }
      if (!fallbackPath && !isAbsolute(target.path)) {
        fallbackPath = gitDiffFallbackPath(target.path, resolved.path);
      }
      return { kind: "file", ...resolved, ...(fallbackPath ? { fallbackPath } : {}) };
    }
    return {
      kind: "refused",
      reason: `${target.path} is outside this repository — Waylode only opens files inside it.`,
    };
  }

  // External-aware resolution (`options.allowExternalPaths === true`).
  if (isHomePath(target.path)) {
    const suffix = target.path.slice(2);
    const segments = normalizeSegments(suffix);
    if (!segments) {
      return {
        kind: "refused",
        reason: `${target.path} escapes the home directory.`,
      };
    }
    const rawPath = segments.length > 0 ? `~/${segments.join("/")}` : "~/";
    return { kind: "external", rawPath, line: target.line, column: target.column };
  }

  if (isAbsolute(target.path)) {
    const abs = normalizeAbsPath(target.path);
    if (!abs || isBlockedSystemPath(abs.canonical)) {
      return {
        kind: "refused",
        reason: `${target.path} is a protected system path.`,
      };
    }
    return resolveAbsAgainstRepos(abs, target, repoPath, options?.openRepoPaths, caseInsensitive);
  }

  // Relative path with external-aware resolution:
  // If OSC 7 reports a live `cwdPath` OUTSIDE `repoPath`, resolve relative to
  // `cwdPath` first so `cd /other/repo && cat src/foo.rs` lands in `/other/repo`.
  const normCwd = options?.cwdPath ? normalizeAbsPath(options.cwdPath) : null;
  const cwdInCurrentRepo =
    normCwd && repoPath ? matchRepoRoot(normCwd, repoPath, caseInsensitive) : null;

  if (normCwd && !cwdInCurrentRepo) {
    const joined = joinAbsAndRelative(normCwd.canonical, target.path);
    if (!joined || isBlockedSystemPath(joined.canonical)) {
      return {
        kind: "refused",
        reason: `${target.path} resolves to a protected system path.`,
      };
    }
    return resolveAbsAgainstRepos(
      joined,
      target,
      repoPath,
      options?.openRepoPaths,
      caseInsensitive,
      normCwd,
    );
  }

  const effectiveCwdSubdir =
    cwdSubdir || (cwdInCurrentRepo && cwdInCurrentRepo.relSegments.length > 0
      ? cwdInCurrentRepo.relSegments.join("/")
      : null);

  const resolved = resolveRepoFile(repoPath, target, effectiveCwdSubdir);
  if (resolved) {
    let fallbackPath: string | undefined;
    if (effectiveCwdSubdir && !isExplicitCwdRelativePath(target.path)) {
      const rootCandidate = resolveRepoFile(repoPath, target, null);
      if (rootCandidate && rootCandidate.path !== resolved.path) {
        fallbackPath = rootCandidate.path;
      }
    }
    if (!fallbackPath) {
      fallbackPath = gitDiffFallbackPath(target.path, resolved.path);
    }
    return { kind: "file", ...resolved, ...(fallbackPath ? { fallbackPath } : {}) };
  }

  // Relative path climbed out of `repoPath` (or landed on `repoPath` itself).
  let baseDir: string | null = null;
  if (repoPath) {
    const repoAbs = normalizeAbsPath(repoPath);
    if (repoAbs) {
      if (effectiveCwdSubdir && !isAbsolute(effectiveCwdSubdir) && !isHomePath(effectiveCwdSubdir)) {
        baseDir = joinAbsAndRelative(repoAbs.canonical, effectiveCwdSubdir)?.canonical ?? repoAbs.canonical;
      } else {
        baseDir = repoAbs.canonical;
      }
    }
  }
  if (!baseDir) {
    return {
      kind: "refused",
      reason: `${target.path} is outside this repository — Waylode only opens files inside it.`,
    };
  }
  const joined = joinAbsAndRelative(baseDir, target.path);
  if (!joined || isBlockedSystemPath(joined.canonical)) {
    return {
      kind: "refused",
      reason: `${target.path} resolves to a protected system path.`,
    };
  }
  return resolveAbsAgainstRepos(joined, target, repoPath, options?.openRepoPaths, caseInsensitive);
}
