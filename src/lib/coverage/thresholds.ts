import { normalizeRepoPath } from "../repos/paths";

/** Default coverage percentage at or above which indicators render green (pass). */
export const DEFAULT_COVERAGE_PASS_THRESHOLD = 80;
/** Default coverage percentage at or above which indicators render amber (warn). */
export const DEFAULT_COVERAGE_WARN_THRESHOLD = 50;

export interface CoverageThresholds {
  pass: number;
  warn: number;
}

export const DEFAULT_COVERAGE_THRESHOLDS: Readonly<CoverageThresholds> = {
  pass: DEFAULT_COVERAGE_PASS_THRESHOLD,
  warn: DEFAULT_COVERAGE_WARN_THRESHOLD,
};

/**
 * Clamps a candidate coverage threshold to `[0, 100]`, falling back when the
 * input is missing or non-finite.
 */
export function clampCoverageThreshold(value: unknown, fallback: number): number {
  const safeFallback =
    typeof fallback === "number" && Number.isFinite(fallback)
      ? Math.min(100, Math.max(0, fallback))
      : 0;
  if (typeof value !== "number" || !Number.isFinite(value)) return safeFallback;
  return Math.min(100, Math.max(0, value));
}

/**
 * Normalizes a pass/warn threshold pair so both stay within `[0, 100]` and
 * `warn <= pass` always holds.
 */
export function normalizeCoverageThresholds(
  input?: Partial<Record<keyof CoverageThresholds, unknown>> | null,
  fallback: Readonly<CoverageThresholds> = DEFAULT_COVERAGE_THRESHOLDS,
): CoverageThresholds {
  const fallbackPass = clampCoverageThreshold(fallback.pass, DEFAULT_COVERAGE_PASS_THRESHOLD);
  const fallbackWarn = Math.min(
    fallbackPass,
    clampCoverageThreshold(fallback.warn, DEFAULT_COVERAGE_WARN_THRESHOLD),
  );
  const pass = clampCoverageThreshold(input?.pass, fallbackPass);
  const warn = Math.min(pass, clampCoverageThreshold(input?.warn, fallbackWarn));
  return { pass, warn };
}

export interface CoverageThresholdPreferences {
  coveragePassThreshold: number;
  coverageWarnThreshold: number;
  coverageRepoThresholds: Readonly<Record<string, CoverageThresholds>>;
}

export interface ResolvedCoverageThresholds {
  thresholds: CoverageThresholds;
  isOverride: boolean;
}

/**
 * Resolves the active thresholds for a repository path, falling back to the
 * workspace defaults when no per-repository override is stored.
 */
export function resolveCoverageThresholds(
  prefs: CoverageThresholdPreferences,
  repoPath: string | null | undefined,
): ResolvedCoverageThresholds {
  const workspace = normalizeCoverageThresholds({
    pass: prefs.coveragePassThreshold,
    warn: prefs.coverageWarnThreshold,
  });
  const normalized = repoPath ? normalizeRepoPath(repoPath) : null;
  if (normalized && Object.prototype.hasOwnProperty.call(prefs.coverageRepoThresholds, normalized)) {
    const override = prefs.coverageRepoThresholds[normalized];
    if (override) {
      return {
        thresholds: normalizeCoverageThresholds(override, workspace),
        isOverride: true,
      };
    }
  }
  return { thresholds: workspace, isOverride: false };
}
