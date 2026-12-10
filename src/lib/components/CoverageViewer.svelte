<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import { resolveRowHeight } from "../ui/density";
  import { effectiveCssScale } from "../ui/uiScale";
  import type { CoverageReport, DiffFileCoverage, FileCoverageSummary } from "../coverage/types";

  // Survives the per-tab remount so revisiting the coverage view renders the
  // last scan instantly instead of a full-pane "Scanning coverage…" flash.
  const reportCache = createRepoPanelCache<CoverageReport>();
  // Per-repository before-and-after baseline, scoped by repo path so switching
  // repositories never compares two different codebases.
  const baselineCache = createRepoPanelCache<CoverageReport | null>();

  /** Case-insensitive path comparison matching the backend's folded detail lookup. */
  function samePath(a: string | null | undefined, b: string | null | undefined): boolean {
    return typeof a === "string" && typeof b === "string" && a.toLowerCase() === b.toLowerCase();
  }

  /** True when a file's coverage summary is unchanged between two reports. */
  function sameCoverageSummary(a: FileCoverageSummary, b: FileCoverageSummary): boolean {
    return (
      a.path === b.path &&
      a.language === b.language &&
      a.lines_found === b.lines_found &&
      a.lines_hit === b.lines_hit &&
      a.percentage === b.percentage &&
      (a.branches_found ?? 0) === (b.branches_found ?? 0) &&
      (a.branches_hit ?? 0) === (b.branches_hit ?? 0) &&
      (a.functions_found ?? 0) === (b.functions_found ?? 0) &&
      (a.functions_hit ?? 0) === (b.functions_hit ?? 0)
    );
  }
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import { appendOutputTail, runManviAction } from "../terminal/manviAction";
  import {
    Percent,
    RefreshCw,
    FileCode,
    Sparkles,
    LoaderCircle,
    Clipboard,
    Play,
    Square,
    ChevronDown,
    ChevronRight,
    Terminal,
    Check,
    X,
    Bug,
    TriangleAlert,
    ShieldCheck,
    ShieldAlert,
    ChevronUp,
    Folder,
    FolderOpen,
    List,
    FolderTree,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { formatError, isMissingFileError } from "../ui/formatError";
  import { describeFailure, type FailureCopy } from "../ui/copy/describeFailure";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { hostPlatform } from "../stores/platformStore";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { reportPanelError } from "../diagnostics/report";
  import { coverageMetric, scanCoverageForBase } from "../metrics/repoMetrics";
  import {
    coverageBarColor,
    coverageHitClass,
    formatCoveragePercent,
    summarizeReportAge,
  } from "../coverage/format";
  import {
    describeGateSource,
    familyGateForLanguage,
    fileGateForPath,
    formatCoverageDelta,
    formatThresholdPercent,
    resolveEffectiveGateEvaluation,
  } from "../coverage/gates";
  import {
    computeCoverageDelta,
    formatLinesDelta,
    formatPercentDelta,
    reportsHaveDifferentCoverage,
    type CoverageDeltaSummary,
  } from "../coverage/delta";
  import { buildHitMap, fetchFileCoverage, formatHitCount, hitBadgeClass } from "../coverage/fileCoverage";
  import {
    buildCoverageIssueDraft,
    coverageFailureHint,
    formatCoverageReport,
    formatFailedCoverageDiagnostics,
    type FailedCoverageScript,
  } from "../coverage/report";
  import {
    planCoverageRecovery,
    type CoverageLimitation,
    type CoverageRecovery,
    type CoverageRecoveryStep,
  } from "../coverage/recovery";
  import {
    coverageFamilyViews,
    type CoverageFamilyView,
    type MissingCoveragePipeline,
  } from "../coverage/scripts";
  import {
    harnessStore,
    aiReadiness,
    describeAiTarget,
    type AiGeneration,
    verdictLabel,
  } from "../stores/harnessStore";
  import { askConfirm } from "../stores/modalStore";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import { copyText, createCopyFlash } from "../desktop/clipboard";
  import { interfaceStore } from "../stores/interfaceStore";
  import { buildRunnablePlanSteps, tokenizeCommand, type RunnablePlanStep } from "../terminal/tokenize";
  import {
    formatRunDetail,
    formatRunSummary,
    runPassed,
    type ManviActionOutputChunk,
    type TerminalRunResult,
  } from "../terminal/runResult";
  import VirtualList from "./VirtualList.svelte";
  import EmptyState from "./EmptyState.svelte";
  import PageHeader from "./PageHeader.svelte";
  import InsightsToolsMenu from "./insights/InsightsToolsMenu.svelte";
  import ScrollCue from "./ScrollCue.svelte";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import CoverageAgentPrompt from "./CoverageAgentPrompt.svelte";
  import CoverageDiagnosticsDrawer from "./CoverageDiagnosticsDrawer.svelte";
  import Checkbox from "./Checkbox.svelte";
  import {
    filterCoverageFiles,
    filterDiffCoverageFiles,
    flattenCoverageTree,
    isLineInRanges,
    metricCounts,
    missedLineBlocks,
    moveMissedBlock,
    coverageScanReasons,
    coverageScanStatus,
    type CoverageFilter,
    type CoverageMetric,
    type CoverageScope,
    type CoverageSort,
    type CoverageTreeRow,
    type CoverageViewMode,
  } from "../coverage/explorer";
  import { isImeComposition } from "../keyboard/imeGuard";

  let report: CoverageReport | null = $state(null);
  let baselineReport: CoverageReport | null = $state(null);
  let isScanning = $state(false);
  let scanError = $state<string | null>(null);
  let selectedPath = $state<string | null>(null);
  // Raw: the whole file's lines, replaced wholesale on each load.
  let sourceLines: string[] = $state.raw([]);
  let hitMap: Map<number, number> = $state(new Map());
  let fileError = $state<string | null>(null);
  let contentError = $state<string | null>(null);
  let isLoadingFile = $state(false);
  let fileLoaded = $state(false);
  let linesTruncated = $state(false);
  let scanTruncated = $state(false);
  let fileIsStale = $state(false);
  let showStaleOverlay = $state(false);
  let diagnosticsOpen = $state(false);
  let reportVersion = $state(0);
  let scanInflight: AsyncGuard | null = null;
  /** Measurement time of the report currently applied, so a revalidation
   *  triggered by the watcher is adopted exactly once. */
  let appliedMeasurementAt: number | null = null;
  let lastScanAt = $state<number | null>(null);
  let fileQuery = $state("");
  let languageFilter = $state("");
  let coverageFilter = $state<CoverageFilter>("all");
  let fileSort = $state<CoverageSort>("missed");
  let activeMetric = $state<CoverageMetric>("lines");
  let viewMode = $state<CoverageViewMode>("flat");
  let expandedDirs = $state<Set<string>>(new Set());
  let coverageScope = $state<CoverageScope>("all");
  let branchReport = $state<CoverageReport | null>(null);
  let isLoadingBranch = $state(false);
  let branchScanInflight: AsyncGuard | null = null;
  let diffAgentScope = $state(false);
  let fileScrollTop = $state(0);
  let sourceScrollTop = $state(0);
  let activeMissed = $state<number | null>(null);
  let selectedScope = $state(false);
  let coverageRoot = $state<HTMLDivElement>();
  let languageStrip = $state<HTMLDivElement>();
  let gatesExpanded = $state(true);
  /** The report files list in the aside opens on LIST_PREVIEW_ROWS and resets per repository. */
  let artifactsExpanded = $state(false);
  // A derived compares by value, so the reset runs on a repository switch and
  // not on every repoStore publish (repoStoreEffects.contract.test.ts).
  const artifactsRepo = $derived($repoStore.currentPath ?? "");
  $effect(() => {
    void artifactsRepo;
    artifactsExpanded = false;
    diagnosticsOpen = false;
    expandedDirs = new Set();
    coverageScope = "all";
    branchReport = null;
    isLoadingBranch = false;
    branchScanInflight?.cancel();
    diffAgentScope = false;
  });
  const effectiveGateEvaluation = $derived.by(() =>
    resolveEffectiveGateEvaluation(report, $interfaceStore.coveragePassThreshold),
  );
  const usingWorkspaceFallback = $derived(
    effectiveGateEvaluation?.source_kind === "default" ||
      effectiveGateEvaluation?.source_kind === "none",
  );
  const overallColorThresholds = $derived.by(() => {
    const pass =
      effectiveGateEvaluation?.overall_required ??
      $interfaceStore.coveragePassThreshold;
    return usingWorkspaceFallback
      ? { pass, warn: $interfaceStore.coverageWarnThreshold }
      : { pass };
  });
  const staleFilesList = $derived.by(() => report?.stale_files ?? []);
  const stalePathSet = $derived(new Set(staleFilesList.map((file) => file.path.toLowerCase())));
  const sidebarFiles = $derived.by(() => [...(report?.files ?? []), ...staleFilesList]);
  const defaultBaseBranch = $derived.by(() => {
    const names = new Set($repoStore.branches.map((b) => b.name));
    if (names.has("main")) return "main";
    if (names.has("master")) return "master";
    if (names.has("develop")) return "develop";
    return "main";
  });
  const activeReport = $derived(coverageScope === "branch" ? (branchReport ?? report) : report);
  const activeDiffCoverage = $derived(activeReport?.diff_coverage ?? null);
  const visibleFiles = $derived.by(() =>
    filterCoverageFiles(
      sidebarFiles,
      fileQuery,
      languageFilter,
      coverageFilter,
      fileSort,
      effectiveGateEvaluation,
      $interfaceStore.coveragePassThreshold,
      activeMetric,
    ),
  );
  const sidebarRows = $derived.by<CoverageTreeRow[]>(() => {
    if (viewMode === "tree") {
      return flattenCoverageTree(
        visibleFiles,
        fileSort,
        activeMetric,
        expandedDirs,
        fileQuery.trim().length > 0,
      );
    }
    return visibleFiles.map((file) => ({
      kind: "file" as const,
      key: `file:${file.path}`,
      depth: 0,
      file,
    }));
  });
  const metricNoun = $derived(activeMetric === "branches" ? "branches" : activeMetric === "functions" ? "functions" : "lines");
  const visibleDiffFiles = $derived.by(() =>
    filterDiffCoverageFiles(
      activeDiffCoverage?.files ?? [],
      fileQuery,
      languageFilter,
      coverageFilter,
      fileSort,
      effectiveGateEvaluation,
      $interfaceStore.coveragePassThreshold,
    ),
  );
  const coverageDelta = $derived<CoverageDeltaSummary | null>(computeCoverageDelta(baselineReport, report));
  const filterLanguages = $derived.by(() => {
    const source = coverageScope === "all" ? sidebarFiles : (activeDiffCoverage?.files ?? []);
    return [...new Set(source.map((file) => file.language))].sort();
  });
  const selectedDiffFile = $derived.by<DiffFileCoverage | null>(
    () => activeDiffCoverage?.files.find((file) => samePath(file.path, selectedPath)) ?? null,
  );
  /** A changed file with no coverage records still opens in the source pane. */
  const selectedDiffSummary = $derived.by<FileCoverageSummary | undefined>(() => {
    if (!selectedDiffFile) return undefined;
    return {
      path: selectedDiffFile.path,
      language: selectedDiffFile.language,
      color_hex: selectedDiffFile.color_hex,
      lines_found: selectedDiffFile.changed_lines_found,
      lines_hit: selectedDiffFile.changed_lines_hit,
      percentage: selectedDiffFile.percentage,
    };
  });
  const selectedLiveFile = $derived.by(() => report?.files.find(file => samePath(file.path, selectedPath)));
  const selectedStaleFile = $derived.by(() => staleFilesList.find(file => samePath(file.path, selectedPath)));
  const selectedFile = $derived(selectedLiveFile ?? selectedStaleFile ?? selectedDiffSummary);
  const selectedIsStale = $derived(fileIsStale || (selectedLiveFile === undefined && selectedStaleFile !== undefined));
  const missedBlocks = $derived(isLoadingFile || !fileLoaded || fileError || (selectedIsStale && !showStaleOverlay) ? [] : missedLineBlocks(hitMap, sourceLines.length));
  const activeBlockIndex = $derived(missedBlocks.findIndex(block => block.start === activeMissed));
  const activeBlock = $derived(missedBlocks[activeBlockIndex]);
  const selectedVisible = $derived(
    coverageScope === "all"
      ? visibleFiles.some((file) => file.path === selectedFile?.path)
      : visibleDiffFiles.some((file) => file.path === selectedFile?.path),
  );
  const reportAge = $derived.by(() => summarizeReportAge(report?.artifacts));

  function colorForLanguage(language: string, percentage: number): string {
    const familyGate = familyGateForLanguage(effectiveGateEvaluation, language);
    if (familyGate) {
      return coverageBarColor(
        percentage,
        usingWorkspaceFallback
          ? { pass: familyGate.required, warn: $interfaceStore.coverageWarnThreshold }
          : { pass: familyGate.required },
      );
    }
    return coverageBarColor(percentage, overallColorThresholds);
  }

  function colorForFile(file: FileCoverageSummary): string {
    const fileGate = fileGateForPath(effectiveGateEvaluation, file.path);
    if (fileGate) {
      return coverageBarColor(
        file.percentage,
        usingWorkspaceFallback
          ? { pass: fileGate.required, warn: $interfaceStore.coverageWarnThreshold }
          : { pass: fileGate.required },
      );
    }
    return colorForLanguage(file.language, file.percentage);
  }

  function showFailingFiles() {
    fileQuery = "";
    languageFilter = "";
    coverageFilter = "failing_gate";
    fileSort = "coverage";
  }

  function toggleDir(dirPath: string) {
    const next = new Set(expandedDirs);
    if (next.has(dirPath)) next.delete(dirPath);
    else next.add(dirPath);
    expandedDirs = next;
  }

  async function loadBranchCoverage(repo: string, baseRef: string) {
    branchScanInflight?.cancel();
    const guard = createAsyncGuard();
    branchScanInflight = guard;
    isLoadingBranch = true;
    try {
      const next = await scanCoverageForBase(repo, baseRef);
      if (!guard.isLive()) return;
      branchReport = next;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      scanError = reportPanelError("coverage", err);
    } finally {
      if (guard.isLive()) isLoadingBranch = false;
    }
  }

  function setCoverageScope(next: CoverageScope) {
    coverageScope = next;
    const repo = $repoStore.currentPath;
    if (next === "branch" && repo) {
      void loadBranchCoverage(repo, defaultBaseBranch);
    }
  }

  $effect(() => {
    void visibleFiles;
    void viewMode;
    untrack(() => {
      if (fileScrollTop !== 0) fileScrollTop = 0;
    });
  });
  $effect(() => {
    if (!selectedFile) untrack(() => { selectedScope = false; });
  });

  function clearFileFilters() {
    fileQuery = "";
    languageFilter = "";
    coverageFilter = "all";
  }

  const coverageFileRowHeight = $derived(
    resolveRowHeight("coverageFile", $interfaceStore.density, $effectiveCssScale),
  );
  const coverageSourceRowHeight = $derived(
    resolveRowHeight("coverageSource", $interfaceStore.density, $effectiveCssScale),
  );

  function jumpMissed(direction: 1 | -1) {
    activeMissed = moveMissedBlock(missedBlocks, activeMissed, direction);
    if (activeMissed !== null) sourceScrollTop = Math.max(0, (activeMissed - 3) * coverageSourceRowHeight);
  }

  function coverageKey(event: KeyboardEvent) {
    if (!(event.target instanceof Node) || !coverageRoot?.contains(event.target)) return;
    if (event.defaultPrevented || isImeComposition(event) || !event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.target instanceof HTMLElement && event.target.closest("input, textarea, select, [contenteditable=true]")) return;
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    if (!missedBlocks.length) return;
    event.preventDefault();
    event.stopPropagation();
    jumpMissed(event.key === "ArrowDown" ? 1 : -1);
  }
  let reportCopied = $state(false);
  const reportFlash = createCopyFlash((value) => (reportCopied = value));

  function beginScan(): AsyncGuard {
    scanInflight?.cancel();
    const guard = createAsyncGuard();
    scanInflight = guard;
    return guard;
  }

  /**
   * Adopts a measured report into the panel: selection, gutter invalidation
   * and the local cache.
   *
   * Split out because a report now reaches this panel two ways — a scan it
   * started, and a revalidation the file watcher triggered — and both must
   * land identically. `measuredAt` is recorded so the subscription can tell a
   * measurement it has already applied from a genuinely new one.
   */
  function recordBaseline() {
    const repo = $repoStore.currentPath;
    if (!repo || !report) return;
    baselineReport = report;
    baselineCache.set(repo, report);
  }

  function clearBaseline() {
    const repo = $repoStore.currentPath;
    baselineReport = null;
    if (repo) baselineCache.set(repo, null);
  }

  function applyReport(repo: string, next: CoverageReport, measuredAt: number | null) {
    const newMeasurement = measuredAt !== appliedMeasurementAt;
    appliedMeasurementAt = measuredAt;
    lastScanAt = measuredAt;
    const prev = report;
    if (newMeasurement && prev && baselineReport === null && reportsHaveDifferentCoverage(prev, next)) {
      baselineReport = prev;
      baselineCache.set(repo, prev);
    }
    report = next;
    reportCache.set(repo, next);
    // Case-insensitive on purpose: the backend folds case when serving
    // detail lookups, so a path differing only in case from the artifact's
    // recorded form must not be reset to files[0]. Also preserve a file that
    // transitioned into `stale_files` after an edit so the user stays on it.
    const nextStale = next.stale_files ?? [];
    const wanted = selectedPath;
    const retained =
      wanted !== null &&
      (next.files.some((f) => samePath(f.path, wanted)) ||
        nextStale.some((f) => samePath(f.path, wanted)));
    if (!retained) {
      const first = next.files[0]?.path ?? nextStale[0]?.path ?? null;
      selectedPath = first;
      // The auto-pick is a real selection: echo it into the per-repo session
      // store so persistence and the other views agree on what is showing.
      if (first) repoStore.selectFilePath(first);
    }
    // Identical totals can hide a different set of missed lines. Refresh
    // details for each new measurement; duplicate publications of the same
    // measurement still keep the existing gutter.
    const nextLiveEntry = selectedPath ? next.files.find((f) => samePath(f.path, selectedPath)) : undefined;
    const prevLiveEntry =
      prev && selectedPath ? prev.files.find((f) => samePath(f.path, selectedPath)) : undefined;
    const nextStaleEntry = selectedPath ? nextStale.find((f) => samePath(f.path, selectedPath)) : undefined;
    const prevStaleEntry =
      prev && selectedPath ? (prev.stale_files ?? []).find((f) => samePath(f.path, selectedPath)) : undefined;
    const nextEntry = nextLiveEntry ?? nextStaleEntry;
    const prevEntry = prevLiveEntry ?? prevStaleEntry;
    const staleChanged = Boolean(prevStaleEntry) !== Boolean(nextStaleEntry);
    if (
      newMeasurement ||
      staleChanged ||
      !prevEntry ||
      !nextEntry ||
      !sameCoverageSummary(prevEntry, nextEntry)
    ) {
      reportVersion += 1;
    }
  }

  /**
   * Runs a coverage measurement and applies it.
   *
   * The scan itself now belongs to the shared `coverageMetric`: this component
   * and `PulseView` used to invoke `cmd_scan_coverage` independently, keep
   * separate caches, and could show different numbers for the same repository.
   * `force` because every caller here is an explicit action — opening the
   * repository, pressing Rescan, or finishing a generate step — and each must
   * measure the tree as it is now rather than join a scan that started before
   * the command ran.
   */
  async function scan(repo: string, guard: AsyncGuard): Promise<CoverageReport | null> {
    isScanning = true;
    scanError = null;
    try {
      await coverageMetric.refresh(repo, { force: true });
      if (!guard.isLive()) return null;
      const snap = coverageMetric.snapshot(repo);
      if (snap.state === "failed" || snap.value === null) {
        // The metric already formatted and logged this through the same
        // reporter the old catch block used. A failed refresh retains its
        // last good value, which must not be adopted as a successful scan.
        if (snap.state === "failed") scanError = snap.error;
        return null;
      }
      applyReport(repo, snap.value, snap.measuredAt);
      return snap.value;
    } catch (err: unknown) {
      if (!guard.isLive()) return null;
      scanError = reportPanelError("coverage", err);
      return null;
    } finally {
      if (guard.isLive()) isScanning = false;
    }
  }

  /**
   * Adopts a measurement this component did not ask for.
   *
   * The watcher revalidates coverage whenever the repository settles, so a new
   * report can arrive while the user is just looking at the panel — after a
   * test run in their own terminal, for instance.
   *
   * Two guards, and both are load-bearing. `isScanning` suppresses the
   * publication caused by this panel's *own* `refresh`, which is delivered
   * before `scan` resumes from its await; without it every scan would adopt
   * its own result and start another, forever. `appliedMeasurementAt` then
   * makes adoption idempotent for every later re-publication of the same
   * measurement. Note this applies the report the metric already has rather
   * than scanning again — the measurement has happened, and repeating it would
   * be the duplication this refactor removed.
   */
  function adoptExternalMeasurement(repo: string, next: CoverageReport, measuredAt: number | null) {
    if (isScanning) return;
    if (measuredAt === null || measuredAt === appliedMeasurementAt) return;
    scanError = null;
    applyReport(repo, next, measuredAt);
  }

  function rescan() {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const guard = beginScan();
    void scan(repo, guard);
    if (coverageScope === "branch") {
      void loadBranchCoverage(repo, defaultBaseBranch);
    }
  }

  /** A rescan whose result the caller needs, not just its side effect. */
  async function rescanAwaited(): Promise<CoverageReport | null> {
    const repo = $repoStore.currentPath;
    if (!repo) return null;
    return await scan(repo, beginScan());
  }

  /** Copies the same complete, bounded snapshot used by MANVI analysis. */
  async function copyCoverageReport() {
    const current = report;
    const repo = $repoStore.currentPath;
    if (!current || !repo) return;
    if (await copyText(formatCoverageReport(current, repo, coverageExclusions))) {
      // A copy can settle after a repo switch. The clipboard write already
      // happened, but stale success feedback must not leak into the new repo.
      if ($repoStore.currentPath !== repo || report !== current) return;
      reportFlash.flash();
    }
  }

  // ---------------------------------------------------------------------------
  // MANVI: local-model analysis of the coverage report
  // ---------------------------------------------------------------------------

  /**
   * `no_data` is the outcome that used to be reported as `passed`: the command
   * ran, exited 0, and the rescan still found no coverage for that family.
   * A generator that produced nothing has not succeeded, and saying so is the
   * whole point — `go test` over a package with no tests exits 0 and writes a
   * coverprofile with no records, which is exactly how a repository ends up
   * with a green checkmark and no coverage.
   */
  interface ScriptStatus {
    label: string;
    running: boolean;
    /**
     * `cancelled`: another coverage action took over while this one ran, so
     * its outcome was never recorded. Not a failure — the command may well
     * have finished — but not a running row either, which is what a
     * superseded run used to stay as, disabling every run control with it.
     */
    status?: "passed" | "failed" | "no_data" | "cancelled";
    /** Which invocation owns this row, so a superseded one cannot settle a newer one. */
    runId?: number;
    /** Complete captured output, for the copied diagnostics. */
    detail?: string;
    /** One line naming what happened, for the status row. */
    summary?: string;
    /**
     * Set when this result came from an automatic retry.
     *
     * A recovered run measured a smaller codebase than the user asked about,
     * so every surface that shows the outcome must show this too. A bare
     * "passed" here would be a percentage over a quietly reduced denominator.
     */
    recovery?: { note: string; limitation?: CoverageLimitation | null };
  }

  let aiOpen = $state(false);
  let generating = $state(false);
  let aiGeneration: AiGeneration | null = $state(null);
  let aiError = $state<string | null>(null);
  let generationCopied = $state(false);
  let generationInflight: AsyncGuard | null = null;
  let opsInflight: AsyncGuard | null = null;
  let opsAbort: AbortController | null = null;
  let stoppingRun = $state(false);
  let liveOutput = $state("");
  let liveOutputLabel = $state("");
  let liveOutputTruncated = $state(false);
  let liveOutputExpanded = $state(false);
  let liveOutputCopied = $state(false);
  const liveOutputFlash = createCopyFlash((value) => (liveOutputCopied = value));
  let stepResults: Record<
    string,
    {
      running: boolean;
      status?: "passed" | "failed" | "cancelled";
      detail?: string;
      summary?: string;
      duration_ms?: number;
      runId?: number;
      recovery?: { note: string; limitation?: CoverageLimitation | null };
    }
  > = $state({});
  let aiSteps = $derived.by<RunnablePlanStep[]>(() => {
    if (!aiGeneration?.text) return [];
    return buildRunnablePlanSteps(aiGeneration.text);
  });

  /** Issued per command invocation; see `ScriptStatus.runId`. */
  let nextRunId = 0;
  let runningAll = $state(false);
  let scriptStatuses: Record<string, ScriptStatus> = $state({});

  /**
   * Commands whose coverage only exists because GitPulse retried them with
   * files excluded.
   *
   * Derived from the run statuses rather than tracked separately, so the
   * report and the panel cannot disagree about what was left out.
   */
  let coverageExclusions = $derived([
    ...Object.values(scriptStatuses)
      .filter((status) => status.status === "passed" && status.recovery?.limitation)
      .map((status) => ({ command: status.label, limitation: status.recovery!.limitation! })),
    ...aiSteps.flatMap((step) => {
      const res = stepResults[step.id];
      if (res?.status !== "passed" || !res.recovery?.limitation) return [];
      return [{ command: step.command ?? step.text, limitation: res.recovery.limitation }];
    }),
  ]);
  let runningMissing = $state(false);
  const aiFlash = createCopyFlash((value) => (generationCopied = value));
  let copiedScriptKey = $state<string | null>(null);
  let copiedScriptTimer: number | null = null;
  let copiedAllFailed = $state(false);
  let copiedAllTimer: number | null = null;
  let scanErrorCopied = $state(false);
  const scanErrorFlash = createCopyFlash((value) => (scanErrorCopied = value));
  let copiedStepId = $state<string | null>(null);
  let copiedStepTimer: number | null = null;
  let issueSubmitting = $state(false);
  let issueNotice = $state<string | null>(null);
  let issueError = $state<string | null>(null);
  let issueUrl = $state<string | null>(null);

  let aiReady = $derived($aiReadiness.ready);
  let aiTarget = $derived(describeAiTarget($aiReadiness));
  /**
   * The single decision point for what coverage generation is offered. Both
   * the header strip and the empty-state sidebar render from this; neither
   * re-derives runnability from the raw family rows.
   */
  let familyViews = $derived.by<CoverageFamilyView[]>(() =>
    coverageFamilyViews((report as CoverageReport | null)?.families),
  );
  let missingPipelines = $derived.by<MissingCoveragePipeline[]>(() =>
    familyViews
      .filter((view) => !view.found)
      .map((view) => view.pipeline)
      .filter((pipeline): pipeline is MissingCoveragePipeline => pipeline !== null),
  );
  /**
   * The strip renders the families that still owe a report; the rest are
   * summarised by count. Split here rather than in the template so the two
   * halves cannot disagree about which family belongs to which.
   */
  let unfoundViews = $derived(familyViews.filter((view) => !view.found));
  let foundViews = $derived(familyViews.filter((view) => view.found));
  /**
   * A scan landed and no artifact contributed a file. The wide pane then
   * carries the per-family guidance, so the strip and the file sidebar do not
   * repeat it.
   */
  let noCoverageFiles = $derived.by(
    () => report !== null && report.files.length === 0 && (report.stale_files?.length ?? 0) === 0,
  );
  let stripFamilies = $derived(noCoverageFiles ? [] : unfoundViews);
  let regenerableFoundViews = $derived(
    noCoverageFiles ? [] : foundViews.filter((view) => view.pipeline !== null),
  );
  const selectedFamilyView = $derived.by(() => {
    const lang = selectedFile?.language;
    if (!lang) return undefined;
    return familyViews.find((view) => view.status.languages.includes(lang));
  });
  /** The family whose pipeline is running, so only its button says "Running…". */
  let activeFamily = $state<string | null>(null);
  /**
   * Why this scan is partial, from the same owner that decides *that* it is.
   * The header shows the first reason and hovers the rest; a warning the
   * reader cannot resolve to a cause is the shape this panel had before.
   */
  let scanReasons = $derived(
    isScanning || scanError !== null
      ? []
      : coverageScanReasons(report as CoverageReport | null, coverageExclusions.length > 0),
  );
  let scanStatusPartial = $derived(scanError !== null || scanReasons.length > 0);
  let scanStatusTitle = $derived(
    scanError !== null
      ? scanError
      : scanReasons.length > 0
        ? `This scan covers less than the repository:\n· ${scanReasons.join("\n· ")}`
        : "Every detected language contributed a coverage report and no scan bound fired.",
  );
  /**
   * Exact retained/observed counts for the caps that fired, e.g.
   * "4000 of 12873 covered files". Empty when the scan published no notices —
   * budget exhaustion and partial directory listings have no honest total, and
   * inventing one would be worse than the bare flag.
   */
  let cappedDetail = $derived(
    ((report as CoverageReport | null)?.limit_notices ?? [])
      .filter((notice) => notice && notice.total > notice.kept)
      .map((notice) => `${notice.kept} of ${notice.total} ${notice.resource}`)
      .join(" · "),
  );
  let anyScriptRunning = $derived(Object.values(scriptStatuses).some((status) => status.running));
  let anyStepRunning = $derived(Object.values(stepResults).some((result) => result.running));
  let anyRunActive = $derived(runningMissing || runningAll || anyScriptRunning || anyStepRunning);
  let runStartedAt = $state<number | null>(null);
  let elapsedSecs = $state(0);

  $effect(() => {
    if (!anyRunActive) {
      runStartedAt = null;
      elapsedSecs = 0;
      stoppingRun = false;
      return;
    }
    const started = untrack(() => runStartedAt) ?? Date.now();
    runStartedAt = started;
    elapsedSecs = Math.max(0, Math.floor((Date.now() - started) / 1000));
    const timer = window.setInterval(() => {
      elapsedSecs = Math.max(0, Math.floor((Date.now() - started) / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  });

  function formatElapsed(secs: number): string {
    if (secs < 60) return `${secs}s`;
    const mins = Math.floor(secs / 60);
    const rem = secs % 60;
    return `${mins}m ${rem < 10 ? `0${rem}` : rem}s`;
  }
  /**
   * One predicate for "no coverage command may start right now". It was
   * copy-pasted across five buttons, and one copy already differed from the
   * rest — a set of conditions maintained in five places is a set that will
   * disagree.
   *
   * Every command, MANVI plan step or coverage script, takes the one
   * `opsInflight` guard and cancels whichever run held it. So this must
   * cover both kinds: the plan steps were gated without the scripts, and
   * pressing one mid-script cancelled the script into a permanent "running".
   */
  let runControlsDisabled = $derived(
    anyRunActive || isScanning || issueSubmitting,
  );
  /**
   * Every run that did not deliver coverage, in the shape the diagnostics
   * formatter wants. A `no_data` run belongs here as much as a failed one:
   * the user pressed a button, it did not produce coverage, and the output
   * that explains why is the thing worth copying. The formatter prints each
   * entry's own status so the two are never conflated.
   */
  let unsuccessfulScripts = $derived.by<FailedCoverageScript[]>(() =>
    Object.values(scriptStatuses)
      .filter((status) => status.status === "failed" || status.status === "no_data")
      .map((status) => ({
        label: status.label,
        detail: status.detail,
        status: status.status === "no_data" ? ("no_data" as const) : ("failed" as const),
      })),
  );

  function beginOps(): AsyncGuard {
    opsAbort?.abort();
    opsAbort = new AbortController();
    stoppingRun = false;
    opsInflight?.cancel();
    const guard = createAsyncGuard();
    opsInflight = guard;
    return guard;
  }

  /** Requests OS-level cancellation of the active coverage command while keeping its partial output. */
  function stopActiveRun() {
    if (!anyRunActive || stoppingRun) return;
    stoppingRun = true;
    opsAbort?.abort();
  }

  function beginLiveOutput(label: string) {
    liveOutput = "";
    liveOutputLabel = label;
    liveOutputTruncated = false;
    liveOutputExpanded = true;
  }

  function handleLiveOutput(guard: AsyncGuard, chunk: ManviActionOutputChunk) {
    if (!guard.isLive() || !chunk.text) return;
    const next = appendOutputTail(liveOutput, chunk.text);
    liveOutput = next.text;
    if (next.truncated) liveOutputTruncated = true;
  }

  async function copyLiveOutput() {
    if (!liveOutput.trim()) return;
    try {
      await copyText(liveOutput);
      liveOutputFlash.flash();
    } catch (err: unknown) {
      reportPanelError("coverage", err);
    }
  }

  /** Drops all MANVI state; called on repo switch so stale output never leaks across repos. */
  function resetManvi() {
    generationInflight?.cancel();
    generationInflight = null;
    opsAbort?.abort();
    opsAbort = null;
    stoppingRun = false;
    opsInflight?.cancel();
    opsInflight = null;
    liveOutput = "";
    liveOutputLabel = "";
    liveOutputTruncated = false;
    liveOutputExpanded = false;
    liveOutputFlash.reset();
    generating = false;
    aiGeneration = null;
    aiError = null;
    reportFlash.reset();
    aiFlash.reset();
    copiedScriptKey = null;
    if (copiedScriptTimer !== null) {
      window.clearTimeout(copiedScriptTimer);
      copiedScriptTimer = null;
    }
    copiedAllFailed = false;
    if (copiedAllTimer !== null) {
      window.clearTimeout(copiedAllTimer);
      copiedAllTimer = null;
    }
    scanErrorFlash.reset();
    copiedStepId = null;
    if (copiedStepTimer !== null) {
      window.clearTimeout(copiedStepTimer);
      copiedStepTimer = null;
    }
    stepResults = {};
    runningAll = false;
    runningMissing = false;
    activeFamily = null;
    scriptStatuses = {};
    issueSubmitting = false;
    issueNotice = null;
    issueError = null;
    issueUrl = null;
  }

  /**
   * Files this exact bounded snapshot through repoStore's canonical guarded
   * GitHub issue owner. The draft intentionally excludes the local path and
   * command output; MANVI prose is optional and path-redacted by the formatter.
   */
  async function reportCoverageIssue() {
    const current = report;
    const repo = $repoStore.currentPath;
    if (
      !current ||
      !repo ||
      issueSubmitting ||
      isScanning ||
      generating ||
      runningAll ||
      runningMissing ||
      anyScriptRunning
    ) return;
    issueSubmitting = true;
    issueNotice = null;
    issueError = null;
    issueUrl = null;
    try {
      const draft = buildCoverageIssueDraft(current, repo, aiGeneration?.text);
      const confirmed = await askConfirm({
        title: "Create coverage issue",
        message:
          `${draft.title}\n\nCreate this issue on the repository's configured GitHub remote? ` +
          "The draft excludes the local checkout path and command output.",
        confirmLabel: "Create issue",
      });
      if (!confirmed || $repoStore.currentPath !== repo) return;

      // Do not require a `coverage` label: repositories are not guaranteed to
      // define one, and a missing label would make an otherwise valid issue fail.
      const outcome = await repoStore.reportIssue(draft.title, draft.body, []);
      if ($repoStore.currentPath !== repo) return;
      if (!outcome.ok) {
        issueError = outcome.error ?? "No reason was reported.";
        return;
      }
      issueUrl = outcome.output ?? null;
      const policy = outcome.policy ? ` — ${verdictLabel(outcome.policy)}` : "";
      const clipped = draft.clipped ? " Draft content was explicitly clipped." : "";
      issueNotice = `Coverage issue created${policy}.${clipped}`;
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) issueError = formatError(err);
    } finally {
      issueSubmitting = false;
    }
  }

  async function openCoverageIssue() {
    if (!issueUrl) return;
    try {
      await openExternalUrl(issueUrl);
    } catch (err: unknown) {
      issueError = reportPanelError("coverage", err);
    }
  }

  async function generateAiReport() {
    const current = report;
    const repo = $repoStore.currentPath;
    if (!current || !repo || generating) return;
    generationInflight?.cancel();
    const guard = createAsyncGuard();
    generationInflight = guard;
    generating = true;
    aiError = null;
    aiGeneration = null;
    stepResults = {};
    let generationCompleted = false;
    try {
      // The model reasons about these numbers and drafts issues from them.
      // Handing it a percentage without saying what was excluded would put
      // the omission into every recommendation it makes.
      const next = await harnessStore.coverageReport(
        repo,
        formatCoverageReport(current, repo, coverageExclusions),
      );
      generationCompleted = true;
      harnessStore.recordAction({
        repoPath: repo,
        kind: "coverage-report",
        label: "AI coverage analysis",
        ok: true,
      });
      if (!guard.isLive()) return;
      aiGeneration = next;
    } catch (err: unknown) {
      if (!generationCompleted) {
        harnessStore.recordAction({
          repoPath: repo,
          kind: "coverage-report",
          label: "AI coverage analysis",
          ok: false,
        });
      }
      if (!guard.isLive()) return;
      aiError = reportPanelError("coverage", err);
    } finally {
      if (guard.isLive()) generating = false;
    }
  }

  async function copyGeneration() {
    if (!aiGeneration?.text) return;
    await aiFlash.copy(aiGeneration.text);
  }

  async function copyFailedScript(key: string, status: ScriptStatus) {
    const text = formatFailedCoverageDiagnostics(
      [
        {
          label: status.label,
          detail: status.detail,
          status: status.status === "no_data" ? "no_data" : "failed",
        },
      ],
      { repoPath: $repoStore.currentPath },
    );
    if (await copyText(text)) {
      copiedScriptKey = key;
      if (copiedScriptTimer !== null) window.clearTimeout(copiedScriptTimer);
      copiedScriptTimer = window.setTimeout(() => {
        copiedScriptTimer = null;
        if (copiedScriptKey === key) copiedScriptKey = null;
      }, 1500);
    }
  }

  async function copyAllFailedScripts() {
    if (unsuccessfulScripts.length === 0) return;
    const text = formatFailedCoverageDiagnostics(unsuccessfulScripts, {
      repoPath: $repoStore.currentPath,
      scanError,
    });
    if (await copyText(text)) {
      copiedAllFailed = true;
      if (copiedAllTimer !== null) window.clearTimeout(copiedAllTimer);
      copiedAllTimer = window.setTimeout(() => {
        copiedAllTimer = null;
        copiedAllFailed = false;
      }, 1500);
    }
  }

  async function copyScanError() {
    if (!scanError) return;
    const text = formatFailedCoverageDiagnostics([], {
      repoPath: $repoStore.currentPath,
      scanError,
    });
    await scanErrorFlash.copy(text);
  }

  async function copyStepOutput(step: RunnablePlanStep, res: { detail?: string }) {
    let text = `$ ${step.command ?? step.text}\n`;
    if (res.detail) text += `${res.detail}\n`;
    if (await copyText(text.trim())) {
      copiedStepId = step.id;
      if (copiedStepTimer !== null) window.clearTimeout(copiedStepTimer);
      copiedStepTimer = window.setTimeout(() => {
        copiedStepTimer = null;
        if (copiedStepId === step.id) copiedStepId = null;
      }, 1500);
    }
  }

  /**
   * Runs one plan step through the gated terminal runner. Fresh artifacts only
   * matter once the command has settled — pass or fail — so a rescan always
   * follows.
   *
   * A run whose guard is cancelled mid-flight returns without writing its
   * outcome, which used to leave the row `running` for the life of the panel.
   * The `finally` clears it — only while the row is still this invocation's,
   * never a newer run's, and never a row in a repository switched to since.
   */
  async function runStep(step: RunnablePlanStep, guard: AsyncGuard): Promise<boolean> {
    const repoPath = $repoStore.currentPath;
    if (!step.argv || step.argv.length === 0 || !repoPath || issueSubmitting) return false;
    const runId = ++nextRunId;
    stepResults[step.id] = { running: true, runId };
    try {
      return await runStepOnce(step, step.argv, repoPath, guard, runId);
    } finally {
      const row = stepResults[step.id];
      if (row?.runId === runId && row.running) {
        stepResults[step.id] = { running: false, status: "cancelled", runId };
      }
      if (!anyRunActive) stoppingRun = false;
    }
  }

  async function runStepOnce(
    step: RunnablePlanStep,
    argv: string[],
    repoPath: string,
    guard: AsyncGuard,
    runId: number,
  ): Promise<boolean> {
    let passed = false;
    const actionLabel = step.command ?? step.text;
    beginLiveOutput(actionLabel);
    try {
      const res = await runManviAction({
        repoPath,
        argv,
        actionKind: "coverage",
        journalKind: "coverage-step",
        label: actionLabel,
        signal: opsAbort?.signal,
        onOutput: (chunk) => handleLiveOutput(guard, chunk),
      });
      passed = runPassed(res);
      if (!guard.isLive()) return false;

      let detail = formatRunDetail(res);
      let summary = formatRunSummary(res);
      let exitCode = res.exit_code;
      let durationMs = res.duration_ms;
      let recovery: CoverageRecovery | null = null;

      if (!passed && !res.cancelled) {
        // Strictly non-mutating recovery under the read-only `coverage`
        // action kind: bounded to one retry and never writes to the repo.
        const plan = planCoverageRecovery(argv, detail, {
          repoPath,
          goModules: report?.go_modules,
          goModulesPartial: report?.go_modules_partial,
        });
        if (plan) {
          stepResults[step.id] = { running: true, detail: plan.note, runId };
          const outcome = await runRecoverySteps(plan, repoPath, guard, {
            actionKind: "coverage",
            journalKind: "coverage-step",
          });
          if (outcome === null) return false;
          if (outcome.passed) {
            passed = true;
            recovery = plan;
            detail = outcome.detail;
            summary = outcome.summary;
            exitCode = outcome.exitCode;
            durationMs = outcome.durationMs;
          } else {
            detail = `${detail}\n\nAutomatic retry (${outcome.failedCommand}) also failed:\n${outcome.detail}`;
          }
        }
      }

      stepResults[step.id] = {
        running: false,
        status: res.cancelled ? "cancelled" : passed ? "passed" : "failed",
        detail,
        summary,
        duration_ms: durationMs,
        runId,
        ...(recovery
          ? { recovery: { note: recovery.note, limitation: recovery.limitation } }
          : {}),
      };
      if (res.cancelled) {
        stoppingRun = false;
        return false;
      }

      if (!passed && !res.cancelled) {
        diagnostics.error(
          "coverage",
          failureLogEntry(actionLabel, exitCode, detail),
        );
      }
    } catch (err: unknown) {
      passed = false;
      if (!guard.isLive()) return false;
      const detail = reportPanelError("coverage", err);
      stepResults[step.id] = {
        running: false,
        status: "failed",
        detail,
        runId,
      };
    }

    if (guard.isLive()) rescan();
    return passed;
  }

  async function runAllSteps() {
    if (runningAll || runningMissing || issueSubmitting) return;
    runningAll = true;
    const guard = beginOps();
    try {
      for (const step of aiSteps) {
        if (!guard.isLive() || opsAbort?.signal.aborted) break;
        if (step.argv && step.argv.length > 0) {
          const ok = await runStep(step, guard);
          if (!ok) break;
        }
      }
    } finally {
      runningAll = false;
      stoppingRun = false;
    }
  }

  /**
   * The status row's one-line text, capped so the chips strip stays readable.
   *
   * Prefers the run's own summary. Falls back to the detail's first line for
   * statuses that carry no run result (a tokenization refusal, an IPC error).
   */
  /*
   * The list is flat and every path shares a prefix, so right-truncating the
   * whole path renders rows that are identical up to the ellipsis
   * ("rust-port/crates/devmap-e…") and tells the reader nothing. Putting the
   * file name first means truncation eats the directory instead, which is the
   * half that repeats. `DiffFileRail` shows a name with the path on the title
   * for the same reason.
   */
  function pathLabel(path: string): { name: string; dir: string } {
    const cut = path.lastIndexOf("/");
    return cut === -1
      ? { name: path, dir: "" }
      : { name: path.slice(cut + 1), dir: path.slice(0, cut) };
  }

  function briefDetail(detail: string | undefined): string {
    if (!detail) return "";
    const firstLine = detail.split("\n")[0]?.trim() ?? "";
    if (firstLine.length <= 200) return firstLine;
    return `${firstLine.slice(0, 200)}…`;
  }

  /**
   * The diagnostics-ring entry for a failed command.
   *
   * The hint goes immediately after the header, before the output, so the one
   * line that names the real cause sits in the part of the message the ring's
   * length clamp always keeps.
   */
  function failureLogEntry(label: string, exitCode: number | null, detail: string): string {
    const hint = coverageFailureHint(label, detail);
    return [
      `Coverage command "${label}" failed (exit ${exitCode ?? "?"}):`,
      ...(hint ? [`Hint: ${hint}`] : []),
      detail,
    ].join("\n");
  }

  function scriptKey(family: string, command: string): string {
    return `${family}:${command}`;
  }

  /**
   * Runs a recovery plan's steps and reports one outcome for the set.
   *
   * `mode: "all"` requires every step to pass. Go coverage is cumulative
   * across modules, so accepting the first success would present a
   * whole-repository percentage measured over a single module. `null` means
   * the run was cancelled and neither answer applies.
   */
  async function runRecoverySteps(
    plan: CoverageRecovery,
    repoPath: string,
    guard: AsyncGuard,
    options: {
      actionKind?: "coverage" | "coverage_generator";
      journalKind?: "coverage-step" | "coverage-script";
    } = {},
  ): Promise<{
    passed: boolean;
    cancelled?: boolean;
    detail: string;
    summary: string;
    exitCode: number | null;
    durationMs: number;
    failedCommand: string;
  } | null> {
    const details: string[] = [];
    const label = (step: CoverageRecoveryStep, body: string) =>
      plan.steps.length > 1 ? `${step.command}:\n${body}` : body;
    let last: { res: TerminalRunResult; step: CoverageRecoveryStep } | null = null;
    let totalDurationMs = 0;
    const actionKind = options.actionKind ?? "coverage_generator";
    const journalKind = options.journalKind ?? "coverage-script";
    for (const step of plan.steps) {
      if (!guard.isLive() || opsAbort?.signal.aborted) return null;
      const res = await invokeCoverageCommand(step.argv, repoPath, step.command, guard, {
        actionKind,
        journalKind,
      });
      if (!guard.isLive()) return null;
      totalDurationMs += res.duration_ms;
      details.push(label(step, formatRunDetail(res)));
      last = { res, step };
      if (res.cancelled) {
        return {
          passed: false,
          cancelled: true,
          detail: details.join("\n\n"),
          summary: formatRunSummary(res),
          exitCode: res.exit_code,
          durationMs: totalDurationMs,
          failedCommand: step.command,
        };
      }
      if (!runPassed(res)) {
        return {
          passed: false,
          detail: details.join("\n\n"),
          summary: formatRunSummary(res),
          exitCode: res.exit_code,
          durationMs: totalDurationMs,
          failedCommand: step.command,
        };
      }
      if (plan.mode === "first_success") break;
    }
    if (!last) return null;
    return {
      passed: true,
      detail: details.join("\n\n"),
      summary: formatRunSummary(last.res),
      exitCode: last.res.exit_code,
      durationMs: totalDurationMs,
      failedCommand: last.step.command,
    };
  }

  /**
   * The single place a coverage command crosses IPC. The first attempt and an
   * automatic retry go through here identically, so a retry can never reach
   * the backend under looser terms than the command it replaces.
   */
  async function invokeCoverageCommand(
    argv: string[],
    repoPath: string,
    actionLabel: string,
    guard: AsyncGuard,
    kinds: {
      actionKind?: "coverage" | "coverage_generator";
      journalKind?: "coverage-step" | "coverage-script";
    } = {},
  ): Promise<TerminalRunResult> {
    beginLiveOutput(actionLabel);
    return runManviAction({
      repoPath,
      argv,
      actionKind: kinds.actionKind ?? "coverage_generator",
      journalKind: kinds.journalKind ?? "coverage-script",
      label: actionLabel,
      signal: opsAbort?.signal,
      onOutput: (chunk) => handleLiveOutput(guard, chunk),
    });
  }

  async function runCoverageScript(
    family: string,
    command: string,
    options: {
      rescan?: boolean;
      guard?: AsyncGuard;
      kind?: "setup" | "generate";
      durationHint?: string;
      /** Off for a run that is itself a retry, so recovery cannot recurse. */
      recover?: boolean;
    } = {},
  ): Promise<boolean> {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || issueSubmitting) return false;
    const key = scriptKey(family, command);
    const tokenized = tokenizeCommand(command);
    const label = options.kind === "setup" ? `setup: ${command}` : command;
    if (!tokenized.ok) {
      scriptStatuses[key] = {
        label,
        running: false,
        status: "failed",
        detail: tokenized.error,
      };
      reportPanelError("coverage", `Invalid coverage command "${command}": ${tokenized.error}`);
      harnessStore.recordAction({
        repoPath,
        kind: "coverage-script",
        label: command,
        ok: false,
      });
      return false;
    }
    const guard = options.guard ?? beginOps();
    const signal = opsAbort?.signal;
    if (!guard.isLive() || signal?.aborted) return false;
    const runId = ++nextRunId;
    scriptStatuses[key] = {
      label,
      running: true,
      detail: options.durationHint || undefined,
      runId,
    };

    let passed = false;
    let cancelled = false;
    try {
      const res = await invokeCoverageCommand(tokenized.argv, repoPath, command, guard);
      if (!guard.isLive()) return false;

      cancelled = res.cancelled;
      passed = runPassed(res);
      let detail = formatRunDetail(res);
      let summary = formatRunSummary(res);
      let exitCode = res.exit_code;
      let recovery: CoverageRecovery | null = null;

      if (!passed && !cancelled && (options.recover ?? true)) {
        // Exactly one recovery, and only for a cause GitPulse can both name
        // and act on. It cannot recurse: `planCoverageRecovery` refuses a
        // command that already carries what it would add.
        const plan = planCoverageRecovery(tokenized.argv, detail, {
          repoPath,
          goModules: report?.go_modules,
          goModulesPartial: report?.go_modules_partial,
        });
        if (plan) {
          scriptStatuses[key] = { label, running: true, detail: plan.note, runId };
          const outcome = await runRecoverySteps(plan, repoPath, guard);
          if (outcome === null) return false;
          if (outcome.cancelled) {
            cancelled = true;
            detail = `${detail}\n\nAutomatic retry (${outcome.failedCommand}) was stopped:\n${outcome.detail}`;
            summary = outcome.summary;
          } else if (outcome.passed) {
            passed = true;
            recovery = plan;
            detail = outcome.detail;
            summary = outcome.summary;
            exitCode = outcome.exitCode;
          } else {
            // Both attempts are kept. The retry's output is the evidence that
            // narrowing the run was not the whole story, and dropping it
            // would leave the user debugging a command they never saw run.
            detail = `${detail}\n\nAutomatic retry (${outcome.failedCommand}) also failed:\n${outcome.detail}`;
          }
        }
      }

      scriptStatuses[key] = {
        label,
        running: false,
        status: cancelled ? "cancelled" : passed ? "passed" : "failed",
        detail,
        summary,
        runId,
        ...(recovery
          ? { recovery: { note: recovery.note, limitation: recovery.limitation } }
          : {}),
      };

      if (cancelled) {
        stoppingRun = false;
      } else if (!passed) {
        diagnostics.error("coverage", failureLogEntry(command, exitCode, detail));
      }
    } catch (err: unknown) {
      if (!guard.isLive()) return false;
      const detail = reportPanelError("coverage", err);
      scriptStatuses[key] = {
        label,
        running: false,
        status: "failed",
        detail,
        runId,
      };
    } finally {
      // Every early return above is a superseded run leaving its row
      // `running`, which used to disable every run control until the
      // repository was switched. Settle it while the row is still ours.
      const row = scriptStatuses[key];
      if (row?.runId === runId && row.running) {
        scriptStatuses[key] = {
          label,
          running: false,
          status: "cancelled",
          summary: "Another coverage action took over; this run's outcome was not recorded.",
          runId,
        };
      }
      if (!anyRunActive) stoppingRun = false;
    }

    if (!cancelled && (options.rescan ?? true) && guard.isLive()) rescan();
    return passed;
  }

  /**
   * Did the family actually gain a coverage report?
   *
   * `null` means the question could not be answered — cancelled, no repo, or
   * the rescan itself failed — and callers must not read that as either
   * answer.
   */
  async function familyGainedCoverage(
    family: string,
    guard: AsyncGuard,
  ): Promise<boolean | null> {
    const fresh = await rescanAwaited();
    if (!guard.isLive() || !fresh) return null;
    return fresh.families.some((row) => row?.family === family && row.found === true);
  }

  /**
   * Downgrades a command the runner recorded as `passed` to `no_data`.
   *
   * Only ever narrows: a command that failed keeps its failure, and a status
   * the user has since replaced is left alone.
   */
  function markProducedNoCoverage(key: string, family: string) {
    const prev = scriptStatuses[key];
    if (!prev || prev.status !== "passed") return;
    const note = `Exited 0, but rescanning found no ${family} coverage report.`;
    const tail = prev.detail?.trim();
    scriptStatuses[key] = {
      ...prev,
      status: "no_data",
      detail: tail ? `${note}\n${tail}` : note,
      // The row must say this too: the previous summary was the command's own
      // cheerful last line, which is exactly the impression being corrected.
      summary: note,
    };
  }

  /**
   * Setup then generate for one language. Rust workspace and Go module
   * commands are cumulative and all must pass; other ecosystems expose
   * alternative runners, so stop at the first success instead of overwriting
   * artifacts by running every alternative sequentially.
   *
   * Success is measured by *coverage appearing*, not by exit status. Those are
   * not the same question, and treating them as one is how a repository ends
   * up with a green checkmark and no coverage: `go test ./...` over packages
   * with no test files exits 0 and writes a coverprofile containing no
   * records, and a pytest run whose collection is aborted can do the same.
   * Whenever a generate command exits 0, the family is rescanned and the run
   * is only reported as passed if a report actually materialized — otherwise
   * it is recorded as `no_data`, and for an ecosystem with alternative runners
   * the next alternative is tried rather than the pipeline stopping on a
   * success that produced nothing.
   */
  async function runCoveragePipeline(
    pipeline: MissingCoveragePipeline,
    options: { rescan?: boolean; guard?: AsyncGuard } = {},
  ): Promise<boolean> {
    const guard = options.guard ?? beginOps();
    const setup = pipeline.steps.filter((step) => step.kind === "setup");
    const generate = pipeline.steps.filter((step) => step.kind === "generate");
    for (const step of setup) {
      if (!guard.isLive() || opsAbort?.signal.aborted) return false;
      const passed = await runCoverageScript(step.family, step.command, {
        rescan: false,
        guard,
        kind: step.kind,
        durationHint: pipeline.durationHint,
      });
      if (!passed) return false;
    }

    if (generate.length === 0) {
      // Nothing to generate: the pipeline was setup-only, and there is no
      // outcome to verify.
      if ((options.rescan ?? true) && guard.isLive() && !opsAbort?.signal.aborted) rescan();
      return true;
    }

    let ranClean = false;
    for (const step of generate) {
      if (!guard.isLive() || opsAbort?.signal.aborted) return false;
      const key = scriptKey(step.family, step.command);
      const passed = await runCoverageScript(step.family, step.command, {
        rescan: false,
        guard,
        kind: step.kind,
        durationHint: pipeline.durationHint,
      });
      if (!passed) {
        if (opsAbort?.signal.aborted) return false;
        // Cumulative sets need every module; alternative runners get to fall
        // through to the next candidate unless the user stopped the run.
        if (opsAbort?.signal.aborted || pipeline.mode === "all") return false;
        continue;
      }
      ranClean = true;
      if (pipeline.mode === "first_success") {
        // One alternative exited 0. Ask whether that produced anything before
        // declaring the language done.
        const produced = await familyGainedCoverage(step.family, guard);
        if (produced === null) return false;
        if (produced) return true;
        markProducedNoCoverage(key, step.family);
      }
    }

    if (!ranClean) return false;

    if (pipeline.mode === "all") {
      // Cumulative: every module ran, so verify once at the end and attribute
      // an empty result to the whole set rather than to one arbitrary command.
      const produced = await familyGainedCoverage(pipeline.family, guard);
      if (produced === null) return false;
      if (produced) return true;
      for (const step of generate) {
        markProducedNoCoverage(scriptKey(step.family, step.command), step.family);
      }
      return false;
    }

    // Every alternative either failed or produced nothing; the rescan above
    // already refreshed the panel.
    return false;
  }

  async function runCoverageFamily(familyName: string) {
    if (runningMissing || runningAll || anyScriptRunning || issueSubmitting) return;
    const pipeline = familyViews.find((view) => view.family === familyName)?.pipeline ?? null;
    if (!pipeline) return;
    runningMissing = true;
    const guard = beginOps();
    try {
      activeFamily = pipeline.family;
      await runCoveragePipeline(pipeline, { rescan: false, guard });
    } finally {
      runningMissing = false;
      activeFamily = null;
      stoppingRun = false;
      // Pass or fail. A failed `go test` still writes an empty coverprofile
      // and a failed setup step can still install a tool; the pipeline's
      // early returns used to skip the rescan, so the panel went on showing
      // the tree as it was before the command ran.
      if (guard.isLive() && !opsAbort?.signal.aborted) rescan();
    }
  }

  async function runMissingCoverage() {
    if (
      runningMissing ||
      runningAll ||
      anyScriptRunning ||
      issueSubmitting ||
      missingPipelines.length === 0
    ) return;
    runningMissing = true;
    const batchGuard = beginOps();
    const batch = missingPipelines;
    try {
      for (const pipeline of batch) {
        if (!batchGuard.isLive() || opsAbort?.signal.aborted) return;
        // One language's failure must not skip the others (JS must still run
        // if Rust's llvm-cov install fails).
        activeFamily = pipeline.family;
        await runCoveragePipeline(pipeline, { rescan: false, guard: batchGuard });
      }
    } finally {
      runningMissing = false;
      activeFamily = null;
      stoppingRun = false;
      if (batchGuard.isLive() && !opsAbort?.signal.aborted) rescan();
    }
  }

  $effect(() => {
    return () => {
      scanInflight?.cancel();
      generationInflight?.cancel();
      opsAbort?.abort();
      opsAbort = null;
      opsInflight?.cancel();
      reportFlash.dispose();
      aiFlash.dispose();
      liveOutputFlash.dispose();
      if (copiedScriptTimer !== null) window.clearTimeout(copiedScriptTimer);
      if (copiedAllTimer !== null) window.clearTimeout(copiedAllTimer);
      scanErrorFlash.dispose();
      if (copiedStepTimer !== null) window.clearTimeout(copiedStepTimer);
    };
  });

  // Keyed on the selection by value: a status-poll or stats-drain publish
  // re-running this would clobber the locally selected coverage file.
  const storeSelection = $derived($repoStore.selectedFilePath);
  $effect(() => {
    const selected = storeSelection;
    if (selected) {
      untrack(() => { selectedPath = selected; });
    }
  });

  /**
   * Repositories this session has already auto-started coverage for.
   *
   * The trigger fires at most once per repository per session, and is marked
   * before the run rather than after. Every coverage command rescans when it
   * finishes, so a trigger keyed on the scan result alone would start the
   * suites again from inside its own completion — and a trigger marked only
   * on success would restart them after every failure.
   */
  const autoRunAttempted = new Set<string>();

  /**
   * Starts generation without being asked, when the user has opted in.
   *
   * Off by default: this runs the repository's own test suites and writes
   * coverage artifacts into the working tree.
   */
  function maybeAutoRunCoverage(repo: string, guard: AsyncGuard) {
    if (!$interfaceStore.autoRunCoverage) return;
    if (autoRunAttempted.has(repo)) return;
    // A scan that landed after the user moved on must not start suites in a
    // repository they are no longer looking at.
    if (!guard.isLive() || $repoStore.currentPath !== repo) return;
    if (missingPipelines.length === 0) return;
    autoRunAttempted.add(repo);
    void runMissingCoverage();
  }

  // Repo-scoped scan lifecycle: depend on the repository key, not every store
  // emission. An early return after effect cleanup would lose the subscription
  // on selection/poll updates. Initialization reads must not add dependencies.
  $effect(() => {
    const repo = $currentRepoPath;
    return untrack(() => {
      clearFileFilters();
      fileSort = "missed";
      selectedScope = false;
      lastScanAt = null;
      if (!repo) {
        scanInflight?.cancel();
        report = null;
        baselineReport = null;
        selectedPath = null;
        scanError = null;
        isScanning = false;
        resetManvi();
        return;
      }
      // Seed from the persisted per-repo selection instead of null. This effect
      // runs after the store-sync effect on mount, so an unconditional wipe here
      // would discard the selection that effect just restored and make the sync
      // dead code; scan() still validates membership (case-insensitively) when
      // the report lands.
      selectedPath = storeSelection;
      fileError = null;
      contentError = null;
      sourceLines = [];
      hitMap = new Map();
      fileLoaded = false;
      linesTruncated = false;
      scanTruncated = false;
      fileIsStale = false;
      showStaleOverlay = false;
      // Hydrate last-known data synchronously so a revisit renders instantly;
      // the scan below then refreshes in place behind the visible content.
      report = reportCache.get(repo) ?? null;
      baselineReport = baselineCache.get(repo) ?? null;
      resetManvi();
      // Seed from what the metric already holds so the subscription's immediate
      // first delivery is a no-op rather than a second scan racing the first.
      appliedMeasurementAt = coverageMetric.snapshot(repo).measuredAt;
      lastScanAt = appliedMeasurementAt;
      const guard = beginScan();
      void scan(repo, guard).then((fresh) => {
        if (fresh) maybeAutoRunCoverage(repo, guard);
      });
      // Coverage now tracks the repository: a test run in the user's own
      // terminal writes a new lcov, the watcher fires, and the shared metric
      // revalidates. Without this the panel would keep showing the report from
      // whenever it was opened.
      const unsubscribe = coverageMetric.subscribe(repo, (snap) => {
        if (snap.state === "ready" && snap.value) {
          adoptExternalMeasurement(repo, snap.value, snap.measuredAt);
        } else if (snap.state === "failed" && !isScanning) {
          scanError = snap.error;
        }
      });
      return () => {
        unsubscribe();
        if (scanInflight === guard) {
          guard.cancel();
        }
      };
    });
  });

  // Keep a pending detail load alive across unrelated store publications.
  // Only its repository, selected path or measurement version owns cleanup.
  const coverageDetailKey = $derived(`${$currentRepoPath ?? "\u0000"}\u0000${selectedPath ?? "\u0000"}\u0000${reportVersion}`);
  $effect(() => {
    void coverageDetailKey;
    return untrack(() => {
      const repo = $currentRepoPath;
      const path = selectedPath;
      if (!repo || !path) {
        // The load this replaces was cancelled, and a cancelled load never
        // reaches its own `finally`. Without this the pane said "Loading …"
        // forever after a scan with no files cleared the selection mid-load.
        isLoadingFile = false;
        sourceLines = [];
        hitMap = new Map();
        contentError = null;
        fileLoaded = false;
        linesTruncated = false;
        scanTruncated = false;
        fileIsStale = false;
        showStaleOverlay = false;
        return;
      }
      let cancelled = false;
      isLoadingFile = true;
      sourceLines = [];
      hitMap = new Map();
      sourceScrollTop = 0;
      activeMissed = null;
      fileError = null;
      contentError = null;
      fileLoaded = false;
      linesTruncated = false;
      scanTruncated = false;
      fileIsStale = false;
      showStaleOverlay = false;
      void (async () => {
        try {
          const [detail, contentOutcome] = await Promise.all([
            fetchFileCoverage(repo, path),
            invoke<string>("cmd_get_file_content", {
              repoPath: repo,
              filePath: path,
              commitId: null,
            }).then(
              (content) => ({ ok: true as const, content }),
              (err: unknown) => {
                const reason = formatError(err);
                // coverage.py emits SF:__main__.py for `python -m` runs; that
                // path is often neither on disk nor in the index. The empty
                // state already says so — a diagnostics warning is noise.
                if (isMissingFileError(reason)) {
                  return { ok: false as const, reason };
                }
                return { ok: false as const, reason: reportPanelError("coverage", err) };
              }
            ),
          ]);
          if (cancelled) return;
          hitMap = buildHitMap(detail.lines);
          linesTruncated = detail.lines_truncated;
          // The backend flags a capped scan explicitly so absence here reads as
          // "unknown", not "uncovered"; surfacing it keeps that contract.
          scanTruncated = detail.truncated;
          fileIsStale = detail.stale === true;
          let lines: string[] = [];
          if (contentOutcome.ok) {
            fileLoaded = true;
            if (contentOutcome.content.length > 0) {
              lines = contentOutcome.content.split("\n").map((l) => l.replace(/\r$/, ""));
              // content ending in "\n" yields one phantom trailing "" from split
              if (contentOutcome.content.endsWith("\n")) lines.pop();
            }
          } else {
            contentError = contentOutcome.reason;
          }
          sourceLines = lines;
        } catch (err: unknown) {
          if (!cancelled) {
            fileError = reportPanelError("coverage", err);
            sourceLines = [];
            hitMap = new Map();
            contentError = null;
            fileLoaded = false;
            linesTruncated = false;
            scanTruncated = false;
            fileIsStale = false;
            showStaleOverlay = false;
          }
        } finally {
          if (!cancelled) isLoadingFile = false;
        }
      })();
      return () => {
        cancelled = true;
      };
    });
  });

  function selectFile(path: string) {
    selectedPath = path;
    repoStore.selectFilePath(path);
  }

  // Every error headline is "Couldn't <verb> <object>." from describeFailure;
  // the backend text rides along as the reason, never as the headline.
  const scanFailure = $derived<FailureCopy | null>(
    scanError === null ? null : describeFailure({ verb: report ? "rescan" : "scan", object: "coverage" }, scanError),
  );
  const issueFailure = $derived<FailureCopy | null>(
    issueError === null ? null : describeFailure({ verb: "create", object: "the issue" }, issueError),
  );
  const aiFailure = $derived<FailureCopy | null>(
    aiError === null ? null : describeFailure({ verb: "analyze", object: "coverage" }, aiError),
  );
  const fileFailure = $derived<FailureCopy | null>(
    fileError === null ? null : describeFailure({ verb: "read", object: "line coverage" }, fileError),
  );
  const prevBlockTip = $derived(`Previous missed block (${shortcutTextLabel("⌥↑", $hostPlatform.os)})`);
  const nextBlockTip = $derived(`Next missed block (${shortcutTextLabel("⌥↓", $hostPlatform.os)})`);
</script>

<!-- The individual generate commands for one family, offered as chips.
     Rendered identically by the header strip and the empty-state sidebar;
     it existed as two copies that had already drifted apart in their
     disabled condition. `view.commands` is empty unless the toolchain is
     ready, so a chip can never stand in for a pipeline whose first step
     installs the tool the command needs. -->
{#snippet commandChips(view: CoverageFamilyView)}
  {#each view.commands as cmd (`${view.family}:${cmd}`)}
    <button
      type="button"
      class="gp-btn min-w-0 max-w-full truncate font-mono"
      data-size="sm"
      title="Run with Manvi: {cmd}"
      disabled={runControlsDisabled}
      onclick={() => void runCoverageScript(view.family, cmd, { durationHint: view.durationHint })}
    >{cmd}</button>
  {/each}
{/snippet}


<svelte:window onkeydown={coverageKey} />
<div role="region" aria-label="Test coverage" bind:this={coverageRoot} class="flex-1 min-h-0 min-w-0 flex flex-col bg-background h-full text-xs overflow-hidden">
  <!-- One header, not three bands. The measurement, the word that qualifies it
       and the facts about the scan belong to the same statement, and splitting
       them across stacked full-width strips cost ~100px above the data while
       leaving "Partial coverage" sitting alone with no cause beside it. -->
  <div data-coverage-header class="shrink-0 font-sans">
  <PageHeader
    title="Coverage"
    description={`Last scanned: ${lastScanAt === null ? "not yet" : new Date(lastScanAt).toLocaleString()}`}
  >
    {#snippet meta()}
      {#if report && report.overall.lines_found > 0}
        <div class="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 shrink-0">
          <div class="flex items-baseline gap-1.5 shrink-0">
            <span
              class="text-sm font-semibold tabular-nums"
              style="color: {coverageBarColor(report.overall.percentage, overallColorThresholds)}"
            >{formatCoveragePercent(report.overall.percentage)}</span>
            <span class="text-textMuted tabular-nums">
              {report.overall.lines_hit.toLocaleString()} / {report.overall.lines_found.toLocaleString()} lines
            </span>
          </div>
          {#if (report.overall.branches_found ?? 0) > 0}
            {@const overallBranches = metricCounts(report.overall, "branches")}
            <div data-coverage-overall-branches class="flex items-baseline gap-1.5 shrink-0" title="{overallBranches.hit.toLocaleString()} of {overallBranches.found.toLocaleString()} branches hit">
              <span
                class="text-xs font-semibold tabular-nums"
                style="color: {coverageBarColor(overallBranches.percentage ?? 0)}"
              >{formatCoveragePercent(overallBranches.percentage ?? 0)}</span>
              <span class="text-textMuted tabular-nums">
                {overallBranches.hit.toLocaleString()} / {overallBranches.found.toLocaleString()} branches
              </span>
            </div>
          {/if}
          {#if (report.overall.functions_found ?? 0) > 0}
            {@const overallFunctions = metricCounts(report.overall, "functions")}
            <div data-coverage-overall-functions class="flex items-baseline gap-1.5 shrink-0" title="{overallFunctions.hit.toLocaleString()} of {overallFunctions.found.toLocaleString()} functions hit">
              <span
                class="text-xs font-semibold tabular-nums"
                style="color: {coverageBarColor(overallFunctions.percentage ?? 0)}"
              >{formatCoveragePercent(overallFunctions.percentage ?? 0)}</span>
              <span class="text-textMuted tabular-nums">
                {overallFunctions.hit.toLocaleString()} / {overallFunctions.found.toLocaleString()} functions
              </span>
            </div>
          {/if}
        </div>
      {:else if report}
        <!-- No artifact contributed a line record. Painting a red 0.0% here
             states a measurement the scan never made — the same badge a repo
             with real, fully uncovered code would get. -->
        <span class="text-textMuted" title="No parsable coverage artifact contributed line records">
          No coverage data
        </span>
      {/if}

      {#if coverageDelta?.hasAnyChange}
        {@const pctDelta = coverageDelta.overall.percentageDelta}
        {@const hitDelta = coverageDelta.overall.linesHitDelta}
        <div class="flex items-center gap-1.5 shrink-0" data-coverage-delta>
          <span
            class="gp-chip tabular-nums"
            data-tone={pctDelta > 0 || (pctDelta === 0 && hitDelta > 0) ? "ok" : pctDelta < 0 || hitDelta < 0 ? "danger" : "neutral"}
            data-kind="label"
            title={`Before: ${formatCoveragePercent(coverageDelta.overall.previousPercentage)} → After: ${formatCoveragePercent(coverageDelta.overall.currentPercentage)} (${formatLinesDelta(hitDelta)})`}
          >
            {#if pctDelta !== 0}{formatPercentDelta(pctDelta)}{/if}{#if pctDelta !== 0 && hitDelta !== 0} · {/if}{#if hitDelta !== 0}{formatLinesDelta(hitDelta)}{/if}{#if pctDelta === 0 && hitDelta === 0}{coverageDelta.changedFileCount} {coverageDelta.changedFileCount === 1 ? "file" : "files"} changed{/if}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            aria-label="Clear baseline for coverage"
            title="Clear before-and-after coverage baseline"
            onclick={clearBaseline}
          >Clear baseline</button>
        </div>
      {/if}

      {#if activeDiffCoverage}
        {@const diffBaseline = activeDiffCoverage.mode === "branch" && activeDiffCoverage.base_ref ? `vs ${activeDiffCoverage.base_ref}` : "working tree"}
        <div
          class="flex items-baseline gap-1.5 shrink-0 pl-2"
          data-testid="coverage-diff-metric"
          title={activeDiffCoverage.totals.lines_found > 0
            ? `Diff coverage (${diffBaseline}): ${activeDiffCoverage.totals.lines_hit} of ${activeDiffCoverage.totals.lines_found} executable changed lines across ${activeDiffCoverage.files.length} files${activeDiffCoverage.uninstrumented_files.length > 0 ? ` · ${activeDiffCoverage.uninstrumented_files.length} uninstrumented` : ""}`
            : activeDiffCoverage.files.length > 0
              ? `${activeDiffCoverage.total_changed_lines} changed lines across ${activeDiffCoverage.files.length} files (unmeasured)`
              : `No changed files (${diffBaseline})`}
        >
          <span class="text-micro text-textMuted shrink-0">Diff ({diffBaseline}):</span>
          {#if isLoadingBranch && coverageScope === "branch"}
            <span class="text-micro text-textMuted">Scanning…</span>
          {:else if activeDiffCoverage.totals.lines_found > 0}
            <span
              class="text-xs font-semibold tabular-nums"
              style="color: {coverageBarColor(activeDiffCoverage.totals.percentage)}"
            >{formatCoveragePercent(activeDiffCoverage.totals.percentage)}</span>
            <span class="text-micro text-textMuted tabular-nums">
              {activeDiffCoverage.totals.lines_hit.toLocaleString()}/{activeDiffCoverage.totals.lines_found.toLocaleString()}
            </span>
          {:else if activeDiffCoverage.files.length > 0}
            <span class="text-micro font-medium text-warn">
              Unmeasured ({activeDiffCoverage.uninstrumented_files.length || activeDiffCoverage.files.length})
            </span>
          {:else}
            <span class="text-micro text-textMuted">Clean</span>
          {/if}
        </div>
      {/if}

      <!-- The status chip opens the Scan Diagnostics drawer so every artifact
           timestamp, drop count, skip reason and stale file is one click away. -->
      <button
        type="button"
        data-coverage-status-chip
        class="gp-chip shrink-0 {report ? 'cursor-pointer hover:brightness-110 transition-colors' : ''}"
        data-tone={scanStatusPartial ? "warn" : "neutral"}
        data-kind="label"
        aria-expanded={report ? diagnosticsOpen : undefined}
        aria-controls={report ? "coverage-diagnostics-drawer" : undefined}
        disabled={!report}
        title={report ? `${scanStatusTitle}\nClick to ${diagnosticsOpen ? "hide" : "inspect"} scan diagnostics.` : scanStatusTitle}
        onclick={() => { if (report) diagnosticsOpen = !diagnosticsOpen; }}
      >
        {#if scanStatusPartial}<TriangleAlert size={11} class="shrink-0" />{/if}
        <span>{coverageScanStatus(report, isScanning, scanError !== null, coverageExclusions.length > 0)}</span>
        {#if report}
          {#if diagnosticsOpen}
            <ChevronUp size={11} class="shrink-0" />
          {:else}
            <ChevronDown size={11} class="shrink-0" />
          {/if}
        {/if}
      </button>
      {#if scanReasons.length > 0}
        <span class="text-meta text-warn truncate min-w-0" title={scanStatusTitle}>{scanReasons[0]}{scanReasons.length > 1 ? ` · +${scanReasons.length - 1} more` : ""}</span>
      {/if}
      {#if reportAge}
        <span
          data-coverage-report-age
          class="text-meta text-faint shrink-0"
          title={reportAge.title}
        >{reportAge.label}</span>
      {/if}
      {#if scanError}<button type="button" class="gp-btn shrink-0" data-size="sm" disabled={isScanning} onclick={rescan}>Try again</button>{/if}
    {/snippet}
    {#snippet actions()}
      <button
        type="button"
        class="gp-icon-btn" data-size="sm"
        class:text-ok={reportCopied}
        title={reportCopied ? "Coverage report copied" : "Copy coverage report"}
        aria-label={reportCopied ? "Coverage report copied" : "Copy coverage report"}
        onclick={() => void copyCoverageReport()}
        disabled={!report || !$repoStore.currentPath}
      >
        {#if reportCopied}
          <Check size={13} />
        {:else}
          <Clipboard size={13} />
        {/if}
      </button>
      <button
        type="button"
        class="gp-icon-btn" data-size="sm"
        class:text-accent={aiOpen}
        title="Manvi: analyze coverage with the selected model"
        aria-label="Manvi: analyze coverage with the selected model"
        onclick={() => (aiOpen = !aiOpen)}
        disabled={!report}
      >
        <Sparkles size={13} />
      </button>
      <button
        type="button"
        class="gp-icon-btn" data-size="sm"
        title="Create a guarded GitHub issue from this coverage snapshot"
        aria-label="Create a guarded GitHub issue from this coverage snapshot"
        onclick={() => void reportCoverageIssue()}
        disabled={!report || issueSubmitting || isScanning || generating || runningAll || runningMissing || anyScriptRunning}
      >
        {#if issueSubmitting}
          <LoaderCircle size={13} class="animate-spin" />
        {:else}
          <Bug size={13} />
        {/if}
      </button>
      {#if anyRunActive}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          data-coverage-stop
          title="Stop the active coverage command"
          onclick={stopActiveRun}
          disabled={stoppingRun}
        >
          {#if stoppingRun}
            <LoaderCircle size={11} class="animate-spin" />
            Stopping…
          {:else}
            <Square size={10} />
            Stop
          {/if}
          <span class="tabular-nums text-micro opacity-80">{formatElapsed(elapsedSecs)}</span>
        </button>
      {/if}
      {#if missingPipelines.length > 0}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          title="Generate each missing language with Manvi. Rust needs cargo-llvm-cov; a full run can take several minutes."
          onclick={() => void runMissingCoverage()}
          disabled={runControlsDisabled}
        >
          <Play size={11} />
          Run with Manvi
        </button>
      {/if}
      <!-- The caveat that used to run along the status band lives on the
           control it qualifies. "rescanning does not rerun tests" is only ever
           read by someone about to press this button. -->
      <button
        type="button"
        class="gp-icon-btn" data-size="sm"
        aria-label="Rescan coverage artifacts"
        title="Rescan coverage artifacts — re-reads the reports already on disk; it does not rerun tests"
        onclick={rescan}
        disabled={isScanning}
      >
        <RefreshCw size={13} class={isScanning ? "animate-spin" : ""} />
      </button>
      <InsightsToolsMenu />
    {/snippet}
  </PageHeader>
  </div>

  {#if diagnosticsOpen && report}
    <CoverageDiagnosticsDrawer
      {report}
      {scanReasons}
      {scanError}
      {selectedPath}
      onSelectFile={selectFile}
      onClose={() => (diagnosticsOpen = false)}
    />
  {/if}

  {#if report && scanError}
    <div class="px-4 py-1.5 font-sans shrink-0">
      <div class="gp-notice" data-tone="danger" role="alert">
        <TriangleAlert size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1 truncate" title={scanError}>
          <span class="font-medium">{scanFailure?.headline}</span>
          {#if scanFailure?.detail}<span class="text-textMuted"> {scanFailure.detail}</span>{/if}
          <span class="text-textMuted"> Showing previous results.</span>
        </div>
        <button
          type="button"
          onclick={() => void copyScanError()}
          class="gp-btn shrink-0"
          data-size="sm"
          title="Copy scan error"
        >
          {#if scanErrorCopied}
            <Check size={10} class="text-ok" />
            <span>Copied</span>
          {:else}
            <Clipboard size={10} />
            <span>Copy error</span>
          {/if}
        </button>
      </div>
    </div>
  {/if}

  {#if issueNotice || issueError}
    <div class="px-4 py-1.5 font-sans shrink-0">
      {#if issueError}
        <div class="gp-notice" data-tone="danger" role="alert">
          <TriangleAlert size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
          <div class="min-w-0 flex-1 truncate" title={issueError}>
            <span class="font-medium">{issueFailure?.headline}</span>
            {#if issueFailure?.detail}<span class="text-textMuted"> {issueFailure.detail}</span>{/if}
          </div>
        </div>
      {:else}
        <div class="gp-notice" data-tone="ok" role="status">
          <Check size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
          <div class="min-w-0 flex-1 truncate">{issueNotice}</div>
          {#if issueUrl}
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void openCoverageIssue()}>
              Open issue
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  <!-- Only the families that still need something. A row per family saying
       "report found" repeated, at full width, what the language bars below
       already say with numbers attached; in the everything-found case the
       whole strip carried no information and cost a band. The count moved
       into `unfoundViews`'s trailing summary, which keeps the found families
       and their expected paths one hover away. -->
  {#if report && (stripFamilies.length > 0 || report.truncated || Object.keys(scriptStatuses).length > 0 || anyRunActive || liveOutput.length > 0)}
    <div data-coverage-family-strip class="font-sans shrink-0">
      <!-- Wraps; it does not scroll. With `overflow-x-auto` a long reason on
           one family (Python's "No Python tests found …") pushed every family
           after it past the right edge, behind a scrollbar macOS hides, so the
           Rust row and its Run button were simply not on screen. -->
      {#if stripFamilies.length > 0 || report.truncated}
      <div class="px-4 py-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 min-w-0">
        {#each stripFamilies as view (view.family)}
          {@const skippedArtifacts = report.artifacts.filter((artifact) => artifact.skipped && artifact.family === view.family)}
          <div data-coverage-family={view.family} class="flex flex-wrap items-center gap-x-1.5 gap-y-1 min-w-0 max-w-full" title="{view.status.expected_formats.join(', ')} · {view.status.expected_paths.join(', ')}">
            <span class="w-2 h-2 rounded-full shrink-0" style="background-color: {view.status.color_hex}"></span>
            <span class="text-textPrimary/80 shrink-0">{view.status.languages.join(", ") || view.label}</span>
            <span class="text-faint shrink-0">{skippedArtifacts.length > 0 ? "artifact skipped" : "no report"}</span>
            {#if skippedArtifacts.length > 0}
              <span
                class="text-warn truncate min-w-0 max-w-[32rem]"
                data-width-cap="one truncating line of skipped artifact reason beside the family label"
                title={skippedArtifacts.map((artifact) => `${artifact.path}: ${artifact.skip_reason ?? "skipped"}`).join("\n")}
              >
                {skippedArtifacts[0].path}{skippedArtifacts[0].skip_reason ? `: ${skippedArtifacts[0].skip_reason}` : ""}{skippedArtifacts.length > 1 ? ` (+${skippedArtifacts.length - 1} more)` : ""}
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="ghost"
                data-size="sm"
                onclick={() => (diagnosticsOpen = true)}
              >View diagnostics</button>
            {/if}
            {#if view.toolDetail}
              <span class="text-warn truncate min-w-0 max-w-[32rem]" data-width-cap="one truncating line of tool output beside the family label" title={view.toolDetail}>{view.toolDetail}</span>
            {/if}
            {#if view.pipeline}
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                title={view.durationHint || "Generate coverage artifacts with Manvi"}
                disabled={runControlsDisabled}
                onclick={() => void runCoverageFamily(view.family)}
              >Run {view.label} coverage</button>
            {/if}
            {@render commandChips(view)}
          </div>
        {/each}
        {#if foundViews.length > 0}
          <span
            class="shrink-0 text-faint"
            title={foundViews.map((view) => `${view.status.languages.join(", ")} (${view.family}): ${view.status.expected_paths.join(", ")}`).join("\n")}
          >{foundViews.length} {stripFamilies.length > 0 ? "other " : ""}{foundViews.length === 1 ? "report" : "reports"} found</span>
        {/if}
        {#if report.truncated}
          <!-- "scan capped" alone leaves the reader to assume the numbers on
               screen are the repository. Where the scanner published exact
               retained/observed counts, name them: the totals above are a
               sample of that size, not the whole tree. -->
          <span
            class="text-warn shrink-0 font-medium"
            title={cappedDetail || "Some coverage data was dropped to bound the scan"}
          >Scan capped{cappedDetail ? `: ${cappedDetail}` : ""}</span>
        {/if}
      </div>
      {/if}
      {#if Object.keys(scriptStatuses).length > 0 || anyRunActive || liveOutput.length > 0}
        <div class="px-4 pb-1.5 space-y-1 {stripFamilies.length === 0 && !report.truncated ? 'pt-1.5' : ''}">
          {#if anyStepRunning && !anyScriptRunning}
            <div class="flex items-center gap-2 text-micro min-w-0">
              <LoaderCircle size={10} class="animate-spin text-accent shrink-0" />
              <span class="text-textMuted shrink-0">running</span>
              <span class="tabular-nums text-faint shrink-0" data-coverage-elapsed>{formatElapsed(elapsedSecs)}</span>
              <span class="font-mono text-textPrimary/80 truncate min-w-0">Manvi coverage step</span>
              <button
                type="button"
                onclick={stopActiveRun}
                disabled={stoppingRun}
                class="gp-btn ml-auto shrink-0"
                data-variant="danger"
                data-size="sm"
                title="Stop the active coverage step"
              >
                <Square size={9} />
                <span>{stoppingRun ? "Stopping…" : "Stop"}</span>
              </button>
            </div>
          {/if}
          {#if Object.keys(scriptStatuses).length > 0}
            <div class="space-y-0.5 max-h-24 overflow-auto">
          {#if unsuccessfulScripts.length > 0}
            <div class="flex items-center justify-between gap-2 pb-0.5">
              <span class="gp-label">Unsuccessful coverage</span>
              <button
                type="button"
                onclick={() => void copyAllFailedScripts()}
                class="gp-btn shrink-0"
                data-variant="ghost"
                data-size="sm"
                title="Copy diagnostics for every coverage command that did not produce coverage"
              >
                {#if copiedAllFailed}
                  <Check size={10} class="text-ok" />
                  <span class="text-ok">Copied</span>
                {:else}
                  <Clipboard size={10} />
                  <span>Copy failure diagnostics{unsuccessfulScripts.length > 1 ? ` (${unsuccessfulScripts.length})` : ""}</span>
                {/if}
              </button>
            </div>
          {/if}
          {#each Object.entries(scriptStatuses) as [key, status] (key)}
            <div class="flex items-center gap-2 text-micro min-w-0">
              {#if status.running}
                <LoaderCircle size={10} class="animate-spin text-accent shrink-0" />
                <span class="text-textMuted shrink-0">running</span>
                <span class="tabular-nums text-faint shrink-0" data-coverage-elapsed>{formatElapsed(elapsedSecs)}</span>
              {:else if status.status === "passed" && status.recovery}
                <!-- Passed only after an automatic retry that dropped files
                     from measurement. Deliberately not the green checkmark:
                     the coverage behind it covers fewer files than the
                     command was asked to measure. -->
                <Check size={10} class="text-warn shrink-0" />
                <span class="text-warn/90 shrink-0 whitespace-nowrap">passed (recovered)</span>
              {:else if status.status === "passed"}
                <Check size={10} class="text-ok shrink-0" />
                <span class="text-ok/90 shrink-0">passed</span>
              {:else if status.status === "no_data"}
                <!-- Ran cleanly and produced nothing. Deliberately not a
                     checkmark: the command succeeded, the generation did not. -->
                <X size={10} class="text-warn shrink-0" />
                <span class="text-warn/90 shrink-0 whitespace-nowrap">no coverage produced</span>
              {:else if status.status === "cancelled"}
                <X size={10} class="text-textMuted shrink-0" />
                <span class="text-textMuted shrink-0 whitespace-nowrap">{status.detail ? "stopped" : "not recorded"}</span>
              {:else}
                <X size={10} class="text-danger shrink-0" />
                <span class="text-danger/90 shrink-0">failed</span>
              {/if}
              <span class="font-mono text-textPrimary/80 truncate min-w-0 max-w-[45%] shrink-0" title={status.label}>{status.label}</span>
              {#if status.recovery}
                <span class="text-warn/80 truncate" title={status.recovery.note}
                  >{status.recovery.note}</span
                >
              {:else if status.summary || briefDetail(status.detail)}
                <!-- The summary is the line that names the cause; the hover
                     says what kind of failure that is, from the same
                     classifier the copied diagnostics use. -->
                <span
                  data-coverage-run-summary
                  class="text-faint truncate"
                  title={(status.status === "failed" ? coverageFailureHint(status.label, status.detail) : null) ?? status.summary ?? briefDetail(status.detail)}
                >{status.summary || briefDetail(status.detail)}</span>
              {/if}
              {#if status.running}
                <button
                  type="button"
                  onclick={stopActiveRun}
                  disabled={stoppingRun}
                  class="gp-btn ml-auto shrink-0"
                  data-variant="danger"
                  data-size="sm"
                  title="Stop {status.label}"
                >
                  <Square size={9} />
                  <span>{stoppingRun ? "Stopping…" : "Stop"}</span>
                </button>
              {:else if status.status === "failed" || status.status === "no_data" || (status.status === "cancelled" && status.detail)}
                <button
                  type="button"
                  onclick={() => void copyFailedScript(key, status)}
                  class="gp-icon-btn ml-auto shrink-0"
                  data-size="sm"
                  title="Copy diagnostics for {status.label}"
                  aria-label="Copy failure diagnostics for {status.label}"
                >
                  {#if copiedScriptKey === key}
                    <Check size={10} class="text-ok" />
                  {:else}
                    <Clipboard size={10} />
                  {/if}
                </button>
              {/if}
            </div>
          {/each}
            </div>
          {/if}
          {#if anyRunActive || liveOutput.length > 0}
            <div data-coverage-live-drawer class="rounded-lg border border-edge bg-surface/60">
              <div class="px-2.5 py-1 flex items-center gap-2 text-micro">
                <button
                  type="button"
                  class="flex items-center gap-1.5 text-textPrimary/80 hover:text-textPrimary min-w-0"
                  onclick={() => { liveOutputExpanded = !liveOutputExpanded; }}
                  aria-expanded={liveOutputExpanded}
                >
                  {#if liveOutputExpanded}
                    <ChevronDown size={11} class="shrink-0" />
                  {:else}
                    <ChevronRight size={11} class="shrink-0" />
                  {/if}
                  <Terminal size={11} class="shrink-0 text-textMuted" />
                  <span class="font-medium shrink-0">{anyRunActive ? "Live output" : "Last output"}</span>
                  {#if liveOutputLabel}
                    <span class="font-mono text-textMuted truncate">{liveOutputLabel}</span>
                  {/if}
                </button>
                {#if liveOutputTruncated}
                  <span class="text-faint shrink-0">(last 64 KiB)</span>
                {/if}
                {#if liveOutput.trim().length > 0}
                  <button
                    type="button"
                    onclick={() => void copyLiveOutput()}
                    class="gp-btn ml-auto shrink-0"
                    data-variant="ghost"
                    data-size="sm"
                    title="Copy captured live output"
                  >
                    {#if liveOutputCopied}
                      <Check size={10} class="text-ok" />
                      <span class="text-ok">Copied</span>
                    {:else}
                      <Clipboard size={10} />
                      <span>Copy log</span>
                    {/if}
                  </button>
                {/if}
              </div>
              {#if liveOutputExpanded}
                <pre
                  data-coverage-live-output
                  class="px-2.5 pb-2 pt-1.5 max-h-40 overflow-auto bg-base/40 font-mono text-micro text-textSecondary whitespace-pre-wrap break-words"
                >{liveOutput || (anyRunActive ? "Waiting for command output…" : "No output captured.")}</pre>
              {/if}
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  {#if report && report.languages.length > 0}
    <!-- The shared cue, not a fade class on the strip itself: a fade utility
         on the scroller painted its gradient across the whole bar. -->
    <div class="relative">
    <div bind:this={languageStrip} class="px-4 py-2 flex items-center gap-3 overflow-x-auto font-sans">
      <span class="gp-label shrink-0">By language</span>
      <!-- Fixed track width, not `min-w-36`. The bar length encodes the
           percentage, so a track that grows with the label made 98.2% Rust and
           80.2% Go paint near-identical fills: the one comparison this row
           exists to support was the one it could not be read for. -->
      {#each report.languages as lang (lang.language)}
        {@const langBranches = metricCounts(lang, "branches")}
        {@const langFunctions = metricCounts(lang, "functions")}
        {@const langTitle = [
          `${lang.language}: ${lang.lines_hit.toLocaleString()} of ${lang.lines_found.toLocaleString()} lines across ${lang.files} ${lang.files === 1 ? "file" : "files"}`,
          langBranches.found > 0 ? `${formatCoveragePercent(langBranches.percentage ?? 0)} branches (${langBranches.hit.toLocaleString()}/${langBranches.found.toLocaleString()})` : "",
          langFunctions.found > 0 ? `${formatCoveragePercent(langFunctions.percentage ?? 0)} functions (${langFunctions.hit.toLocaleString()}/${langFunctions.found.toLocaleString()})` : "",
        ].filter(Boolean).join(" · ")}
        <div class="shrink-0 w-44" title={langTitle}>
          <div class="flex items-center justify-between gap-2 mb-1">
            <span class="flex items-center gap-1.5 min-w-0">
              <span class="w-2 h-2 rounded-full shrink-0" style="background-color: {lang.color_hex}"></span>
              <span class="truncate text-textPrimary/80">{lang.language}</span>
              <span class="text-micro text-faint shrink-0">{lang.files}</span>
            </span>
            <span class="tabular-nums shrink-0" style="color: {colorForLanguage(lang.language, lang.percentage)}">{formatCoveragePercent(lang.percentage)}</span>
          </div>
          <div data-coverage-bar={lang.language} class="h-1.5 rounded-full bg-surfaceHover overflow-hidden">
            <div
              class="h-full rounded-full"
              style="width: {Math.min(100, Math.max(0, lang.percentage))}%; background-color: {colorForLanguage(lang.language, lang.percentage)};"
            ></div>
          </div>
          {#if langBranches.found > 0 || langFunctions.found > 0}
            <div class="mt-0.5 flex items-center gap-2 text-micro text-textMuted tabular-nums">
              {#if langBranches.found > 0}
                <span>Br {formatCoveragePercent(langBranches.percentage ?? 0)}</span>
              {/if}
              {#if langFunctions.found > 0}
                <span>Fn {formatCoveragePercent(langFunctions.percentage ?? 0)}</span>
              {/if}
            </div>
          {/if}
        </div>
      {/each}
      {#if regenerableFoundViews.length > 0}
        <div class="flex items-center gap-1.5 shrink-0 ml-auto">
          {#each regenerableFoundViews as view (view.family)}
            <button
              type="button"
              data-coverage-regenerate={view.family}
              class="gp-btn shrink-0"
              data-size="sm"
              title={view.durationHint || `Regenerate ${view.label} coverage with Manvi`}
              disabled={runControlsDisabled}
              onclick={() => void runCoverageFamily(view.family)}
            >
              {#if activeFamily === view.family}
                <LoaderCircle size={11} class="animate-spin" />
                Running…
              {:else}
                Regenerate {view.label}
              {/if}
            </button>
          {/each}
        </div>
      {/if}
    </div>
    <ScrollCue target={languageStrip} axis="x" />
    </div>
  {/if}

  {#if report && effectiveGateEvaluation && (effectiveGateEvaluation.families.length > 0 || effectiveGateEvaluation.overall_required !== null || effectiveGateEvaluation.notice)}
    <section
      data-coverage-gates
      aria-label="Coverage gates"
      class="px-4 py-2 bg-surface/40 font-sans shrink-0"
    >
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="flex items-center gap-1.5 text-left hover:text-textPrimary transition-colors"
          aria-expanded={gatesExpanded}
          onclick={() => (gatesExpanded = !gatesExpanded)}
        >
          {#if gatesExpanded}
            <ChevronDown size={12} class="text-textMuted shrink-0" />
          {:else}
            <ChevronRight size={12} class="text-textMuted shrink-0" />
          {/if}
          <span class="gp-label">Coverage gates</span>
        </button>
        <span
          class="gp-chip shrink-0"
          data-tone={effectiveGateEvaluation.passed ? "ok" : "danger"}
          data-kind="label"
        >
          {#if effectiveGateEvaluation.passed}
            <ShieldCheck size={11} class="shrink-0" />
            <span>Passing</span>
          {:else}
            <ShieldAlert size={11} class="shrink-0" />
            <span>
              {effectiveGateEvaluation.failing_family_count > 0
                ? `${effectiveGateEvaluation.failing_family_count} ${effectiveGateEvaluation.failing_family_count === 1 ? "gate" : "gates"} failing`
                : `${effectiveGateEvaluation.failing_file_count} ${effectiveGateEvaluation.failing_file_count === 1 ? "file" : "files"} below gate`}
            </span>
          {/if}
        </span>
        <span class="text-micro text-textMuted truncate" title={describeGateSource(effectiveGateEvaluation, $interfaceStore.coveragePassThreshold)}>
          Source: {describeGateSource(effectiveGateEvaluation, $interfaceStore.coveragePassThreshold)}
        </span>
        {#if effectiveGateEvaluation.failing_file_count > 0}
          <button
            type="button"
            data-coverage-show-failing
            class="gp-btn ml-auto shrink-0"
            data-variant={coverageFilter === "failing_gate" ? "primary" : "ghost"}
            data-size="sm"
            onclick={() => (coverageFilter === "failing_gate" ? (coverageFilter = "all") : showFailingFiles())}
          >
            {coverageFilter === "failing_gate"
              ? `Showing failing files (${effectiveGateEvaluation.failing_file_count})`
              : `Show failing files (${effectiveGateEvaluation.failing_file_count})`}
          </button>
        {/if}
      </div>

      {#if gatesExpanded}
        {#if effectiveGateEvaluation.notice}
          <div data-coverage-policy-notice class="gp-notice mt-2" data-tone="warn" role="status">
            <TriangleAlert size={12} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
            <span class="min-w-0 flex-1">{effectiveGateEvaluation.notice}</span>
          </div>
        {/if}

        {#if effectiveGateEvaluation.families.length > 0 || effectiveGateEvaluation.overall_required !== null}
          <div class="mt-2 flex flex-wrap items-center gap-2">
            {#if effectiveGateEvaluation.overall_required !== null && report.overall.lines_found > 0}
              <div
                data-coverage-gate="overall"
                class="px-2.5 py-1 rounded-md border border-border bg-surface flex items-center gap-2 text-meta"
              >
                <span class="font-medium text-textPrimary">Overall</span>
                <span
                  class="tabular-nums font-medium {effectiveGateEvaluation.overall_passed ? 'text-ok' : 'text-danger'}"
                >
                  {formatCoveragePercent(report.overall.percentage)} / {formatThresholdPercent(effectiveGateEvaluation.overall_required)}
                  {#if effectiveGateEvaluation.overall_delta !== null}
                    ({formatCoverageDelta(effectiveGateEvaluation.overall_delta)})
                  {/if}
                </span>
              </div>
            {/if}
            {#each effectiveGateEvaluation.families as gate (gate.family)}
              <div
                data-coverage-gate={gate.family}
                class="px-2.5 py-1 rounded-md border border-border bg-surface flex items-center gap-2 text-meta"
                title="{gate.label}: {gate.lines_hit.toLocaleString()} / {gate.lines_found.toLocaleString()} lines · rule from {gate.source}"
              >
                <span class="font-medium text-textPrimary">{gate.label}</span>
                <span class="tabular-nums font-medium {gate.passed ? 'text-ok' : 'text-danger'}">
                  {#if gate.measured}
                    {formatCoveragePercent(gate.actual)} / {formatThresholdPercent(gate.required)} ({formatCoverageDelta(gate.delta)})
                  {:else}
                    Unmeasured / {formatThresholdPercent(gate.required)}
                  {/if}
                </span>
                {#if gate.failing_files > 0}
                  <span class="text-micro text-textMuted">
                    {gate.failing_files} {gate.failing_files === 1 ? "file" : "files"}
                  </span>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      {/if}
    </section>
  {/if}

  <!-- Moved below the summary: this is the act-on-it bar, and it now sits
       against the file list it sends the agent into rather than pushing the
       measurement down the page. -->
  {#key $repoStore.currentPath}
    <CoverageAgentPrompt
      repoPath={$repoStore.currentPath}
      {report}
      exclusions={coverageExclusions}
      scanFailed={scanError !== null}
      {scanError}
      {unsuccessfulScripts}
      delta={coverageDelta}
      onRescan={rescan}
      onAgentLaunch={recordBaseline}
      scanning={isScanning || isLoadingBranch}
      bind:selectedScope
      diffCoverage={activeDiffCoverage}
      bind:diffScope={diffAgentScope}
      focus={selectedFile ? { file: selectedFile, blocks: missedBlocks, detailAvailable: !isLoadingFile && fileLoaded && !fileError, partial: linesTruncated || scanTruncated || report?.truncated === true } : undefined}
    />
  {/key}

  <div class="flex-1 flex min-h-0 min-w-0">
    <div class="gp-float-card w-72 max-w-[40%] min-w-40 shrink-0 flex flex-col p-1.5 min-h-0" data-coverage-file-card>
      {#if isScanning && !report}
        <div class="flex-1 flex items-center justify-center text-textMuted font-sans">Scanning coverage…</div>
      {:else if report && (sidebarFiles.length > 0 || (activeDiffCoverage && activeDiffCoverage.files.length > 0))}
        <!-- The app's own field and select chrome (`gp-field` / `gp-select`),
             which ~20 other panels already wear. These four controls were the
             only square-cornered system widgets in the window, which is most
             of why this pane read as unfinished next to the rest. -->
        <div class="p-1 space-y-1.5 font-sans shrink-0">
          <div class="gp-segmented w-full" role="group" aria-label="Coverage scope" data-testid="coverage-scope-switcher">
            <button
              type="button"
              class="gp-seg-btn flex-1 justify-center"
              aria-pressed={coverageScope === "all"}
              data-active={coverageScope === "all" ? "true" : "false"}
              onclick={() => setCoverageScope("all")}
            >All files</button>
            <button
              type="button"
              class="gp-seg-btn flex-1 justify-center"
              aria-pressed={coverageScope === "working_tree"}
              data-active={coverageScope === "working_tree" ? "true" : "false"}
              onclick={() => setCoverageScope("working_tree")}
            >Working tree</button>
            <button
              type="button"
              class="gp-seg-btn flex-1 justify-center truncate"
              aria-pressed={coverageScope === "branch"}
              data-active={coverageScope === "branch" ? "true" : "false"}
              onclick={() => setCoverageScope("branch")}
              title={`Compare branch diff against ${defaultBaseBranch}`}
            >vs {defaultBaseBranch}</button>
          </div>
          <input type="search" aria-label="Search coverage files" placeholder="Search files…" bind:value={fileQuery} class="gp-field w-full" />
          <div class="flex items-center gap-1">
            <div class="inline-flex items-center gap-0.5 shrink-0" role="group" aria-label="Coverage view mode">
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                class:text-accent={viewMode === "flat"}
                aria-label="Flat file list"
                title="Flat file list"
                aria-pressed={viewMode === "flat"}
                onclick={() => (viewMode = "flat")}
              >
                <List size={12} />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                class:text-accent={viewMode === "tree"}
                aria-label="Directory tree"
                title="Directory tree"
                aria-pressed={viewMode === "tree"}
                onclick={() => (viewMode = "tree")}
              >
                <FolderTree size={12} />
              </button>
            </div>
            <select aria-label="Coverage metric" bind:value={activeMetric} class="gp-select flex-1 min-w-0">
              <option value="lines">Metric: lines</option>
              <option value="branches">Metric: branches</option>
              <option value="functions">Metric: functions</option>
            </select>
          </div>
          <div class="flex gap-1">
            <select aria-label="Filter coverage language" bind:value={languageFilter} class="gp-select flex-1 min-w-0">
              <option value="">All languages</option>{#each filterLanguages as language}<option value={language}>{language}</option>{/each}
            </select>
            <select aria-label="Filter coverage gaps" bind:value={coverageFilter} class="gp-select flex-1 min-w-0">
              <option value="all">All files</option><option value="failing_gate">Failing coverage gate</option><option value="missed">With missed {metricNoun}</option><option value="below80">Below 80%</option>
            </select>
          </div>
          <select aria-label="Sort coverage files" bind:value={fileSort} class="gp-select w-full">
            <option value="missed">Sort: most missed {metricNoun}</option><option value="coverage">Sort: lowest coverage</option><option value="path">Sort: file path</option>
          </select>
          <div class="flex flex-wrap items-center justify-between gap-1 px-1 text-micro text-textMuted">
            {#if coverageScope === "all"}
              <span role="status">Showing {visibleFiles.length} of {sidebarFiles.length} scanned files{staleFilesList.length > 0 ? ` · ${staleFilesList.length} stale` : ""}{report.truncated ? " · partial scan" : ""}</span>
            {:else}
              <span role="status">Showing {visibleDiffFiles.length} of {activeDiffCoverage?.files.length ?? 0} changed files{activeDiffCoverage?.truncated ? " · diff capped" : ""}</span>
            {/if}
            {#if fileQuery || languageFilter || coverageFilter !== "all"}<button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearFileFilters}>Clear filters</button>{/if}
          </div>
        </div>
        {#if coverageScope === "all"}
        {#if visibleFiles.length === 0}
          <div class="p-3 text-textMuted font-sans">No files match these filters. <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearFileFilters}>Show all files</button></div>
        {/if}
        <!-- Virtualized: the scan cap allows 4,000 files, and a keyed each of
             that size mounts ~20k nodes and re-diffs them on every selection. -->
        <VirtualList items={sidebarRows} bind:scrollTop={fileScrollTop} rowHeight={coverageFileRowHeight} overscan={20} class="flex-1">
          {#snippet row(item)}
            {#if item && item.kind === "dir"}
              {@const dir = item.dir}
              {@const counts = metricCounts(dir, activeMetric)}
              <button
                type="button"
                data-coverage-dir={dir.path}
                onclick={() => toggleDir(dir.path)}
                aria-expanded={item.expanded}
                aria-label={`${dir.path}, ${counts.found > 0 && counts.percentage !== null ? formatCoveragePercent(counts.percentage) : "unmeasured"}, ${counts.missed} missed ${metricNoun}, ${dir.fileCount} ${dir.fileCount === 1 ? "file" : "files"}`}
                style:height={`${coverageFileRowHeight}px`}
                style:padding-left={`${10 + item.depth * 12}px`}
                class="w-full pr-2.5 rounded-full text-left flex items-center gap-1.5 transition-colors hover:bg-surfaceHover"
              >
                {#if item.expanded}
                  <ChevronDown size={11} class="shrink-0 text-textMuted" />
                  <FolderOpen size={12} class="shrink-0 text-textMuted" />
                {:else}
                  <ChevronRight size={11} class="shrink-0 text-textMuted" />
                  <Folder size={12} class="shrink-0 text-textMuted" />
                {/if}
                <span class="min-w-0 flex-1 truncate font-mono text-meta text-textPrimary" title={`${dir.path} (${dir.fileCount} ${dir.fileCount === 1 ? "file" : "files"})`}
                  >{dir.name}<span class="ml-1.5 text-micro text-faint">{dir.fileCount}</span></span
                >
                {#if counts.found > 0 && counts.percentage !== null}
                  <span class="tabular-nums shrink-0" title={`${counts.hit}/${counts.found} ${metricNoun} (${counts.missed} missed)`} style="color: {coverageBarColor(counts.percentage)}">{formatCoveragePercent(counts.percentage)}</span>
                {:else}
                  <span class="tabular-nums shrink-0 text-textMuted" title={`No ${metricNoun} measured`}>—</span>
                {/if}
              </button>
            {:else if item && item.kind === "file"}
              {@const file = item.file}
              {@const label = pathLabel(file.path)}
              {@const isSelected = samePath(selectedPath, file.path)}
              {@const measured = file.lines_found > 0}
              {@const fileGate = fileGateForPath(effectiveGateEvaluation, file.path)}
              {@const fileDelta = coverageDelta?.files.get(file.path.toLowerCase())}
              {@const isStaleRow = stalePathSet.has(file.path.toLowerCase())}
              {@const counts = metricCounts(file, activeMetric)}
              <button
                type="button"
                onclick={() => selectFile(file.path)}
                aria-label={isStaleRow
                  ? `${file.path}, stale, prior ${measured ? formatCoveragePercent(file.percentage) : 'unmeasured'}`
                  : counts.found > 0 && counts.percentage !== null ? `${file.path}, ${formatCoveragePercent(counts.percentage)}, ${counts.missed} missed ${metricNoun}` : `${file.path}, unmeasured`}
                aria-current={isSelected ? "true" : undefined}
                style:height={`${coverageFileRowHeight}px`}
                style:padding-left={viewMode === "tree" ? `${10 + item.depth * 12}px` : undefined}
                class="w-full {viewMode === 'tree' ? 'pr-2.5' : 'px-2.5'} rounded-full text-left flex items-center gap-2 transition-colors {isSelected ? 'bg-accent/15 ring-1 ring-inset ring-accent/30' : 'hover:bg-surfaceHover'}"
              >
                <span class="w-2 h-2 rounded-full shrink-0" style="background-color: {file.color_hex}"></span>
                <span class="min-w-0 flex-1 truncate font-mono text-meta text-textPrimary" title={file.path}
                  >{label.name}{#if viewMode === "flat" && label.dir}<span class="ml-1.5 text-micro text-textMuted"
                      >{label.dir}</span
                    >{/if}</span
                >
                {#if isStaleRow}
                  <span
                    class="gp-chip shrink-0"
                    data-tone="warn"
                    data-kind="label"
                    title={`Edited after coverage report (prior ${file.lines_found > 0 ? formatCoveragePercent(file.percentage) : "unmeasured"}, excluded from totals)`}
                  >Stale</span>
                {:else}
                  {#if fileDelta?.changed}
                    <span
                      data-coverage-file-delta
                      class="tabular-nums text-micro shrink-0 {fileDelta.percentageDelta !== null ? (fileDelta.percentageDelta > 0 ? 'text-ok' : fileDelta.percentageDelta < 0 ? 'text-danger' : fileDelta.linesHitDelta > 0 ? 'text-ok' : 'text-danger') : fileDelta.linesHitDelta >= 0 ? 'text-ok' : 'text-danger'}"
                      title={fileDelta.isNew
                        ? `Newly covered (${formatLinesDelta(fileDelta.linesHitDelta)})`
                        : `${fileDelta.previousPercentage !== null ? formatCoveragePercent(fileDelta.previousPercentage) : "unmeasured"} → ${formatCoveragePercent(fileDelta.currentPercentage)} (${formatLinesDelta(fileDelta.linesHitDelta)})`}
                    >{fileDelta.isNew ? "new" : fileDelta.percentageDelta !== null && fileDelta.percentageDelta !== 0 ? formatPercentDelta(fileDelta.percentageDelta) : formatLinesDelta(fileDelta.linesHitDelta)}</span>
                  {/if}
                  {#if counts.found > 0 && counts.percentage !== null}
                    <span
                      class="tabular-nums shrink-0"
                      title={activeMetric === "lines" && fileGate
                        ? `${counts.missed} missed lines · gate ${formatThresholdPercent(fileGate.required)} (${formatCoverageDelta(fileGate.delta)})`
                        : `${counts.missed} missed ${metricNoun}`}
                      style="color: {activeMetric === 'lines' ? colorForFile(file) : coverageBarColor(counts.percentage)}"
                    >{formatCoveragePercent(counts.percentage)}</span>
                  {:else}
                    <span class="tabular-nums shrink-0 text-textMuted" title={activeMetric === "lines" ? "No coverage data" : `No ${metricNoun} measured`}>—</span>
                  {/if}
                {/if}
              </button>
            {/if}
          {/snippet}
        </VirtualList>
        {:else if isLoadingBranch && coverageScope === "branch"}
          <div class="p-3 text-textMuted font-sans flex items-center gap-2">
            <LoaderCircle size={12} class="animate-spin text-accent shrink-0" />
            <span>Comparing against {defaultBaseBranch}…</span>
          </div>
        {:else if visibleDiffFiles.length === 0}
          <div class="p-3 text-textMuted font-sans">
            {#if (activeDiffCoverage?.files.length ?? 0) === 0}
              No changed files in {coverageScope === "branch" ? `branch diff vs ${defaultBaseBranch}` : "working tree"}.
            {:else}
              No changed files match these filters. <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearFileFilters}>Show all</button>
            {/if}
          </div>
        {:else}
          <VirtualList items={visibleDiffFiles} bind:scrollTop={fileScrollTop} rowHeight={coverageFileRowHeight} overscan={20} class="flex-1">
            {#snippet row(file)}
              {#if file}
                {@const label = pathLabel(file.path)}
                {@const missedDiff = Math.max(0, file.changed_lines_found - file.changed_lines_hit)}
                <button
                  type="button"
                  onclick={() => selectFile(file.path)}
                  data-diff-file-row={file.path}
                  data-unmeasured={!file.instrumented ? "true" : undefined}
                  aria-label={`${file.path}, ${file.status}, ${!file.instrumented ? 'unmeasured' : file.changed_lines_found > 0 ? formatCoveragePercent(file.percentage) : 'no executable changed lines'}, ${missedDiff} uncovered changed lines`}
                  aria-current={selectedPath === file.path ? "true" : undefined}
                  style:height={`${coverageFileRowHeight}px`}
                  class="w-full px-2.5 rounded-full text-left flex items-center gap-1.5 transition-colors {selectedPath === file.path ? 'bg-accent/15 ring-1 ring-inset ring-accent/30' : 'hover:bg-surfaceHover'}"
                >
                  <span class="w-2 h-2 rounded-full shrink-0" style="background-color: {file.color_hex}"></span>
                  <span class="font-mono text-micro px-1 rounded bg-surfaceHover text-textMuted shrink-0" title={`Git status: ${file.status}`}>{file.status}</span>
                  <span class="min-w-0 flex-1 truncate font-mono text-meta text-textPrimary" title={file.path}
                    >{label.name}{#if label.dir}<span class="ml-1.5 text-micro text-textMuted"
                        >{label.dir}</span
                      >{/if}</span
                  >
                  {#if !file.instrumented}
                    <span class="text-micro font-sans px-1.5 py-0.5 rounded-full bg-warn/15 text-warn shrink-0" title={`Uninstrumented file (${file.changed_lines_total} changed lines)`}>Unmeasured</span>
                  {:else if file.changed_lines_found > 0}
                    <span class="tabular-nums shrink-0" title={`${file.changed_lines_hit}/${file.changed_lines_found} changed lines hit (${missedDiff} missed)`} style="color: {coverageBarColor(file.percentage)}">{formatCoveragePercent(file.percentage)}</span>
                  {:else}
                    <span class="tabular-nums shrink-0 text-textMuted" title={`${file.changed_lines_total} changed lines (none executable)`}>—</span>
                  {/if}
                </button>
              {/if}
            {/snippet}
          </VirtualList>
        {/if}
      {:else if report}
        <!-- The per-family guidance lives in the wide pane now; this column
             only says why it is empty. -->
        <div data-coverage-sidebar-empty class="p-3 text-textMuted font-sans space-y-1">
          <p>No covered files yet.</p>
          <p class="text-meta text-textMuted">
            {familyViews.length === 0 ? "No programming languages were found to scan." : "Generate a report for each language on the right, then they appear here."}
          </p>
        </div>
      {:else if scanError}
        <div class="p-1 font-sans">
          <div class="gp-notice flex-wrap" data-tone="danger" role="alert">
            <TriangleAlert size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1 space-y-2">
              <div title={scanError}>
                <span class="font-medium">{scanFailure?.headline}</span>
                {#if scanFailure?.detail}<span class="text-textMuted"> {scanFailure.detail}</span>{/if}
              </div>
              <button
                type="button"
                onclick={() => void copyScanError()}
                class="gp-btn"
                data-size="sm"
                title="Copy scan error diagnostics"
              >
                {#if scanErrorCopied}
                  <Check size={12} class="text-ok" />
                  <span>Copied</span>
                {:else}
                  <Clipboard size={12} />
                  <span>Copy error</span>
                {/if}
              </button>
            </div>
          </div>
        </div>
      {:else}
        <EmptyState
          icon={Percent}
          title="No coverage report"
          hint="Open a repository to scan coverage artifacts."
        />
      {/if}

      {#if report && report.artifacts.length > 0}
        <div class="p-2 text-micro text-textMuted font-sans max-h-28 overflow-auto">
          {#each previewSlice(report.artifacts, artifactsExpanded, LIST_PREVIEW_ROWS) as artifact, i (`${i}:${artifact.path}`)}
            <div class="truncate" title={artifact.skip_reason || artifact.format}>
              {artifact.path}
              <span class="text-faint">({artifact.format})</span>
              {#if artifact.skipped}
                <span class="text-warn"> skipped</span>
              {/if}
            </div>
          {/each}
        </div>
        <div class="px-2 pb-2 empty:hidden">
          <ListPreviewToggle total={report.artifacts.length} noun="coverage reports" bind:expanded={artifactsExpanded} />
        </div>
      {/if}
    </div>

    <div class="flex-1 min-h-0 min-w-0 font-mono flex flex-col">
      {#if selectedPath && !noCoverageFiles}
        <!-- One row. The path, the controls that walk it and the legend for
             the gutter beneath all belong to the same pane; the legend in
             particular used to sit in the app header, a pane away from the
             only thing it explains. -->
        <div class="px-3 py-1.5 font-sans flex flex-wrap items-center gap-x-2 gap-y-1 shrink-0">
          <span class="min-w-0 flex-1 truncate text-textPrimary" title={selectedPath}>{selectedPath}</span>
          <div class="flex items-center gap-1 shrink-0">
            <button type="button" class="gp-btn" data-size="sm" aria-label="Previous missed block" title={prevBlockTip} aria-keyshortcuts="Alt+ArrowUp" disabled={!missedBlocks.length} onclick={() => jumpMissed(-1)}>↑ Prev</button>
            <button type="button" class="gp-btn" data-size="sm" aria-label="Next missed block" title={nextBlockTip} aria-keyshortcuts="Alt+ArrowDown" disabled={!missedBlocks.length} onclick={() => jumpMissed(1)}>↓ Next</button>
          </div>
          <span class="text-meta text-textMuted shrink-0 tabular-nums" role="status">{isLoadingFile ? "Loading line details…" : !fileLoaded || fileError ? "Line details unavailable" : `${missedBlocks.length ? `${activeBlockIndex < 0 ? missedBlocks.length : `${activeBlockIndex + 1} of ${missedBlocks.length}`} missed blocks${activeBlock ? ` · lines ${activeBlock.start}–${activeBlock.end}` : ""}` : "No missed lines in available details"}${linesTruncated ? " · capped view" : ""}`}</span>
          {#if selectedFile && !selectedVisible}<span class="text-meta text-textMuted shrink-0">Selected file is outside the current filters.</span>{/if}
          <span class="w-px self-stretch bg-border/60 shrink-0" aria-hidden="true"></span>
          <div class="flex items-center gap-2 text-micro text-textMuted shrink-0" aria-label="Gutter legend">
            {#if selectedIsStale && showStaleOverlay}
              <span class="flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-ok/40 border border-dashed border-warn/65"></span> prior hit (stale)</span>
              <span class="flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-danger/40 border border-dashed border-warn/65"></span> prior missed (stale)</span>
            {:else}
              <span class="flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-ok/50"></span> hit</span>
              <span class="flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-danger/50"></span> missed</span>
              <span class="flex items-center gap-1"><span class="w-2 h-2 rounded-full bg-unknown/30"></span> uninstrumented</span>
            {/if}
          </div>
          {#if selectedFile}<button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => (selectedScope = true)}>Improve this file’s coverage</button>{/if}
        </div>
      {/if}
      {#if selectedIsStale && !noCoverageFiles}
        <div class="px-4 py-1.5 font-sans shrink-0" data-coverage-stale-banner>
          <div class="gp-notice text-meta flex-wrap items-center gap-x-3 gap-y-1" data-tone="warn" role="status">
            <TriangleAlert size={12} class="shrink-0" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1">
              This file changed after the coverage report was written and is excluded from totals. Prior hits are clamped to current EOF and may have shifted.
            </div>
            <div class="flex items-center gap-2 shrink-0">
              <Checkbox
                label="Show prior hits (stale)"
                checked={showStaleOverlay}
                disabled={isLoadingFile || hitMap.size === 0}
                onchange={(next) => (showStaleOverlay = next)}
              />
              {#if selectedFamilyView?.pipeline}
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  disabled={runControlsDisabled}
                  onclick={() => void runCoverageFamily(selectedFamilyView.family)}
                >Regenerate coverage</button>
              {:else}
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  disabled={isScanning}
                  onclick={rescan}
                >Regenerate / rescan</button>
              {/if}
            </div>
          </div>
        </div>
      {/if}
      {#if scanTruncated && !noCoverageFiles}
        <!-- Cause-neutral on purpose. This flag has three sources — the file
             listing came back a prefix, the entry cap stopped the classifier,
             or a directory window dropped candidates — and only some of them
             are caps. Saying "hit a cap" named one of the three for all of
             them; what the reader has to act on is the same either way. -->
        <div class="px-4 py-1.5 font-sans shrink-0">
          <div class="gp-notice text-meta" data-tone="unknown" role="status">
            <TriangleAlert size={12} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1">The scan did not read every artifact — missing gutters here mean unknown, not uncovered.</div>
          </div>
        </div>
      {/if}
      {#if linesTruncated && !noCoverageFiles}
        <div class="px-4 py-1.5 font-sans shrink-0">
          <div class="gp-notice text-meta" data-tone="warn" role="status">
            <TriangleAlert size={12} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1">Gutter view capped for display; totals still reflect the full file.</div>
          </div>
        </div>
      {/if}
      {#if noCoverageFiles && report}
        <!-- The empty state belongs in the wide pane. It used to be packed
             into the 288px file sidebar — run buttons, every command and every
             searched path for each family in one column — beside a main pane
             that offered "Pick a file" for a list with nothing in it. -->
        <div data-coverage-empty class="h-full min-h-0 overflow-auto p-4 font-sans space-y-3">
          <div class="space-y-1">
            <h3 class="text-sm font-medium text-textPrimary">No coverage data yet</h3>
            <p class="text-meta text-textMuted">
              No report on disk contributed line records{report.truncated ? ", and the scan did not read every artifact" : ""}.
              That is unmeasured, not 0%. Generate a report for each language below; the panel rescans when a run finishes.
            </p>
          </div>
          <div class="gp-page-grid [--gp-page-col:24rem]">
          {#each familyViews as view (view.family)}
            {@const skipped = report.artifacts.filter((artifact) => artifact.skipped && artifact.family === view.family)}
            <section
              data-coverage-family-card={view.family}
              aria-label="{view.label} coverage"
              class="rounded-xl border border-edge bg-surface/40 p-3 space-y-2"
            >
              <div class="flex flex-wrap items-center gap-2">
                <span class="w-2 h-2 rounded-full shrink-0" style="background-color: {view.status.color_hex}"></span>
                <span class="text-textPrimary font-medium">{view.status.languages.join(", ") || view.label}</span>
                <span class="text-meta text-faint">no report</span>
                {#if view.pipeline}
                  <div class="ml-auto flex items-center gap-1.5">
                    {#if activeFamily === view.family}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="danger"
                        data-size="sm"
                        title="Stop {view.label} coverage"
                        onclick={stopActiveRun}
                        disabled={stoppingRun}
                      >
                        {#if stoppingRun}
                          <LoaderCircle size={11} class="animate-spin" />
                          Stopping…
                        {:else}
                          <Square size={10} />
                          Stop
                        {/if}
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      title={view.durationHint || "Generate missing coverage artifacts with Manvi"}
                      onclick={() => void runCoverageFamily(view.family)}
                      disabled={runControlsDisabled}
                    >
                      {#if activeFamily === view.family}
                        <LoaderCircle size={11} class="animate-spin" />
                        Running…
                      {:else}
                        <Play size={11} />
                        Run {view.label} coverage
                      {/if}
                    </button>
                  </div>
                {/if}
              </div>
              {#if view.toolDetail}
                <p class="text-meta text-warn">{view.toolDetail}</p>
              {/if}
              {#each skipped as artifact, i (`${i}:${artifact.path}`)}
                <!-- Found but unusable is a different fact from not found:
                     a failed `go test` leaves exactly this empty profile. -->
                <p class="text-meta text-warn">
                  Found <span class="font-mono">{artifact.path}</span> but skipped it{artifact.skip_reason ? `: ${artifact.skip_reason}` : ""}.
                </p>
              {/each}
              {#if view.pipeline}
                {@const setup = view.pipeline.steps.filter((step) => step.kind === "setup")}
                {#if setup.length > 0}
                  <p class="text-meta text-textMuted">
                    First installs: {#each setup as step, i (step.command)}<code class="font-mono text-textPrimary/80">{step.command}</code>{i < setup.length - 1 ? ", " : ""}{/each}
                  </p>
                {/if}
                {#if view.commands.length > 0}
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="text-meta text-textMuted shrink-0">Runs</span>
                    {@render commandChips(view)}
                  </div>
                {:else}
                  <p class="text-meta text-textMuted">
                    {setup.length > 0 ? "Then runs:" : "Runs:"} {#each view.pipeline.steps.filter((step) => step.kind === "generate") as step (step.command)}<code class="font-mono text-textPrimary/80">{step.command}</code>{" "}{/each}
                  </p>
                {/if}
                {#if view.durationHint}
                  <p class="text-meta text-textMuted">{view.durationHint}</p>
                {/if}
              {/if}
              <p class="text-micro text-faint">
                Reads {view.status.expected_formats.join(", ")} reports, such as {view.status.expected_paths.join(", ")}.
              </p>
            </section>
          {/each}
          </div>
          {#if familyViews.length === 0}
            <p class="text-textMuted">No programming languages found to scan.</p>
          {/if}
        </div>
      {:else if isLoadingFile && sourceLines.length === 0}
        <div class="h-full flex items-center justify-center text-textMuted font-sans">Loading {selectedPath}…</div>
      {:else if fileError}
        <div class="h-full flex items-center justify-center font-sans p-4">
          <div class="gp-notice" data-tone="danger" role="alert">
            <TriangleAlert size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1" title={fileError}>
              <span class="font-medium">{fileFailure?.headline}</span>
              {#if fileFailure?.detail}<span class="text-textMuted"> {fileFailure.detail}</span>{/if}
            </div>
          </div>
        </div>
      {:else if sourceLines.length > 0}
        <VirtualList
          items={sourceLines}
          contentWidth
          bind:scrollTop={sourceScrollTop}
          rowHeight={coverageSourceRowHeight}
          overscan={15}
          focusable
          ariaLabel={selectedPath ? `Coverage source for ${selectedPath}` : "Coverage source"}
          class="flex-1 min-h-0"
        >
          {#snippet row(line, index)}
            {#if line !== undefined}
              {@const effectiveHits = !selectedIsStale ? hitMap.get(index + 1) : showStaleOverlay ? hitMap.get(index + 1) : undefined}
              {@const renderingStale = selectedIsStale && showStaleOverlay && effectiveHits !== undefined}
              {@const isActiveMissed = !!activeBlock && index + 1 >= activeBlock.start && index + 1 <= activeBlock.end}
              {@const diffChanged = isLineInRanges(index + 1, selectedDiffFile?.changed_ranges)}
              <div data-coverage-line={index + 1} data-diff-changed={diffChanged ? "true" : undefined} data-coverage-stale-gutter={renderingStale ? "true" : undefined} data-missed-active={isActiveMissed ? "true" : undefined} class="flex items-center hover:bg-surfaceHover/40 {coverageHitClass(effectiveHits, renderingStale)}" class:ring-1={isActiveMissed} class:ring-inset={isActiveMissed} class:ring-accent={isActiveMissed} style:height={`${coverageSourceRowHeight}px`}>
                <span
                  class="w-1 self-stretch shrink-0 {diffChanged ? (effectiveHits === 0 ? 'bg-danger' : effectiveHits !== undefined && effectiveHits > 0 ? 'bg-ok' : 'bg-accent') : 'bg-transparent'}"
                  title={diffChanged ? "Changed in diff" : undefined}
                ></span>
                <span class="w-10 px-2 text-right text-faint text-micro select-none shrink-0">{index + 1}</span>
                <span class={hitBadgeClass(effectiveHits, renderingStale)} title={effectiveHits === undefined ? undefined : String(effectiveHits)}>{effectiveHits === undefined ? "·" : formatHitCount(effectiveHits)}</span>
                <span class="px-3 whitespace-pre overflow-hidden text-textPrimary">{line}</span>
              </div>
            {/if}
          {/snippet}
        </VirtualList>
      {:else if fileLoaded && sourceLines.length === 0}
        <div class="h-full flex items-center justify-center text-textMuted font-sans p-4">
          Empty file (0 lines)
        </div>
      {:else if selectedPath}
        <EmptyState
          icon={FileCode}
          title={!contentError && hitMap.size === 0 ? "Not in any coverage report" : "No source available"}
          hint={contentError
            ? `The source for this path couldn't be loaded: ${contentError}`
            : hitMap.size === 0
              ? scanTruncated
                ? "The scan was capped, so this file's absence may be incomplete rather than a real zero."
                : "This file was not instrumented by the coverage artifacts found in the repository."
              : "The source for this path couldn't be loaded."}
        />
      {:else}
        <EmptyState
          icon={Percent}
          title="Pick a file"
          hint="Select a file on the left to inspect its line coverage."
        />
      {/if}
    </div>

    {#if aiOpen && report}
      <aside class="gp-float-card w-88 shrink-0 flex flex-col font-sans" data-coverage-analysis-card>
        <div class="px-3 py-2 space-y-2 shrink-0">
          <h3 class="gp-label flex items-center gap-1.5">
            <Sparkles size={11} class="text-accent" />
            Manvi coverage analysis
          </h3>
          <button
            type="button"
            onclick={generateAiReport}
            disabled={generating}
            class="gp-btn w-full justify-center"
            data-variant="primary"
            data-size="md"
            title={aiReady
              ? `Send the rendered coverage report to ${aiTarget}`
              : $aiReadiness.reason || "No model is available. The exact error will be reported if none is reachable."}
          >
            {#if generating}
              <LoaderCircle size={12} class="animate-spin" />
              Generating…
            {:else}
              <Sparkles size={12} />
              Generate AI report
            {/if}
          </button>
        </div>

        {#if !aiReady}
          <div class="px-3 py-2 shrink-0">
            <div class="gp-notice text-meta" data-tone="info" role="status">
              <div class="min-w-0 flex-1">{$aiReadiness.target === "cloud" ? $aiReadiness.reason : "No local model server found. Start Ollama, LM Studio, llama.cpp, vLLM or Jan."}</div>
            </div>
          </div>
        {/if}

        <div class="flex-1 overflow-auto p-3 space-y-3 min-h-0">
          {#if aiError}
            <div class="gp-notice" data-tone="danger" role="alert">
              <TriangleAlert size={13} class="mt-px shrink-0" style="color: var(--gp-notice-ink)" />
              <div class="min-w-0 flex-1">
                <span class="font-medium">{aiFailure?.headline}</span>
                {#if aiFailure?.detail}<span class="text-textMuted"> {aiFailure.detail}</span>{/if}
              </div>
            </div>
          {/if}

          {#if generating && !aiGeneration}
            <div class="flex items-center gap-2 text-textMuted py-2">
              <LoaderCircle size={14} class="animate-spin" />
              Sending the coverage report to {aiTarget}…
            </div>
          {:else if aiGeneration}
            <p class="text-meta text-textMuted font-mono truncate" title="{aiGeneration.model} · {aiGeneration.context_source}">
              {aiGeneration.model} · {aiGeneration.elapsed_ms} ms · {aiGeneration.prompt_tokens}/{aiGeneration.completion_tokens} tokens · {aiGeneration.context_source}
            </p>
            {#if aiGeneration.warnings.length > 0}
              <ul class="space-y-1">
                {#each aiGeneration.warnings as warning}
                  <li class="text-warn leading-relaxed">{warning}</li>
                {/each}
              </ul>
            {/if}
            <MarkdownBody source={aiGeneration.text} class="text-textSecondary select-text" />
            <div class="flex justify-end">
              <button type="button" onclick={copyGeneration} class="gp-btn" data-size="sm" title="Copy the analysis">
                <Clipboard size={12} />
                {generationCopied ? "Copied" : "Copy"}
              </button>
            </div>

            {#if aiSteps.length > 0}
              <div class="space-y-2 pt-3">
                <div class="flex items-center justify-between gap-2 pt-1">
                  <h4 class="gp-label">Runnable steps</h4>
                  <div class="flex items-center gap-1.5">
                    {#if runningAll}
                      <button
                        type="button"
                        onclick={stopActiveRun}
                        disabled={stoppingRun}
                        class="gp-btn"
                        data-variant="danger"
                        data-size="sm"
                        title="Stop running steps"
                      >
                        <Square size={10} />
                        <span>{stoppingRun ? "Stopping…" : "Stop"}</span>
                      </button>
                    {/if}
                    <button
                      type="button"
                      onclick={runAllSteps}
                      disabled={runControlsDisabled}
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      title="Execute all executable steps sequentially, stopping at the first failure"
                    >
                      {#if runningAll}
                        <LoaderCircle size={11} class="animate-spin" />
                        Running…
                      {:else}
                        <Play size={11} />
                        Run all
                      {/if}
                    </button>
                  </div>
                </div>
                {#each aiSteps as step (step.id)}
                  {@const res = stepResults[step.id]}
                  <div class="p-2.5 rounded-xl border border-edge bg-background/60 space-y-1.5">
                    <div class="flex items-start justify-between gap-2">
                      <div class="space-y-1 min-w-0">
                        <div class="flex items-center gap-2">
                          {#if step.number !== null}
                            <span class="gp-chip" data-tone="accent" data-kind="count">
                              {step.number}
                            </span>
                          {/if}
                          <span class="font-medium text-textPrimary text-xs">{step.text}</span>
                        </div>
                      </div>
                      {#if step.argv}
                        {#if res?.running}
                          <button
                            type="button"
                            onclick={stopActiveRun}
                            disabled={stoppingRun}
                            class="gp-btn shrink-0"
                            data-variant="danger"
                            data-size="sm"
                            title="Stop this command step"
                          >
                            {#if stoppingRun}
                              <LoaderCircle size={11} class="animate-spin" />
                              <span>Stopping…</span>
                            {:else}
                              <Square size={10} />
                              <span>Stop</span>
                            {/if}
                          </button>
                        {:else}
                          <button
                            type="button"
                            onclick={() => void runStep(step, beginOps())}
                            disabled={runControlsDisabled}
                            class="gp-btn shrink-0"
                            data-size="sm"
                            title="Execute this command step directly"
                          >
                            {#if res?.status === "passed"}
                              <Check size={11} class="text-ok" />
                              <span>Run again</span>
                            {:else if res?.status === "failed"}
                              <Play size={11} class="text-danger" />
                              <span>Try again</span>
                            {:else if res?.status === "cancelled"}
                              <Play size={11} class="text-textMuted" />
                              <span>Run again</span>
                            {:else}
                              <Play size={11} class="text-accent" />
                              <span>Run</span>
                            {/if}
                          </button>
                        {/if}
                      {/if}
                    </div>

                    {#if step.command}
                      <div class="px-2.5 py-1.5 rounded-lg bg-surface border border-edgeSoft font-mono text-meta text-textPrimary truncate">
                        {step.command}
                      </div>
                    {/if}

                    {#if step.error}
                      <div class="text-micro text-warn">{step.error}</div>
                    {/if}

                    {#if res?.status === "passed" && res.recovery?.note}
                      <div
                        class="px-2 py-1.5 rounded bg-warn/10 border border-warn/35 text-micro text-warn leading-relaxed"
                        data-step-recovery-note
                      >
                        {res.recovery.note}
                      </div>
                    {/if}

                    {#if res?.status === "failed"}
                      {@const stepHint = coverageFailureHint(step.command ?? step.text, res.detail)}
                      {#if stepHint}
                        <div
                          class="px-2 py-1.5 rounded bg-warn/10 border border-warn/35 text-micro text-warn leading-relaxed"
                          data-step-failure-hint
                        >
                          {stepHint}
                        </div>
                      {/if}
                    {/if}

                    {#if res?.detail}
                      <div class="relative group">
                        <div class="p-2 pr-7 rounded bg-surface/80 border border-edgeSoft font-mono text-micro text-textMuted whitespace-pre-wrap max-h-32 overflow-y-auto">
                          {res.detail}
                        </div>
                        <button
                          type="button"
                          onclick={() => void copyStepOutput(step, res)}
                          class="gp-icon-btn absolute top-1.5 right-1.5"
                          data-size="sm"
                          title="Copy step diagnostics"
                          aria-label="Copy step diagnostics"
                        >
                          {#if copiedStepId === step.id}
                            <Check size={11} class="text-ok" />
                          {:else}
                            <Clipboard size={11} />
                          {/if}
                        </button>
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          {:else}
            <p class="text-textMuted text-meta leading-relaxed">
              Ask the selected model what these results mean and which commands would raise coverage.
            </p>
          {/if}
        </div>
      </aside>
    {/if}
  </div>
</div>
