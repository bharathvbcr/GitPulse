import type { CoverageReport, FileCoverageSummary } from "./types";

export interface CoverageThresholdConfig {
  /** Minimum percentage rendered green and considered passing (0..100). */
  pass: number;
  /** Minimum percentage rendered amber instead of red (0..100, always <= pass). */
  warn: number;
}

export type CoverageThresholdSourceKind =
  | "repo_override"
  | "discovered"
  | "workspace_default"
  | "fallback";

export interface ResolvedCoverageThreshold {
  pass: number;
  warn: number;
  sourceKind: CoverageThresholdSourceKind;
  /** Human-readable origin (config path, "Repository override", "Workspace default", or "Default (80% / 50%)"). */
  sourceLabel: string;
  /** Repository-relative config path when `sourceKind === "discovered"`. */
  configPath?: string;
}

export interface CoverageThresholdPrefs {
  coverageDefaultThresholds?: CoverageThresholdConfig;
  coverageRepoThresholds?: Record<string, CoverageThresholdConfig>;
}

export interface CoverageReportThresholds {
  overall: ResolvedCoverageThreshold;
  families?: Record<string, ResolvedCoverageThreshold>;
}

export const FALLBACK_COVERAGE_THRESHOLDS: Readonly<CoverageThresholdConfig> = Object.freeze({
  pass: 80,
  warn: 50,
});

/**
 * Clamps a numeric threshold to [0, 100] rounded to 1 decimal place.
 * Returns null for non-finite or non-numeric inputs.
 */
export function clampThresholdPercent(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  const clamped = Math.min(100, Math.max(0, value));
  return Math.round(clamped * 10) / 10;
}

/**
 * Normalizes a pass/warn pair: invalid numbers fall back to `fallback`,
 * out-of-range numbers clamp to [0, 100], and `warn` never exceeds `pass`.
 */
export function sanitizeCoverageThresholds(
  value: unknown,
  fallback: Readonly<CoverageThresholdConfig> = FALLBACK_COVERAGE_THRESHOLDS,
): CoverageThresholdConfig {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return { pass: fallback.pass, warn: Math.min(fallback.warn, fallback.pass) };
  }
  const record = value as Record<string, unknown>;
  const pass = clampThresholdPercent(record.pass) ?? fallback.pass;
  const rawWarn = clampThresholdPercent(record.warn) ?? fallback.warn;
  return {
    pass,
    warn: Math.min(rawWarn, pass),
  };
}

/** Formats a threshold percentage cleanly (`90%` for integers, `82.5%` for decimals). */
export function formatThresholdPercent(value: number): string {
  const clamped = clampThresholdPercent(value) ?? FALLBACK_COVERAGE_THRESHOLDS.pass;
  return Number.isInteger(clamped) ? `${clamped}%` : `${clamped.toFixed(1)}%`;
}

/** Normalizes a repository path for override map lookup. */
export function normalizeThresholdRepoKey(repoPath: string): string {
  const trimmed = repoPath.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  return trimmed || repoPath.trim();
}

export function findRepoThresholdOverride(
  repoPath: string | null | undefined,
  overrides: Record<string, CoverageThresholdConfig> | undefined,
): CoverageThresholdConfig | null {
  if (!repoPath || !overrides) return null;
  const direct = overrides[repoPath];
  if (direct) return sanitizeCoverageThresholds(direct);
  const normalized = normalizeThresholdRepoKey(repoPath);
  if (!normalized) return null;
  if (overrides[normalized]) return sanitizeCoverageThresholds(overrides[normalized]);
  const lower = normalized.toLowerCase();
  for (const [key, entry] of Object.entries(overrides)) {
    if (normalizeThresholdRepoKey(key).toLowerCase() === lower) {
      return sanitizeCoverageThresholds(entry);
    }
  }
  return null;
}

function resolveWorkspaceOrFallback(
  prefs: CoverageThresholdPrefs | undefined,
): ResolvedCoverageThreshold {
  const workspace = prefs?.coverageDefaultThresholds
    ? sanitizeCoverageThresholds(prefs.coverageDefaultThresholds)
    : null;
  if (
    workspace &&
    (workspace.pass !== FALLBACK_COVERAGE_THRESHOLDS.pass ||
      workspace.warn !== FALLBACK_COVERAGE_THRESHOLDS.warn)
  ) {
    return {
      pass: workspace.pass,
      warn: workspace.warn,
      sourceKind: "workspace_default",
      sourceLabel: "Workspace default",
    };
  }
  return {
    pass: FALLBACK_COVERAGE_THRESHOLDS.pass,
    warn: FALLBACK_COVERAGE_THRESHOLDS.warn,
    sourceKind: "fallback",
    sourceLabel: `Default (${FALLBACK_COVERAGE_THRESHOLDS.pass}% / ${FALLBACK_COVERAGE_THRESHOLDS.warn}%)`,
  };
}

