/**
 * Lightweight repository identity helpers shared between startup stores and
 * workbench modules without pulling `workbench/client.ts` into the startup graph.
 */
import { normalizeRepoPath, sameRepo, type PathIdentityOptions } from "../repos/paths";

const LOCAL_PREFIX = "local:";

export interface OpenTabRef {
  path: string;
  label: string;
}

export interface RegisteredRef {
  id: string;
  identity_key: string;
}

/** Git common dir stored as `local:{common}` by native registration. */
export function identityCommonDir(identityKeyValue: string): string | null {
  if (!identityKeyValue.startsWith(LOCAL_PREFIX)) return null;
  return identityKeyValue.slice(LOCAL_PREFIX.length) || null;
}

export function tabMatchesRegistered(
  path: string,
  identityKeyValue: string,
  options: PathIdentityOptions,
): boolean {
  const common = identityCommonDir(identityKeyValue);
  const normalized = normalizeRepoPath(path);
  if (!common || !normalized) return false;
  return sameRepo(common, normalized, options) || sameRepo(common, `${normalized}/.git`, options);
}
