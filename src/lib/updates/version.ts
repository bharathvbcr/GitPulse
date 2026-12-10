const BETA_VERSION_RE = /^\d+\.\d+\.\d+-beta\.[1-9]\d*$/;

/** Whether `version` is a `-beta.N` prerelease string. */
export function isBetaVersion(version: string): boolean {
  return BETA_VERSION_RE.test(version.trim());
}
