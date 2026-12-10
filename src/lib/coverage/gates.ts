import type {
  CoverageFamilyGate,
  CoverageFileGate,
  CoverageGateEvaluation,
  CoveragePolicyRule,
  CoverageReport,
} from "./types";

export const DEFAULT_COVERAGE_PASS_THRESHOLD = 80;
export const DEFAULT_COVERAGE_WARN_THRESHOLD = 50;

const LANGUAGE_TO_FAMILY: Record<string, string> = {
  Rust: "rust",
  JavaScript: "javascript",
  TypeScript: "javascript",
  TSX: "javascript",
  JSX: "javascript",
  Svelte: "javascript",
  Vue: "javascript",
  Astro: "javascript",
  Python: "python",
  Go: "go",
  Java: "jvm",
  Kotlin: "jvm",
  Scala: "jvm",
  Groovy: "jvm",
  C: "native",
  "C++": "native",
  "Objective-C": "native",
  "Objective-C++": "native",
  Zig: "native",
  CUDA: "native",
  Swift: "swift",
  "C#": "dotnet",
  "F#": "dotnet",
  PHP: "php",
  Ruby: "ruby",
  Dart: "dart",
  Elixir: "beam",
  Erlang: "beam",
};

function clampThreshold(value: number | undefined, fallback: number): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.min(100, Math.max(0, Math.round(value * 10) / 10));
}

function round1(value: number): number {
  const rounded = Math.round(value * 10) / 10;
  return Object.is(rounded, -0) ? 0 : rounded;
}

export function languageToCoverageFamily(language: string): string | null {
  return LANGUAGE_TO_FAMILY[language] ?? null;
}

export function formatCoverageDelta(delta: number): string {
  if (!Number.isFinite(delta)) return "+0.0%";
  const rounded = round1(delta);
  const sign = rounded >= 0 ? "+" : "";
  return `${sign}${rounded.toFixed(1)}%`;
}

export function formatThresholdPercent(threshold: number): string {
  if (!Number.isFinite(threshold)) return "0%";
  const rounded = round1(threshold);
  return Number.isInteger(rounded) ? `${rounded}%` : `${rounded.toFixed(1)}%`;
}

/**
 * Resolves the effective gate evaluation for a coverage report.
 *
 * Repository policies (`.waylode/coverage-policy.json`) and statically
 * discovered configs (`vitest.config.*`, `jest.config.*`, `pyproject.toml`,
 * `scripts/check-coverage-floor.mjs`) always take precedence. Workspace
 * fallback thresholds are applied only when no repository policy or config
 * exists (or when a malformed policy fell back to defaults, preserving the
 * non-fatal notice).
 */
export function resolveEffectiveGateEvaluation(
  report: CoverageReport | null,
  fallbackPass: number = DEFAULT_COVERAGE_PASS_THRESHOLD,
): CoverageGateEvaluation | null {
  if (!report) return null;
  const backend = report.gate_evaluation;
  if (backend && backend.source_kind !== "none") {
    return backend;
  }

  const required = clampThreshold(fallbackPass, DEFAULT_COVERAGE_PASS_THRESHOLD);
  const notice = backend?.notice ?? null;
  const sourceLabel = "workspace defaults";

  const fileGates: CoverageFileGate[] = [];
  const failingByFamily = new Map<string, number>();

  for (const file of report.files) {
    if (file.lines_found <= 0) continue;
    const family = languageToCoverageFamily(file.language) ?? "other";
    const delta = round1(file.percentage - required);
    const passed = file.percentage + 1e-9 >= required;
    if (!passed) {
      failingByFamily.set(family, (failingByFamily.get(family) ?? 0) + 1);
    }
    fileGates.push({
      path: file.path,
      family,
      actual: file.percentage,
      required,
      delta,
      passed,
      rule_scope: "overall",
      rule_target: "overall",
    });
  }

  // Group measured files by family to present per-family gates under fallback.
  const familyBuckets = new Map<
    string,
    { found: number; hit: number; langLines: Map<string, number> }
  >();
  for (const file of report.files) {
    if (file.lines_found <= 0) continue;
    const family = languageToCoverageFamily(file.language);
    if (!family) continue;
    let bucket = familyBuckets.get(family);
    if (!bucket) {
      bucket = { found: 0, hit: 0, langLines: new Map() };
      familyBuckets.set(family, bucket);
    }
    bucket.found += file.lines_found;
    bucket.hit += file.lines_hit;
    bucket.langLines.set(
      file.language,
      (bucket.langLines.get(file.language) ?? 0) + file.lines_found,
    );
  }

  const familyGates: CoverageFamilyGate[] = [...familyBuckets.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([family, bucket]) => {
      const actual = bucket.found > 0 ? round1((bucket.hit / bucket.found) * 100) : 0;
      const delta = round1(actual - required);
      const passed = bucket.found > 0 && actual + 1e-9 >= required;
      const ranked = [...bucket.langLines.entries()].sort(
        (a, b) => b[1] - a[1] || a[0].localeCompare(b[0]),
      );
      const label =
        ranked.length === 1
          ? ranked[0][0]
          : ranked
              .slice(0, 2)
              .map(([lang]) => lang)
              .join(" / ");
      return {
        family,
        label,
        actual,
        required,
        delta,
        passed,
        measured: bucket.found > 0,
        lines_found: bucket.found,
        lines_hit: bucket.hit,
        failing_files: failingByFamily.get(family) ?? 0,
        source: sourceLabel,
      };
    });

  const overallMeasured = report.overall.lines_found > 0;
  const overallDelta = round1(report.overall.percentage - required);
  const overallPassed = overallMeasured && report.overall.percentage + 1e-9 >= required;
  const failingFamilyCount = familyGates.filter((g) => !g.passed).length;
  const failingFileCount = fileGates.filter((g) => !g.passed).length;

  const rules: CoveragePolicyRule[] = [
    {
      scope: "overall",
      target: "overall",
      min_lines: required,
      source: sourceLabel,
    },
  ];

  return {
    source_kind: "default",
    sources: [],
    notice,
    overall_required: required,
    overall_delta: overallDelta,
    overall_passed: overallMeasured ? overallPassed : null,
    passed: overallMeasured ? overallPassed && failingFamilyCount === 0 : true,
    failing_family_count: failingFamilyCount,
    failing_file_count: failingFileCount,
    rules,
    families: familyGates,
    files: fileGates,
  };
}

export function fileGateForPath(
  evaluation: CoverageGateEvaluation | null | undefined,
  path: string,
): CoverageFileGate | null {
  if (!evaluation) return null;
  return evaluation.files.find((entry) => entry.path === path) ?? null;
}

export function familyGateForLanguage(
  evaluation: CoverageGateEvaluation | null | undefined,
  language: string,
): CoverageFamilyGate | null {
  if (!evaluation) return null;
  const family = languageToCoverageFamily(language);
  if (!family) return null;
  return evaluation.families.find((entry) => entry.family === family) ?? null;
}

export function describeGateSource(
  evaluation: CoverageGateEvaluation | null | undefined,
  fallbackPass: number = DEFAULT_COVERAGE_PASS_THRESHOLD,
): string {
  if (!evaluation) return `Workspace defaults (${formatThresholdPercent(fallbackPass)})`;
  if (evaluation.sources.length > 0) return evaluation.sources.join(", ");
  return `Workspace defaults (${formatThresholdPercent(evaluation.overall_required ?? fallbackPass)})`;
}
