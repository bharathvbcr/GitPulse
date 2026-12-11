/**
 * The repository metrics GitPulse keeps current by itself.
 *
 * Three of the four headline numbers had no revalidation at all. The fourth,
 * change count, already did: `cmd_branch_stats` is refetched by
 * `repoStore.handleRepoChanged`, so churn tracked the repository before this
 * module existed and is deliberately not duplicated here — it is refreshed by
 * the store that owns it, and re-measuring it separately would run the same
 * git subprocesses twice per change.
 *
 * What is defined here is the rest:
 *
 * | metric   | command                   | was                                    |
 * |----------|---------------------------|----------------------------------------|
 * | loc      | `cmd_get_language_stats`  | fetched once per repo-path change      |
 * | coverage | `cmd_scan_coverage`       | fetched twice, by two panels, once each|
 * | storage  | `cmd_storage_scan`        | once per path change, else manual only |
 *
 * ## Choosing the cost class
 *
 * The debounce and interval numbers below are not arbitrary; each is derived
 * from what the backend command actually costs:
 *
 * * **loc** reads up to ten thousand tracked files (≤1 MiB each) under a
 *   deadline. Expensive enough not to run per keystroke, cheap enough that a
 *   developer should see their line count move within a commit or two.
 * * **coverage** is content-fingerprinted in Rust — a rescan with unchanged
 *   artifacts re-walks the candidate directories but reuses every parse — so
 *   the repeat cost is dominated by discovery, not parsing. The interval is
 *   still generous because the *first* scan of a large tree is not cheap.
 * * **storage** walks the entire worktree and the git directory with a
 *   20-second deadline. This is by far the most expensive thing the app does
 *   on a timer, so it gets the longest floor. A build that writes continuously
 *   into `target/` must not be able to hold a scan permanently in flight.
 *
 * Pressing Rescan always bypasses the floor: an explicit user action that
 * visibly does nothing is worse than a duplicated scan.
 */

import { invoke } from "../ipc/invoke";
import { EMPTY_BACKGROUND_SCOPE } from "../async/backgroundScope";
import type { BackgroundScope } from "../async/pacedQueue";
import type { CoverageReport } from "../coverage/types";
import { sectionDisabled } from "../features/clamp";
import { isMarkdownOrNote, type LanguageStatsReport } from "../language/barStats";
import type { RepoChange } from "../repos/events";
import type { StorageReport } from "../storage/types";
import { formatDisplayFailure, reportPanelError } from "../diagnostics/report";
import { INTERNAL_ERROR_COPY } from "../ui/formatError";
import { createMetric, createMetricRegistry, type Metric } from "./freshness";
import { dependsOnStorage, dependsOnWorktreeContent } from "../repos/changeScope";

/**
 * Shared failure wiring for every metric.
 *
 * `formatDiagnosticFailure` is the app's one safe formatter: it handles hostile
 * thrown values and redacts credentials that a git or network error can carry.
 * Routing every metric through it keeps the banner text byte-identical to what
 * the panels showed when each owned its own catch block — and keeps the
 * failures in the diagnostics ring, which moving the fetch out of the panels
 * would otherwise have quietly stopped.
 */
const REPORTERS = {
  // Written out one literal per panel rather than `reportPanelError(source, …)`
  // so the diagnostics contract can still see them. That check scans for
  // `reportPanelError("<source>"` and fails a declared panel that records
  // nothing — routing the source through a variable made `storage` look
  // silent, which is exactly the drift the contract exists to catch.
  pulse: (message: string) => reportPanelError("pulse", message),
  coverage: (message: string) => reportPanelError("coverage", message),
  storage: (message: string) => reportPanelError("storage", message),
} as const;

function failureWiring(source: keyof typeof REPORTERS) {
  return {
    // Shown on the panel, so a runtime fault reads as plain copy; its raw text
    // is already in Diagnostics, recorded by the formatter under this source.
    formatError: (err: unknown) => formatDisplayFailure(err, source),
    onFailure: (_repoPath: string, message: string) => {
      // The plain copy is not a fault of its own: logging it would add a
      // second, contentless entry beside the raw one.
      if (message === INTERNAL_ERROR_COPY) return;
      REPORTERS[source](message);
    },
  };
}

/** Matches `repoPanelCache`'s bound, so the two age out together. */
const MAX_TRACKED_REPOS = 8;

/**
 * The floor each metric waits after a refresh completes is the larger of its
 * base `minIntervalMs` and ten times that repository's recent measured cost
 * (an EWMA of the last runs, kept per repository across reloads), up to ten
 * minutes. Ten keeps a metric busy at most about 9% of the time: a 10 s
 * language scan on a large repository used to be restarted 20 s after it
 * finished, a third of the time, while a 50 ms one stays at the base. The base
 * numbers below are therefore the floor for a *cheap* repository, and the
 * floor falls back to them on its own once a scan gets cheap.
 */