function discoveredWarnFor(
  pass: number,
  prefs: CoverageThresholdPrefs | undefined,
): number {
  const baseWarn = prefs?.coverageDefaultThresholds
    ? sanitizeCoverageThresholds(prefs.coverageDefaultThresholds).warn
    : FALLBACK_COVERAGE_THRESHOLDS.warn;
  return Math.min(baseWarn, pass);
}

function validDiscovered(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < 0 || value > 100) return null;
  return Math.round(value * 10) / 10;
}

/**
 * Resolves the overall active threshold for a repository using strict precedence:
 * 1. Per-repository override
 * 2. Discovered config on the report
 * 3. Customized workspace default
 * 4. Built-in 80% / 50% fallback
 */
export function resolveOverallThreshold(
  report: CoverageReport | null | undefined,
  repoPath: string | null | undefined,
  prefs?: CoverageThresholdPrefs,
): ResolvedCoverageThreshold {
  const override = findRepoThresholdOverride(repoPath, prefs?.coverageRepoThresholds);
  if (override) {
    return {
      pass: override.pass,
      warn: override.warn,
      sourceKind: "repo_override",
      sourceLabel: "Repository override",
    };
  }
  const discovered = validDiscovered(report?.discovered_threshold);
  if (discovered !== null) {
    const configPath =
      typeof report?.discovered_threshold_source === "string" &&
      report.discovered_threshold_source.trim().length > 0
        ? report.discovered_threshold_source.trim()
        : undefined;
    return {
      pass: discovered,
      warn: discoveredWarnFor(discovered, prefs),
      sourceKind: "discovered",
      sourceLabel: configPath ?? "Discovered config",
      configPath,
    };
  }
  return resolveWorkspaceOrFallback(prefs);
}

/**
 * Resolves the active threshold for a specific family or language name using strict precedence:
 * 1. Per-repository override
 * 2. Family's discovered config
 * 3. Report-level discovered config
 * 4. Customized workspace default
 * 5. Built-in 80% / 50% fallback
 */
export function resolveFamilyThreshold(
  report: CoverageReport | null | undefined,
  familyOrLanguage: string | null | undefined,
  repoPath: string | null | undefined,
  prefs?: CoverageThresholdPrefs,
): ResolvedCoverageThreshold {
  const override = findRepoThresholdOverride(repoPath, prefs?.coverageRepoThresholds);
  if (override) {
    return {
      pass: override.pass,
      warn: override.warn,
      sourceKind: "repo_override",
      sourceLabel: "Repository override",
    };
  }
  if (report && familyOrLanguage) {
    const needle = familyOrLanguage.trim().toLowerCase();
    const matched = (report.families ?? []).find(
      (f) =>
        f &&
        (f.family.toLowerCase() === needle ||
          (Array.isArray(f.languages) &&
            f.languages.some((lang) => lang.toLowerCase() === needle))),
    );
    const familyDiscovered = validDiscovered(matched?.discovered_threshold);
    if (familyDiscovered !== null) {
      const configPath =
        typeof matched?.discovered_threshold_source === "string" &&
        matched.discovered_threshold_source.trim().length > 0
          ? matched.discovered_threshold_source.trim()
          : undefined;
      return {
        pass: familyDiscovered,
        warn: discoveredWarnFor(familyDiscovered, prefs),
        sourceKind: "discovered",
        sourceLabel: configPath ?? "Discovered config",
        configPath,
      };
    }
  }
  return resolveOverallThreshold(report, repoPath, prefs);
}

export function resolveFileThreshold(
  file: Pick<FileCoverageSummary, "language">,
  report: CoverageReport | null | undefined,
  repoPath: string | null | undefined,
  prefs?: CoverageThresholdPrefs,
): ResolvedCoverageThreshold {
  return resolveFamilyThreshold(report, file.language, repoPath, prefs);
}

/**
 * Builds the complete resolved threshold bundle for reports, exports, and prompts.
 */
export function resolveCoverageReportThresholds(
  report: CoverageReport | null | undefined,
  repoPath: string | null | undefined,
  prefs?: CoverageThresholdPrefs,
): CoverageReportThresholds {
  const overall = resolveOverallThreshold(report, repoPath, prefs);
  const families: Record<string, ResolvedCoverageThreshold> = {};
  for (const family of report?.families ?? []) {
    if (!family || typeof family.family !== "string") continue;
    families[family.family] = resolveFamilyThreshold(report, family.family, repoPath, prefs);
  }
  return { overall, families };
}
