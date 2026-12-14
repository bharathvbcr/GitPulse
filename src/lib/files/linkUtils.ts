/**
 * Shared URL allowlist and repository-containment file resolution helpers.
 *
 * Kept free of terminal link scanning and xterm/canvas logic so markdown
 * rendering does not pull `src/lib/terminal/links.ts` into the startup bundle.
 */

/**
 * Schemes GitPulse will hand to the OS opener. Deliberately just the two web
 * schemes: every other scheme reaches a handler chosen by whatever is
 * installed on the machine, which is not a decision untrusted text gets to
 * make. Compared lowercase; schemes are case-insensitive.
 */
export const OPENABLE_URL_SCHEMES: ReadonlySet<string> = new Set(["http", "https"]);

/** Longest URL that is still a URL. Beyond this the span is left as text. */
export const MAX_URL_LENGTH = 2048;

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

/** True for space, tab, and every C0/C1 control code. */
export function isBlankOrControl(code: number): boolean {
  return code <= 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f);
}

export function isAsciiLetter(code: number): boolean {
  return (code >= 97 && code <= 122) || (code >= 65 && code <= 90);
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
  for (let i = 0; i < url.length; i++) {
    if (isBlankOrControl(url.charCodeAt(i))) return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  return OPENABLE_URL_SCHEMES.has(parsed.protocol.slice(0, -1));
}

/**
 * Normalizes a path to POSIX separators with `.` and `..` resolved, without
 * touching the filesystem. Returns null when `..` climbs above the root of
 * the path, which for a relative path is the signal that it escapes.
 */
export function normalizeSegments(path: string): string[] | null {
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

export function isAbsolute(path: string): boolean {
  if (path.startsWith("/") || path.startsWith("\\")) return true;
  // `C:/x` and `C:\x`.
  return (
    path.length >= 3 &&
    path[1] === ":" &&
    isAsciiLetter(path.charCodeAt(0)) &&
    (path[2] === "/" || path[2] === "\\")
  );
}

export function isHomePath(path: string): boolean {
  return path.startsWith("~/") || path.startsWith("~\\");
}

export function driveOf(path: string): string | null {
  return isAbsolute(path) && path[1] === ":" ? path[0].toLowerCase() : null;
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
    if (!segments || segments.length === 0) return null;
  }

  return { path: segments.join("/"), line: target.line, column: target.column };
}