const COST_FLOOR = { factor: 10, maxMs: 10 * 60_000 } as const;

/**
 * Language and line-count statistics.
 *
 * The whole report is the measurement, not just the summed line count: the
 * headline LOC number and the language bar are two readings of one scan, and
 * deriving them separately is how they came to disagree.
 */
export const locMetric: Metric<LanguageStatsReport> = createMetric<LanguageStatsReport>({
  name: "loc",
  measure: (repoPath) => invoke<LanguageStatsReport>("cmd_get_language_stats", { repoPath }),
  debounceMs: 1_500,
  minIntervalMs: 20_000,
  costFloor: COST_FLOOR,
  // The backend says so itself when its deadline or its 10k-file cap fired.
  // A truncated report is a floor, and must never render as a total.
  isPartial: (report) => report?.truncated === true,
  maxRepos: MAX_TRACKED_REPOS,
  dependsOn: dependsOnWorktreeContent,
  ...failureWiring("pulse"),
});

/**
 * The coverage report, measured once for every panel that wants it.
 *
 * `PulseView` and `CoverageViewer` each used to invoke `cmd_scan_coverage`
 * independently, keep their own cached report, and reach their own conclusion
 * about whether coverage had loaded. Two panels open on the same repository
 * could show different numbers.
 */
export const coverageMetric: Metric<CoverageReport> = createMetric<CoverageReport>({
  name: "coverage",
  measure: (repoPath) => invoke<CoverageReport>("cmd_scan_coverage", { repoPath }),
  debounceMs: 2_000,
  minIntervalMs: 30_000,
  costFloor: COST_FLOOR,
  isPartial: (report) => report?.truncated === true,
  maxRepos: MAX_TRACKED_REPOS,
  dependsOn: dependsOnWorktreeContent,
  ...failureWiring("coverage"),
});

/** Disk usage, the most expensive scan in the app. */
export const storageMetric: Metric<StorageReport> = createMetric<StorageReport>({
  name: "storage",
  measure: (repoPath) => invoke<StorageReport>("cmd_storage_scan", { repoPath }),
  debounceMs: 5_000,
  minIntervalMs: 120_000,
  costFloor: COST_FLOOR,
  isPartial: (report) => report?.scan?.truncated === true,
  maxRepos: MAX_TRACKED_REPOS,
  dependsOn: dependsOnStorage,
  ...failureWiring("storage"),
});

/**
 * The registry the `repo-changed` listener talks to.
 *
 * One call per watcher event; each metric then applies its own debounce and
 * cost floor. Adding a metric here is all it takes for it to start tracking
 * the repository.
 */
export const repoMetrics = createMetricRegistry();
repoMetrics.register(locMetric as never);
repoMetrics.register(coverageMetric as never);
repoMetrics.register(storageMetric as never);

const INSIGHTS_METRIC_SECTIONS = [
  [locMetric, "pulse"],
  [coverageMetric, "coverage"],
  [storageMetric, "storage"],
] as const;

/**
 * Applies the active repository scope to each metric whose owning Insights
 * view and section are enabled, and passes an empty scope to disabled ones.
 */
export function applyRepoMetricsScope(
  scope: BackgroundScope | null,
  disabled: readonly string[],
): void {
  for (const [metric, section] of INSIGHTS_METRIC_SECTIONS) {
    metric.setScope(sectionDisabled("insights", section, disabled) ? EMPTY_BACKGROUND_SCOPE : scope);
  }
}

/**
 * Routes a repository change event only to metrics whose owning Insights view
 * and section are currently enabled.
 */
export function invalidateRepoMetrics(
  repoPath: string,
  change: RepoChange | null,
  disabled: readonly string[],
): void {
  for (const [metric, section] of INSIGHTS_METRIC_SECTIONS) {
    if (!sectionDisabled("insights", section, disabled)) {
      metric.invalidate(repoPath, change);
    }
  }
}

/**
 * Total lines of code in a report, or null when there is nothing measured.
 *
 * Documentation is left out: a docs-heavy repository's Markdown would
 * otherwise outweigh its source in a number labelled "lines of code". "Docs"
 * is `isMarkdownOrNote`, the same predicate the language bar's code-only mode
 * uses, so the headline and that bar agree on what counts as code. Data files
 * (JSON, YAML, SQL) stay in, as they do on the bar.
 */
export function totalCodeLines(report: LanguageStatsReport | null): number | null {
  if (!report || !Array.isArray(report.stats)) return null;
  return report.stats.reduce(
    (sum, stat) => (isMarkdownOrNote(stat) ? sum : sum + (stat.code_lines ?? 0)),
    0,
  );
}
