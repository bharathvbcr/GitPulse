import {
  identityKey,
  normalizeRepoPath,
  sameRepo,
  type PathIdentityOptions,
} from "@waylode/core/paths";
import { disambiguateSuffixes } from "../codeintel/labelDisambiguation";
import { hostOSFromUserAgent } from "../platform";
import { hostPlatformNow } from "../stores/platformStore";

export { identityKey, normalizeRepoPath, sameRepo, type PathIdentityOptions };

export function isCaseInsensitiveFs(): boolean {
  const os = hostPlatformNow().os;
  if (os === "macos" || os === "windows") return true;
  if (os === "linux") return false;
  if (typeof navigator !== "undefined") {
    const uaOs = hostOSFromUserAgent();
    if (uaOs === "macos" || uaOs === "windows") return true;
    if (uaOs === "linux") return false;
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
