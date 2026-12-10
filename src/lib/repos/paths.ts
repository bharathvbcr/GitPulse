import {
  identityKey,
  normalizeRepoPath,
  sameRepo,
  type PathIdentityOptions,
} from "@waylode/core/paths";
import { disambiguateSuffixes } from "../codeintel/labelDisambiguation";

export { identityKey, normalizeRepoPath, sameRepo, type PathIdentityOptions };

export function isCaseInsensitiveFs(): boolean {
  if (typeof navigator !== "undefined") {
    const platform = navigator.platform || "";
    const ua = navigator.userAgent || "";
    if (/Mac|Macintosh|Win/i.test(platform) || /Mac OS X|Windows/i.test(ua)) {
      return true;
    }
    if (/Linux/i.test(platform) || /Linux/i.test(ua)) {
      return false;
    }
  }
  if (typeof process !== "undefined" && typeof process.platform === "string") {
    return process.platform === "darwin" || process.platform === "win32";
  }
  return false;
}

export function isPathAmong(path: string, list: readonly string[], options: PathIdentityOptions): boolean {
  return list.some((item) => sameRepo(item, path, options));
}

export function pathSegments(path: string): string[] {
  const normalized = normalizeRepoPath(path);
  if (!normalized) return [];
  return normalized.split("/").filter((part) => part.length > 0 && part !== ".");
}

export function displayName(path: string): string {
  const parts = pathSegments(path);
  if (parts.length === 0) {
    const normalized = normalizeRepoPath(path);
    return normalized || "repo";
  }
  return parts[parts.length - 1];
}

/**
 * Repository labels: the leaf, widened with parent segments only where two
 * paths share a leaf. The algorithm lives in codeintel (one owner, shared with
 * the code-graph model); this supplies the path-identity rules.
 */
export function disambiguateLabels(paths: string[]): Map<string, string> {
  return disambiguateSuffixes(paths, pathSegments, displayName);
}
