<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import { createScanJoin } from "../runtime/autoScan";
  import { extendVisibleLabel } from "../ui/accessibleLabel";
  import type {
    DepsHealthReport,
    DependabotReport,
    CodeScanningReport,
  } from "../health/types";

  export interface DependabotFreshness {
    iso: string;
    label: string;
  }

  /** An unambiguous machine timestamp plus a local-time label for the UI. */
  export function dependabotFreshness(checkedAt: number): DependabotFreshness {
    const checked = new Date(checkedAt);
    return {
      iso: checked.toISOString(),
      label: checked.toLocaleString(),
    };
  }

  /**
   * The dependency audit running for each repository. Module-level so a panel
   * left and reopened while an audit is still running joins it instead of
   * starting a second one beside it.
   */
  const inflightAudits = createScanJoin<DepsHealthReport>();

  // Survives the per-tab remount so revisiting the Health view renders the
  // last scan instantly; the fetch then refreshes it in place.
  const healthCache = createRepoPanelCache<{
    deps: DepsHealthReport;
    /** When `deps` was scanned (epoch ms), the stamp runtime/autoScan.ts judges freshness by. */
    scannedAtMs: number;
    dependabot: DependabotReport | null;
    dependabotCheckedAt: number | null;
    dependabotRequestFailed: boolean;
    codeScanning: CodeScanningReport | null;
    codeScanningCheckedAt: number | null;
    codeScanningRequestFailed: boolean;
  }>();
</script>

<script lang="ts">
  import { onDestroy, tick, untrack } from "svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { invoke } from "../ipc/invoke";
  import {
    activeScanBackoff,
    clearScanFailure,
    describeBackoff,
    isScanStale,
    noteScanFailure,
    scheduleAutoScan,
    type AutoScanBackoff,
  } from "../runtime/autoScan";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import {
    ShieldAlert,
    RefreshCw,
    Package,
    TriangleAlert,
    Clipboard,
    LoaderCircle,
    Sparkles,
    Play,
    Check,
    Terminal,
    FolderOpen,
    ShieldCheck,
    Code,
    ChevronDown,
  } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import { popover, restoreFocusTo, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    harnessStore,
    aiReadiness,
    describeAiTarget,
    type AiGeneration,
  } from "../stores/harnessStore";
  import { copyText, createCopyFlash } from "../desktop/clipboard";
  import { coverageGap, formatHealthReport, formatDeadCodeStatus, observedTotal } from "../health/report";
  import {
    githubAlertsCache,
    loadGithubAlerts,
  } from "../health/githubAlerts";
  import { buildRunnablePlanSteps, type RunnablePlanStep } from "../terminal/tokenize";
  import { PROMPT_LAUNCHERS, terminalLaunchRequests, type PromptLauncher } from "../terminal/launchRequests";
  import { PROVIDER_LABELS } from "../workbench/taskHandoff";
  import { HEALTH_AGENT_ACTIONS, healthAgentPrompt, type HealthAgentAction } from "../health/agentPrompts";
  import {
    parseDepsHealthReport,
    type CodeScanningAlertsPage,
    type DependabotAlertsPage,
    type Vulnerability,
  } from "../health/types";
  import { mergeUniqueByKey } from "../github/pagination";

  import {
    formatAuditCoverage,
    severityLabel,
    toneLabel,
    updateKind,
  } from "../health/format";
  import { issueNoticeTone, roleTone, severityTone, updateKindTextClass } from "./health/tone";
  import { describeFailure, describeFailureText } from "../ui/copy/describeFailure";
  import EmptyState from "./EmptyState.svelte";
  import PageHeader from "./PageHeader.svelte";
  import InsightsToolsMenu from "./insights/InsightsToolsMenu.svelte";
  import { summarizeHealth, type HealthSummary, type HealthTone } from "../health/summary";
  import {
    HEALTH_DOMAINS,
    healthSection,
    sectionMatchesDomain,
    type HealthDomainFilter,
  } from "../health/sections";
  import PageBody from "./PageBody.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import type { SecretsReport } from "../secrets/types";
  import type { EnvParityReport } from "../secrets/envParityTypes";
  import { vulnerabilityEmptyMessage, type SectionCount } from "../health/counts";
  import { withoutTrailingPeriod } from "../format";
  import { keyedList } from "../ui/eachKeys";
  import HealthSection from "./health/HealthSection.svelte";
  import HealthTable from "./health/HealthTable.svelte";
  import HealthSummaryCard from "./health/HealthSummaryCard.svelte";
  import GithubAlertsSection from "./health/GithubAlertsSection.svelte";
  import AlertLinkButton from "./health/AlertLinkButton.svelte";
  import SecretsSection from "./health/SecretsSection.svelte";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import { runManviAction } from "../terminal/manviAction";
  import { formatError } from "../ui/formatError";
  import {
    formatRunDetail,
    formatRunSummary,
    runPassed,
  } from "../terminal/runResult";
  import { reportPanelError } from "../diagnostics/report";
  import { getCodeintelStatus, getDeadSymbols } from "../codeintel/client";
  import { unverifiedSourceFreshness, type CodeintelDeadSymbol, type CodeintelStatus } from "../codeintel/types";
  import Skeleton from "./Skeleton.svelte";
  import MissingToolNotice from "./MissingToolNotice.svelte";

  /** Headlines of the two failures whose reason is the scanner's or the model's own text. */
  const SCAN_FAILED = describeFailure({ verb: "scan", object: "this repository" }, "").headline;
  const PLAN_FAILED = describeFailure({ verb: "plan", object: "the fix with Manvi" }, "").headline;

  let report = $state<DepsHealthReport | null>(null);
  /**
   * The repository `report` was scanned from. A failed rescan may keep the
   * report on screen under a failure banner, but only the report of the same
   * repository: another repository's findings under this one's name would be
   * worse than none.
   */
  let reportPath = $state<string | null>(null);
  let dependabot = $state<DependabotReport | null>(null);
  let dependabotCheckedAt = $state<number | null>(null);
  let dependabotRequestFailed = $state(false);
  let dependabotLoadingMore = $state(false);
  let dependabotLoadMoreError = $state<string | null>(null);
  let codeScanning = $state<CodeScanningReport | null>(null);
  let codeScanningCheckedAt = $state<number | null>(null);
  let codeScanningRequestFailed = $state(false);
  let codeScanningLoadingMore = $state(false);
  let codeScanningLoadMoreError = $state<string | null>(null);
  let deadSymbols = $state<CodeintelDeadSymbol[]>([]);
  let deadSymbolsAvailable = $state(false);
  let deadSymbolsReason = $state<string | null>(null);
  /**
   * How many unreferenced symbols the query actually observed, and whether it
   * stopped early.
   *
   * `cmd_codeintel_dead_symbols` answers under a token budget and reports
   * `total`/`truncated` alongside the rows it returns. Both were dropped on
   * arrival, so the heading counted the rows that survived the budget and
   * presented that as the number of unreferenced symbols in the repository.
   */
  let deadSymbolsTotal = $state(0);
  let deadSymbolsTruncated = $state(false);
  let deadSymbolsIncomplete = $state<string | null>(null);
  /**
   * Whether this repository has a devmap code graph at all.
   *
   * Three features query it — impact edges in the diff pane, symbol search in
   * the palette, dead symbols below. The diff pane, palette and Suspects each
   * say so themselves through `MissingToolNotice`; this is the Health view of
   * the same fact, so "there is no code graph here" and "the graph is here and
   * found nothing" are never the same blank space.
   */
  let codegraph = $state<CodeintelStatus | null>(null);
  /**
   * Set when the status read itself failed (as opposed to answering that there
   * is no graph). A read that could not run must not show the install prompt.
   */
  let codegraphReadError = $state<string | null>(null);
  let loading = $state(false);
  /**
   * The failure holding automatic audits off for this repository, when one is.
   * It is printed, so an audit that could not complete never reads as a clean
   * result or as "not scanned yet".
   */
  let held = $state<AutoScanBackoff | null>(null);
  let checkingGithub = $state(false);
  let errorMsg = $state<string | null>(null);
  /**
   * Failures of in-panel actions (opening an advisory link). Deliberately NOT
   * `errorMsg`: that one guards the "load failed" branch, so reusing it made
   * one failed link click swap the whole report for a bare banner.
   */
  let actionError = $state<string | null>(null);
  let filter = $state<"all" | "direct">("all");
  /**
   * The Secrets section's scan, mirrored here for the verdict and the agent
   * prompt. The section owns the scan; Health only reads what it shows.
   */
  let secretsReport = $state<SecretsReport | null>(null);
  let envParityReport = $state<EnvParityReport | null>(null);

  /**
   * Which long lists the reader expanded. Every list opens on its first
   * LIST_PREVIEW_ROWS rows, and collapses again for the next repository.
   * The heading counts are untouched: they state what the scan saw, and the
   * toggle states what it can reveal.
   */
  const COLLAPSED_LISTS = {
    vulnerabilities: false,
    dependabot: false,
    "code-scanning": false,
    issues: false,
    outdated: false,
    packages: false,
    ecosystems: false,
    "dead-code": false,
  };
  type PreviewedList = keyof typeof COLLAPSED_LISTS;
  let expandedLists = $state({ ...COLLAPSED_LISTS });
  function previewed<T>(list: PreviewedList, rows: readonly T[]): T[] {
    return previewSlice(rows, expandedLists[list], LIST_PREVIEW_ROWS);
  }
  let copied = $state(false);
  let fixing = $state(false);
  let plan = $state<AiGeneration | null>(null);
  let planError = $state<string | null>(null);
  let planCopied = $state(false);

  let planSteps = $derived.by<RunnablePlanStep[]>(() => {
    if (!plan?.text) return [];
    return buildRunnablePlanSteps(plan.text);
  });

  let stepResults = $state<
    Record<
      string,
      {
        running: boolean;
        status?: "passed" | "failed";
        /** Complete captured output, for the copied diagnostics. */
        detail?: string;
        /** One line naming what happened, for the status row. */
        summary?: string;
        duration_ms?: number;
      }
    >
  >({});
  let runningAll = $state(false);

  let visibleVulns = $derived.by(() => {
    const current = report;
    if (!current) return [] as Vulnerability[];
    if (filter === "direct") {
      return current.vulnerabilities.filter((v) => v.is_direct);
    }
    return current.vulnerabilities;
  });

  /**
   * Every reason local coverage is short, missing CLIs and failed scanners
   * alike. The panel used to derive only the missing-CLI half, which left a
   * scanner that ran and errored unexplained: the summary said "incomplete"
   * and named nothing.
   */
  let gap = $derived(report ? coverageGap(report) : null);

  /** A clean result is valid only after every discovered supported target ran. */
  let auditComplete = $derived(report?.audit_complete === true);
  let auditCensus = $derived(formatAuditCoverage(report?.audit_coverage));
  let auditsRan = $derived((report?.scanners_ran ?? []).length > 0);

  let displayedDependabotFreshness = $derived(
    dependabotCheckedAt === null ? null : dependabotFreshness(dependabotCheckedAt),
  );
  let displayedCodeScanningFreshness = $derived(
    codeScanningCheckedAt === null ? null : dependabotFreshness(codeScanningCheckedAt),
  );
  let displayedGithubFreshness = $derived(
    displayedDependabotFreshness ?? displayedCodeScanningFreshness,
  );
  // Observed totals, not surviving-row counts: a capped table that prints only
  // what it kept reads as complete coverage. Shared with the copied report so
  // the screen and the clipboard cannot disagree.
  let outdatedTotal = $derived(
    report ? observedTotal(report, "outdated npm packages", report.outdated.length) : 0,
  );
  let issuesTotal = $derived(
    report ? observedTotal(report, "health issues", report.issues.length) : 0,
  );
  let vulnerabilitiesTotal = $derived(
    report ? Math.max(report.audit.total, report.vulnerabilities.length) : 0,
  );
  /**
   * True when findings were dropped by the scan cap.
   *
   * The "All" count could always say `N; showing M` because `audit.total` is
   * computed before `cap_report` truncates. "Direct" has no such total — it
   * filters the rows that survived — so an unqualified "3 direct" was a floor
   * printed as a total. The cap sorts by severity first, so the rows dropped
   * are the least severe, and how many of them were direct is unknowable.
   */
  /**
   * How many artifacts of this family the scan actually saw.
   *
   * Two separate cuts hid behind one list: the backend keeps at most
   * `MAX_ECOSYSTEM_MANIFESTS` per family (recording a limit notice), and the
   * row then printed only the first four of whatever survived. Neither said
   * so, so "4 lockfiles" was indistinguishable from "the 4 lockfiles there
   * are". The notice resource is the family name, so the observed total comes
   * from the same reader every other capped section uses.
   */
  function ecosystemArtifactTotal(eco: { family: string; manifests: string[] }): number {
    if (!report) return eco.manifests.length;
    return observedTotal(report, `${eco.family} ecosystem artifacts`, eco.manifests.length);
  }

  let vulnerabilitiesCapped = $derived(
    report ? vulnerabilitiesTotal > report.vulnerabilities.length : false,
  );

  /**
   * The report the page may render: `report`, but only while it belongs to the
   * repository open now. The view's branches are gated on this, not on
   * `report`.
   *
   * `report` is reset by the repository-switch `$effect`, a write made while
   * effects are flushing. Since Svelte 5.58.1 (sveltejs/svelte#19030) a block
   * that re-runs during a flush applies its branch change only when that
   * batch commits, so the report branch outlived `report = null` and its
   * children read `null.tone` and `null.npm_cli_present`. The crash aborted
   * the flush, and the secrets scan the switch should have scheduled never
   * started ("rapid A to B to A" in the health harness). This value changes
   * with the store write itself, so the branch is torn down before the effect
   * runs.
   */
  let shownReport = $derived(report && reportPath === $currentRepoPath ? report : null);

  /**
   * The verdict, derived once and read by the header chip, the summary card
   * and every section's tone chip.
   *
   * Three surfaces previously each decided for themselves what this scan
   * meant, which is how the header could truncate its own truncation notice
   * while the body printed a different one.
   */
  let summary = $derived.by<HealthSummary | null>(() => {
    const current = report;
    if (!current) return null;
    return summarizeHealth({
      report: current,
      dependabot,
      codeScanning,
      codegraph,
      deadCode:
        deadSymbolsAvailable || deadSymbolsReason != null
          ? {
              available: deadSymbolsAvailable,
              reason: deadSymbolsReason,
              total: Math.max(deadSymbolsTotal, deadSymbols.length),
              shown: deadSymbols.length,
              truncated: deadSymbolsTruncated,
              walkIncomplete: deadSymbolsIncomplete,
            }
          : null,
      secrets: secretsReport,
    });
  });

  let facetById = $derived.by(
    () => new Map((summary?.facets ?? []).map((facet) => [facet.id, facet])),
  );

  /** True while `HealthSummaryCard` is rendered at the top of the scroll. */
  let hasSummary = $derived(Boolean(shownReport && summary));

  /** A section's tone, or null before there is a scan to have an opinion on. */
  function facetTone(id: string): HealthTone | null {
    return facetById.get(id)?.tone ?? null;
  }

  const COLLAPSIBLE_SECTION_IDS = [
    "vulnerabilities",
    "dependabot",
    "code-scanning",
    "secrets",
    "issues",
    "outdated",
    "packages",
    "code-graph",
    "dead-code",
  ] as const;

  let domainFilter = $state<HealthDomainFilter>("all");
  let sectionOverrides = $state<Record<string, boolean>>({});
  let sectionTones = $derived.by<Record<string, HealthTone | null>>(() => ({
    vulnerabilities: facetTone("vulnerabilities"),
    dependabot: facetTone("dependabot"),
    "code-scanning": facetTone("code-scanning"),
    secrets: facetTone("secrets"),
    issues: facetTone("issues"),
    outdated: facetTone("outdated"),
    packages: null,
    "code-graph": codegraph?.available ? "clear" : "unknown",
    "dead-code": facetTone("dead-code"),
  }));

  function defaultSectionOpen(id: string): boolean {
    // Secondary domains start collapsed so the summary and security findings
    // lead (catalog `defaultCollapsed`); a tone escalation still expands them.
    if (healthSection(id)?.defaultCollapsed) return false;
    switch (id) {
      case "vulnerabilities":
        return facetTone("vulnerabilities") !== "clear" || vulnerabilitiesTotal > 0;
      case "dependabot":
        return facetTone("dependabot") !== "clear" || (dependabot?.alerts.length ?? 0) > 0;
      case "code-scanning":
        return facetTone("code-scanning") !== "clear" || (codeScanning?.alerts.length ?? 0) > 0;
      case "secrets":
        return facetTone("secrets") !== "clear" || (secretsReport?.findings_total ?? 0) > 0;
      case "issues":
        return facetTone("issues") !== "clear" || issuesTotal > 0;
      case "outdated":
        return facetTone("outdated") !== "clear" || outdatedTotal > 0;
      case "packages":
        return false;
      case "code-graph":
        return !codegraph?.available || Boolean(codegraphReadError);
      case "dead-code":
        return facetTone("dead-code") !== "clear" || deadSymbols.length > 0 || deadSymbolsTotal > 0;
      default:
        return true;
    }
  }

  let prevSectionTones: Record<string, HealthTone | null> = {};
  function isUrgentTone(tone: HealthTone | null | undefined): boolean {
    return tone === "critical" || tone === "warn" || tone === "unknown";
  }

  $effect(() => {
    const current = sectionTones;
    // Only a tone change drives this; the overrides are read to be edited.
    const overrides = untrack(() => sectionOverrides);
    let nextOverrides: Record<string, boolean> | null = null;
    for (const id of COLLAPSIBLE_SECTION_IDS) {
      const prev = prevSectionTones[id];
      const now = current[id];
      if (prev !== undefined && !isUrgentTone(prev) && isUrgentTone(now)) {
        if (overrides[id] === false) {
          nextOverrides ??= { ...overrides };
          delete nextOverrides[id];
        }
        if (!defaultSectionOpen(id)) {
          nextOverrides ??= { ...overrides };
          nextOverrides[id] = true;
        }
      }
    }
    prevSectionTones = { ...current };
    if (nextOverrides) {
      sectionOverrides = nextOverrides;
    }
  });

  function sectionVisible(id: string): boolean {
    return !shownReport || sectionMatchesDomain(id, domainFilter);
  }

  function isSectionOpen(id: string): boolean {
    if (id in sectionOverrides) return sectionOverrides[id];
    if (shownReport && domainFilter !== "all") return true;
    return defaultSectionOpen(id);
  }

  function setSectionOpen(id: string, next: boolean) {
    sectionOverrides = { ...sectionOverrides, [id]: next };
  }

  function selectDomainFilter(next: HealthDomainFilter) {
    domainFilter = next;
    if (next !== "all") {
      const cleaned = { ...sectionOverrides };
      for (const id of COLLAPSIBLE_SECTION_IDS) {
        if (sectionMatchesDomain(id, next) && cleaned[id] === false) {
          delete cleaned[id];
        }
      }
      sectionOverrides = cleaned;
    }
  }

  let visibleCollapsibleIds = $derived(
    COLLAPSIBLE_SECTION_IDS.filter((id) => sectionVisible(id)),
  );
  let anyVisibleCollapsed = $derived(
    visibleCollapsibleIds.some((id) => !isSectionOpen(id)),
  );
  let anyVisibleClearExpanded = $derived(
    visibleCollapsibleIds.some((id) => !defaultSectionOpen(id) && isSectionOpen(id)),
  );

  function toggleExpandCollapseAll() {
    if (anyVisibleCollapsed) {
      const next = { ...sectionOverrides };
      for (const id of visibleCollapsibleIds) next[id] = true;
      sectionOverrides = next;
    } else {
      const next = { ...sectionOverrides };
      for (const id of visibleCollapsibleIds) {
        if (!defaultSectionOpen(id)) {
          next[id] = false;
        }
      }
      sectionOverrides = next;
    }
  }

  async function handleSummaryJump(id: string) {
    if (!sectionMatchesDomain(id, domainFilter)) {
      domainFilter = "all";
    }
    sectionOverrides = { ...sectionOverrides, [id]: true };
    await tick();
  }

  /**
   * Section ids present in the DOM right now.
   *
   * The summary card's facet chips double as the page's navigation, and a
   * chip that scrolls nowhere is worse than a chip that does not offer to.
   * Every catalog section renders whenever there is a report — except the two
   * GitHub alert sections when neither feed has been checked yet, which
   * collapse into one shared unchecked notice.
   */
  let renderedSections = $derived.by(() => {
    const ids = new Set<string>();
    if (!report) return ids;
    ids.add("summary");
    if (plan || fixing) ids.add("plan");
    for (const id of [
      "vulnerabilities",
      ...(dependabot || codeScanning ? ["dependabot", "code-scanning"] : []),
      "secrets",
      "issues",
      "outdated",
      "packages",
      "code-graph",
      "dead-code",
    ]) {
      ids.add(id);
    }
    return ids;
  });

  // Counts are `SectionCount` objects, never pre-rendered strings: the shared
  // formatter is the only thing that turns one into text, so no section can
  // print the rows that survived a cap without printing what the scan saw.
  let vulnerabilityCount = $derived.by<SectionCount>(() =>
    filter === "direct"
      ? {
          shown: visibleVulns.length,
          total: visibleVulns.length,
          // "Direct" filters the rows that survived the cap and has no total
          // of its own, so the number it prints is a floor.
          atLeast: vulnerabilitiesCapped,
          qualifier: "direct",
        }
      : { shown: visibleVulns.length, total: vulnerabilitiesTotal },
  );
  let issuesCount = $derived.by<SectionCount>(() => ({
    shown: report?.issues.length ?? 0,
    total: issuesTotal,
  }));
  let outdatedCount = $derived.by<SectionCount>(() => ({
    shown: report?.outdated.length ?? 0,
    total: outdatedTotal,
  }));
  let deadCodeCount = $derived.by<SectionCount>(() => ({
    shown: deadSymbols.length,
    total: deadSymbolsTotal,
    atLeast: deadSymbolsTruncated,
  }));
  let dependabotCount = $derived.by<SectionCount>(() => ({
    shown: dependabot?.alerts.length ?? 0,
    total: dependabot?.total_count ?? dependabot?.alerts.length ?? 0,
    atLeast: dependabot?.truncated === true && typeof dependabot?.total_count !== "number",
  }));
  let codeScanningCount = $derived.by<SectionCount>(() => ({
    shown: codeScanning?.alerts.length ?? 0,
    total: codeScanning?.total_count ?? codeScanning?.alerts.length ?? 0,
    atLeast: codeScanning?.truncated === true && typeof codeScanning?.total_count !== "number",
  }));

  /**
   * Why the dead-code answer is not an all-clear, above the table rather than
   * after it. Both halves were previously paragraphs that rendered *between*
   * sections, so a reader who scrolled to the table met the rows first and
   * the reason they are unreliable second.
   */
  let deadCodeCaveat = $derived.by<string | null>(() => {
    if (!deadSymbolsAvailable) return null;
    if (deadSymbolsIncomplete) {
      return `Dead-code analysis is incomplete: ${deadSymbolsIncomplete}. Missing callers can produce false positives; this is not an all-clear.`;
    }
    if (deadSymbolsTruncated && deadSymbols.length > 0) {
      return "The dead-symbol query stopped at its token budget, so this list is a floor, not the complete set.";
    }
    return null;
  });

  // Widths are for `table-fixed`. An unsized column takes an equal share, so
  // a severity badge was as wide as the advisory. The short columns are pinned
  // and the name columns split what remains. `w-28` is the narrowest fix
  // column that still holds "no fix yet" on one line; `w-36` holds
  // "devDependencies" without breaking the word.
  const DEPENDABOT_COLUMNS = Object.freeze([
    { label: "Severity", width: "w-24" },
    { label: "Package" },
    { label: "Advisory" },
    { label: "Fix", width: "w-28" },
    { label: "Open on GitHub", width: "w-12", hideLabel: true },
  ]);
  const CODE_SCANNING_COLUMNS = Object.freeze([
    { label: "Severity", width: "w-24" },
    { label: "Rule" },
    { label: "Location" },
    { label: "Tool" },
    { label: "Open on GitHub", width: "w-12", hideLabel: true },
  ]);
  const VULNERABILITY_COLUMNS = Object.freeze([
    { label: "Severity", width: "w-24" },
    { label: "Package" },
    { label: "Advisory" },
    { label: "Fix", width: "w-28" },
    { label: "Open advisory", width: "w-12", hideLabel: true },
  ]);
  const OUTDATED_COLUMNS = Object.freeze([
    { label: "Package" },
    { label: "Current" },
    { label: "Wanted" },
    { label: "Latest" },
    { label: "Type", width: "w-36" },
  ]);
  const DEAD_CODE_COLUMNS = Object.freeze([
    { label: "Symbol" },
    { label: "File" },
    { label: "Confidence", width: "w-24" },
    { label: "Status" },
  ]);

  const scanned = { path: "" };
  let inflight: AsyncGuard | null = null;
  let dependabotInflight: AsyncGuard | null = null;
  let fixInflight: AsyncGuard | null = null;
  /**
   * Guards the sequential step runner. Destroying this component does not
   * abort its in-flight async loops: without a cancellation check between
   * steps, "Run all" kept executing the remaining commands against whatever
   * repository became current after a switch.
   */
  let stepsInflight: AsyncGuard | null = null;

  function beginSteps(): AsyncGuard {
    stepsInflight?.cancel();
    const guard = createAsyncGuard();
    stepsInflight = guard;
    return guard;
  }

  /**
   * A failed scan is recorded in Diagnostics like every other panel failure.
   * The previous report of the same repository stays visible beneath the
   * failure banner; anything else is dropped rather than shown out of context.
   */
  function recordScanFailure(repoPath: string, reason: unknown) {
    errorMsg = reportPanelError("health", reason);
    noteScanFailure(`deps:${repoPath}`, errorMsg);
    held = activeScanBackoff(`deps:${repoPath}`);
    if (!report || reportPath !== repoPath) {
      report = null;
      reportPath = null;
    }
    // A failed scan must not mark the repo as scanned, or the effect above
    // would refuse to rescan it after something changes.
    scanned.path = "";
  }

  /**
   * An automatic scan waiting for this panel to settle (runtime/autoScan.ts).
   * Any scan that starts, a click included, ends the wait.
   */
  let cancelPending: (() => void) | null = null;
  let pending = $state(false);
  function stopPending() {
    cancelPending?.();
    cancelPending = null;
    pending = false;
  }
  onDestroy(stopPending);

  /**
   * `reuse` answers the dependency audit from a result that is still fresh
   * instead of running it again; the code-map queries beside it are cheap and
   * always run. A reused result keeps its original stamp, so reuse never
   * renews itself.
   */
  function cacheFinishedAudit(repoPath: string, deps: DepsHealthReport) {
    const prior = healthCache.get(repoPath);
    healthCache.set(repoPath, {
      deps,
      scannedAtMs: Date.now(),
      dependabot: prior?.dependabot ?? null,
      dependabotCheckedAt: prior?.dependabotCheckedAt ?? null,
      dependabotRequestFailed: prior?.dependabotRequestFailed ?? false,
      codeScanning: prior?.codeScanning ?? null,
      codeScanningCheckedAt: prior?.codeScanningCheckedAt ?? null,
      codeScanningRequestFailed: prior?.codeScanningRequestFailed ?? false,
    });
  }

  async function scan(path?: string, reuse?: { deps: DepsHealthReport; scannedAtMs: number }) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;
    stopPending();
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    held = null;
    errorMsg = null;
    actionError = null;
    // Automatic local scans stay local. GitHub alerts use the GitHub CLI
    // and the network; they run through scanDependabot, not this path.
    const [deps, dead, graph] = await Promise.allSettled([
      reuse
        ? Promise.resolve(reuse.deps)
        : inflightAudits.run(repoPath, () =>
            invoke("cmd_scan_deps_health", { repoPath }).then(parseDepsHealthReport),
          ),
      getDeadSymbols(repoPath),
      getCodeintelStatus(repoPath),
    ]);
    if (!guard.isLive()) {
      // The panel was left, or the repository changed, while this audit ran.
      // What is on screen now is not this scan's to write, but the audit is a
      // finished answer for `repoPath`: keeping it means the return does not
      // run it again.
      if (deps.status === "fulfilled" && !reuse) cacheFinishedAudit(repoPath, deps.value);
      // The repository's record, not this pane's: a failure seen after the
      // pane was left still holds the next automatic start off.
      if (!reuse) {
        if (deps.status === "fulfilled") clearScanFailure(`deps:${repoPath}`);
        else noteScanFailure(`deps:${repoPath}`, formatError(deps.reason));
      }
      return;
    }
    try {
      if (deps.status === "fulfilled") {
        if (!reuse) clearScanFailure(`deps:${repoPath}`);
        report = deps.value;
        reportPath = repoPath;
        // A new scan supersedes whatever a plan was written against.
        plan = null;
        planError = null;
      } else {
        recordScanFailure(repoPath, deps.reason);
      }
      if (dead.status === "fulfilled") {
        deadSymbolsAvailable = dead.value.available;
        deadSymbols = dead.value.available ? dead.value.items : [];
        // `total` counts what the query saw; `items` is what fitted in the
        // budget. Never below the row count, so a backend that reports only
        // `shown` cannot make the heading claim fewer than it lists.
        deadSymbolsTotal = dead.value.available
          ? Math.max(dead.value.total ?? 0, dead.value.items.length)
          : 0;
        deadSymbolsTruncated = dead.value.available && dead.value.truncated === true;
        deadSymbolsIncomplete = dead.value.available ? dead.value.walk_incomplete?.trim() || null : null;
        deadSymbolsReason = dead.value.available
          ? null
          : (dead.value.reason ?? "dead-symbol query unavailable");
      } else {
        deadSymbols = [];
        deadSymbolsAvailable = false;
        deadSymbolsTotal = 0;
        deadSymbolsTruncated = false;
        deadSymbolsIncomplete = null;
        deadSymbolsReason = formatError(dead.reason);
      }
      // An IPC-level failure is folded into the same unavailable shape the
      // command itself uses, so "could not ask" never renders as "asked, and
      // there is no graph".
      codegraphReadError = graph.status === "fulfilled" ? null : formatError(graph.reason);
      codegraph =
        graph.status === "fulfilled"
          ? graph.value
          : {
              available: false,
              db_path: "",
              reason: codegraphReadError,
              source_freshness: unverifiedSourceFreshness("the code graph status could not be read"),
            };
      if (deps.status === "fulfilled") {
        healthCache.set(repoPath, {
          deps: deps.value,
          scannedAtMs: reuse ? reuse.scannedAtMs : Date.now(),
          dependabot,
          dependabotCheckedAt,
          dependabotRequestFailed,
          codeScanning,
          codeScanningCheckedAt,
          codeScanningRequestFailed,
        });
      }
    } catch (err: unknown) {
      recordScanFailure(repoPath, err);
      deadSymbols = [];
      deadSymbolsAvailable = false;
      deadSymbolsTotal = 0;
      deadSymbolsTruncated = false;
      deadSymbolsIncomplete = null;
      deadSymbolsReason = formatError(err);
      codegraphReadError = formatError(err);
      codegraph = {
        available: false,
        db_path: "",
        reason: codegraphReadError,
        source_freshness: unverifiedSourceFreshness("the code graph status could not be read"),
      };
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  /**
   * Preserve the newest explicit GitHub outcome even when the simultaneous
   * local rescan failed. Otherwise an older successful cache entry would
   * reappear on the next tab mount and look newer than the failure.
   */
  function cacheDependabotResult(
    repoPath: string,
    result: DependabotReport,
    checkedAt: number,
    requestFailed: boolean,
    codeScanningResult: CodeScanningReport,
    codeScanningFailed: boolean,
  ) {
    const currentReport = scanned.path === repoPath ? report : null;
    const deps = currentReport ?? healthCache.get(repoPath)?.deps;
    if (!deps) return;
    healthCache.set(repoPath, {
      deps,
      // The audit itself did not rerun, so its stamp stays what it was. Unknown
      // (0) reads as stale and is rescanned on the next visit.
      scannedAtMs: healthCache.get(repoPath)?.scannedAtMs ?? 0,
      dependabot: result,
      dependabotCheckedAt: checkedAt,
      dependabotRequestFailed: requestFailed,
      codeScanning: codeScanningResult,
      codeScanningCheckedAt: checkedAt,
      codeScanningRequestFailed: codeScanningFailed,
    });
  }

  async function scanDependabot(path?: string, options?: { force?: boolean }) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;
    dependabotInflight?.cancel();
    const guard = createAsyncGuard();
    dependabotInflight = guard;
    checkingGithub = true;
    actionError = null;
    dependabotLoadMoreError = null;
    codeScanningLoadMoreError = null;
    try {
      const snapshot = await loadGithubAlerts(repoPath, {
        force: options?.force === true,
      });
      if (!guard.isLive() || $repoStore.currentPath !== repoPath) return;
      dependabot = snapshot.dependabot;
      dependabotCheckedAt = snapshot.checkedAt;
      dependabotRequestFailed = snapshot.dependabotRequestFailed;
      codeScanning = snapshot.codeScanning;
      codeScanningCheckedAt = snapshot.checkedAt;
      codeScanningRequestFailed = snapshot.codeScanningRequestFailed;
      cacheDependabotResult(
        repoPath,
        snapshot.dependabot,
        snapshot.checkedAt,
        snapshot.dependabotRequestFailed,
        snapshot.codeScanning,
        snapshot.codeScanningRequestFailed,
      );
    } finally {
      if (guard.isLive()) checkingGithub = false;
    }
  }

  async function loadMoreDependabotAlerts() {
    const repoPath = $repoStore.currentPath;
    const current = dependabot;
    if (!repoPath || !current || !current.has_more || !current.next_cursor || dependabotLoadingMore) {
      return;
    }
    dependabotLoadingMore = true;
    dependabotLoadMoreError = null;
    try {
      const page = await invoke<DependabotAlertsPage>("cmd_github_dependabot_alerts_page", {
        repoPath,
        cursor: current.next_cursor,
        pageSize: 50,
      });
      if ($repoStore.currentPath !== repoPath || dependabot !== current) return;
      const mergedAlerts = mergeUniqueByKey(current.alerts, page.items, (a) => a.number);
      const next: DependabotReport = {
        ...current,
        alerts: mergedAlerts,
        total_count: page.total_count ?? current.total_count ?? null,
        has_more: page.has_more,
        truncated: page.has_more,
        next_cursor: page.next_cursor ?? null,
      };
      dependabot = next;
      if (page.warning) dependabotLoadMoreError = page.warning;
      if (codeScanning && dependabotCheckedAt !== null) {
        cacheDependabotResult(
          repoPath,
          next,
          dependabotCheckedAt,
          dependabotRequestFailed,
          codeScanning,
          codeScanningRequestFailed,
        );
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) {
        dependabotLoadMoreError = formatError(err);
      }
    } finally {
      dependabotLoadingMore = false;
    }
  }

  async function loadMoreCodeScanningAlerts() {
    const repoPath = $repoStore.currentPath;
    const current = codeScanning;
    if (!repoPath || !current || !current.has_more || !current.next_cursor || codeScanningLoadingMore) {
      return;
    }
    codeScanningLoadingMore = true;
    codeScanningLoadMoreError = null;
    try {
      const page = await invoke<CodeScanningAlertsPage>("cmd_github_code_scanning_alerts_page", {
        repoPath,
        cursor: current.next_cursor,
        pageSize: 50,
      });
      if ($repoStore.currentPath !== repoPath || codeScanning !== current) return;
      const mergedAlerts = mergeUniqueByKey(current.alerts, page.items, (a) => a.number);
      const next: CodeScanningReport = {
        ...current,
        alerts: mergedAlerts,
        total_count: page.total_count ?? current.total_count ?? null,
        has_more: page.has_more,
        truncated: page.has_more,
        next_cursor: page.next_cursor ?? null,
      };
      codeScanning = next;
      if (page.warning) codeScanningLoadMoreError = page.warning;
      if (dependabot && codeScanningCheckedAt !== null) {
        cacheDependabotResult(
          repoPath,
          dependabot,
          codeScanningCheckedAt,
          dependabotRequestFailed,
          next,
          codeScanningRequestFailed,
        );
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) {
        codeScanningLoadMoreError = formatError(err);
      }
    } finally {
      codeScanningLoadingMore = false;
    }
  }

  /** The rendered text behind both "Copy report" and "Fix with MANVI". */
  function renderedReport(): string | null {
    const current = report;
    const repoPath = $repoStore.currentPath;
    if (!current || !repoPath) return null;
    const deadCode =
      deadSymbolsAvailable || deadSymbolsReason != null
        ? {
            available: deadSymbolsAvailable,
            reason: deadSymbolsReason,
            items: deadSymbols,
            total: Math.max(deadSymbolsTotal, deadSymbols.length),
            truncated: deadSymbolsTruncated,
            walk_incomplete: deadSymbolsIncomplete,
          }
        : null;
    const text = formatHealthReport(current, repoPath, dependabot, codeScanning, deadCode);
    const stamps: string[] = [];
    if (dependabot && dependabotCheckedAt !== null) {
      stamps.push(
        `Dependabot checked at: ${dependabotFreshness(dependabotCheckedAt).iso} (result may be cached)`,
      );
    }
    if (codeScanning && codeScanningCheckedAt !== null) {
      stamps.push(
        `Code scanning checked at: ${dependabotFreshness(codeScanningCheckedAt).iso} (result may be cached)`,
      );
    }
    if (stamps.length === 0) return text;
    return `${text}\n${stamps.join("\n")}`;
  }

  const copyFlash = createCopyFlash((value) => (copied = value));
  const planCopyFlash = createCopyFlash((value) => (planCopied = value));

  async function copyReport() {
    const text = renderedReport();
    if (!text) return;
    await copyFlash.copy(text);
  }

  /**
   * Sends the health report through the harness's local-AI plane for a
   * remediation plan.
   */
  async function fixWithManvi() {
    const text = renderedReport();
    if (!text || fixing) return;
    fixInflight?.cancel();
    const guard = createAsyncGuard();
    fixInflight = guard;
    fixing = true;
    planError = null;
    plan = null;
    stepResults = {};
    try {
      const next = await harnessStore.fixHealth($repoStore.currentPath!, text);
      if (!guard.isLive()) return;
      plan = next;
    } catch (err) {
      if (!guard.isLive()) return;
      planError = formatError(err);
    } finally {
      if (guard.isLive()) fixing = false;
    }
  }

  async function runStep(step: RunnablePlanStep, guard: AsyncGuard): Promise<boolean> {
    const repoPath = $repoStore.currentPath;
    if (!step.argv || step.argv.length === 0 || !repoPath) return false;
    const actionLabel = step.command ?? step.text;
    stepResults[step.id] = { running: true };

    try {
      const res = await runManviAction({
        repoPath,
        argv: step.argv,
        actionKind: "health",
        journalKind: "remediation-step",
        label: actionLabel,
      });
      const passed = runPassed(res);
      if (!guard.isLive()) return false;

      stepResults[step.id] = {
        running: false,
        status: passed ? "passed" : "failed",
        // Both streams, kept on timeout, with a clipped tail marked as clipped
        // — this panel previously dropped stdout whenever stderr had anything,
        // and never noted truncation at all.
        detail: formatRunDetail(res),
        summary: formatRunSummary(res),
        duration_ms: res.duration_ms,
      };

      return passed;
    } catch (err) {
      if (!guard.isLive()) return false;
      const msg = formatError(err);
      stepResults[step.id] = {
        running: false,
        status: "failed",
        detail: msg,
      };
      return false;
    }
  }

  async function runAllSteps() {
    if (runningAll) return;
    runningAll = true;
    const guard = beginSteps();
    try {
      for (const step of planSteps) {
        if (!guard.isLive()) break;
        if (step.argv && step.argv.length > 0) {
          const ok = await runStep(step, guard);
          if (!ok) {
            // Stop sequential execution on failure
            break;
          }
        }
      }
    } finally {
      runningAll = false;
    }
  }

  async function copyPlan() {
    if (!plan?.text) return;
    await planCopyFlash.copy(plan.text);
  }

  let agentLauncher = $state<PromptLauncher>("claude");
  let agentAction = $state<HealthAgentAction>("deps");
  let agentLaunching = $state(false);
  let agentPreviewOpen = $state(false);
  let agentCopied = $state(false);
  let agentError = $state<string | null>(null);
  let agentNotice = $state<string | null>(null);
  const agentCopyFlash = createCopyFlash((value) => (agentCopied = value));
  /**
   * The one pending launch, cancelled with the repository it was started for.
   * A prompt built for the previous checkout must never open in the next.
   */
  let agentLaunchController: AbortController | null = null;

  const agentActionLabel = $derived(HEALTH_AGENT_ACTIONS.find((action) => action.id === agentAction)?.label ?? "");
  // Health attaches only what it is already showing: the dependency report
  // and the secrets scan. Coverage and storage are scanned by their own
  // pages; their prompts say nothing was attached instead of Health starting
  // a second, uncancellable scan.
  const agentPrompt = $derived.by(() => {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return "";
    return healthAgentPrompt(
      agentAction,
      repoPath,
      agentAction === "deps" ? renderedReport() : null,
      agentAction === "secrets" ? secretsReport : null,
      agentAction === "secrets" ? envParityReport : null,
    );
  });

  let agentRunButton = $state<HTMLButtonElement | null>(null);
  let fixMenuOpen = $state(false);
  let fixTriggerEl = $state<HTMLButtonElement | undefined>(undefined);

  const fixPopoverOptions = $derived({
    anchor: { kind: "element" as const, element: fixTriggerEl, gap: 4, align: "end" as const },
    inset: 8,
    revision: `${agentPreviewOpen}|${agentLaunching}|${Boolean(agentError)}|${Boolean(agentNotice)}|${Boolean(report)}`,
    dismiss: { inside: "[data-health-fix-popover]", escape: "bubble" as const, scroll: false, resize: true },
    onDismiss: (reason: string) => {
      fixMenuOpen = false;
      if (reason === "escape") restoreFocusTo(fixTriggerEl);
    },
  });

  /**
   * The Secrets section's "Fix with agent". It selects the secrets task and
   * opens the Fix popover with the prompt preview visible rather than
   * launching: the reader sees what will be sent and chooses the agent before
   * anything starts.
   */
  async function sendSecretsToAgent() {
    agentAction = "secrets";
    agentPreviewOpen = true;
    fixMenuOpen = true;
    await tick();
    agentRunButton?.focus();
  }

  $effect(() => {
    void agentPrompt;
    agentCopied = false;
    agentError = null;
  });

  function cancelHealthAgentLaunch() {
    const controller = agentLaunchController;
    agentLaunchController = null;
    controller?.abort();
  }

  async function runHealthAgent() {
    const repoPath = $repoStore.currentPath;
    const text = agentPrompt;
    if (!repoPath || !text || agentLaunching) return;
    const launcher = agentLauncher;
    const controller = new AbortController();
    agentLaunchController = controller;
    agentLaunching = true;
    agentError = null;
    agentNotice = null;
    try {
      const opened = terminalLaunchRequests.request(repoPath, launcher, text, controller.signal);
      // The dock is lazy and only claims a request while visible.
      repoStore.setTerminalOpen(true);
      await opened;
      if (agentLaunchController !== controller) return;
      agentNotice = `${PROVIDER_LABELS[launcher]} session opened in the terminal. Rescan health after it finishes.`;
    } catch (err) {
      if (agentLaunchController !== controller) return;
      agentError = describeFailureText({ verb: "open", object: "the agent session" }, err);
    } finally {
      if (agentLaunchController === controller) agentLaunchController = null;
      agentLaunching = false;
    }
  }

  async function copyHealthAgentPrompt() {
    const text = agentPrompt;
    if (!text) return;
    const ok = await copyText(text);
    if (agentPrompt !== text) return;
    if (ok) {
      agentCopyFlash.flash();
    } else {
      agentError = "Couldn't copy the prompt. Open Preview prompt and copy it from there.";
      agentPreviewOpen = true;
    }
  }

  let aiReady = $derived($aiReadiness.ready);
  let aiTarget = $derived(describeAiTarget($aiReadiness));

  $effect(() => {
    return () => {
      inflight?.cancel();
      dependabotInflight?.cancel();
      fixInflight?.cancel();
      stepsInflight?.cancel();
      cancelHealthAgentLaunch();
      copyFlash.dispose();
      planCopyFlash.dispose();
      agentCopyFlash.dispose();
    };
  });

  /**
   * Brings the panel to the repository that is open now: drops what belongs to
   * the one just left, hydrates what is cached for this one, and starts or
   * schedules its scan.
   *
   * It runs from the store's own subscription, at the moment the repository
   * changes, not from an `$effect`. On CI (Frontend ubuntu, f00a5be) the
   * report's children re-rendered while `report` was already null, inside the
   * `{:else if report}` that should have removed them: `summary.tone` and
   * `report.npm_cli_present` threw, and the throw cut that update short, which
   * is how a repository only passed through could still be scanned. It did
   * not reproduce locally, so the cause is inferred: Svelte applies a write
   * made inside an effect in a later update than the one that rendered the
   * old repository, and this reset was such a write. Here it joins the
   * repository switch's own update.
   */
  function followRepository(path: string | null) {
    if (!path) {
      stopPending();
      inflight?.cancel();
      dependabotInflight?.cancel();
      fixInflight?.cancel();
      stepsInflight?.cancel();
      cancelHealthAgentLaunch();
      untrack(() => {
        fixMenuOpen = false;
        agentNotice = null;
        scanned.path = "";
        secretsReport = null;
        envParityReport = null;
        report = null;
        reportPath = null;
        dependabot = null;
        dependabotCheckedAt = null;
        dependabotRequestFailed = false;
        codeScanning = null;
        codeScanningCheckedAt = null;
        codeScanningRequestFailed = false;
        errorMsg = null;
        actionError = null;
        loading = false;
        checkingGithub = false;
        plan = null;
        planError = null;
      });
      return;
    }
    if (path === scanned.path) return;
    scanned.path = path;
    stopPending();
    // The audit of the repository just left must not land on this one. It is
    // not lost: it caches itself when it finishes (see `scan`).
    inflight?.cancel();
    dependabotInflight?.cancel();
    cancelHealthAgentLaunch();
    untrack(() => {
      fixMenuOpen = false;
      agentNotice = null;
      expandedLists = { ...COLLAPSED_LISTS };
      domainFilter = "all";
      sectionOverrides = {};
    });
    // Hydrate last-known data synchronously so a revisit renders instantly
    // (the placeholder below only fires when there is no cached report).
    const cached = healthCache.get(path);
    const github = githubAlertsCache.get(path);
    untrack(() => {
      checkingGithub = false;
      dependabotLoadingMore = false;
      dependabotLoadMoreError = null;
      codeScanningLoadingMore = false;
      codeScanningLoadMoreError = null;
      // The cancelled scan's `finally` no longer releases this; the next scan
      // to start sets it again.
      loading = false;
      // Nothing said about the repository just left belongs on this one.
      errorMsg = null;
      held = null;
      if (cached) {
        report = cached.deps;
        reportPath = path;
        dependabot = cached.dependabot;
        dependabotCheckedAt = cached.dependabotCheckedAt;
        dependabotRequestFailed = cached.dependabotRequestFailed;
        codeScanning = cached.codeScanning;
        codeScanningCheckedAt = cached.codeScanningCheckedAt;
        codeScanningRequestFailed = cached.codeScanningRequestFailed;
      } else {
        report = null;
        reportPath = null;
        dependabot = null;
        dependabotCheckedAt = null;
        dependabotRequestFailed = false;
        codeScanning = null;
        codeScanningCheckedAt = null;
        codeScanningRequestFailed = false;
        deadSymbols = [];
        deadSymbolsAvailable = false;
        deadSymbolsReason = null;
        deadSymbolsTotal = 0;
        deadSymbolsTruncated = false;
        deadSymbolsIncomplete = null;
        codegraph = null;
        codegraphReadError = null;
      }
      if (github) {
        dependabot = github.dependabot;
        dependabotCheckedAt = github.checkedAt;
        dependabotRequestFailed = github.dependabotRequestFailed;
        codeScanning = github.codeScanning;
        codeScanningCheckedAt = github.checkedAt;
        codeScanningRequestFailed = github.codeScanningRequestFailed;
      }
    });
    // A still-fresh audit is reused and starts nothing. Otherwise the scan
    // waits for the panel to stay put: a visit shorter than the settle pays
    // for no audit, and a failed scan leaves `scanned.path` cleared so the
    // next visit tries again.
    if (cached && !isScanStale(cached.scannedAtMs, Date.now())) {
      untrack(() => void scan(path, { deps: cached.deps, scannedAtMs: cached.scannedAtMs }));
    } else if (inflightAudits.has(path)) {
      // An audit for this repository is already running (this panel was left
      // and reopened): listening to it costs nothing, so it is joined at once.
      untrack(() => void scan(path));
    } else if (activeScanBackoff(`deps:${path}`)) {
      // The last audit failed a moment ago. Starting another would run the same
      // audit into the same failure on every visit, so automatic scanning waits
      // out the interval; the failure is shown, and Scan local retries now.
      untrack(() => {
        held = activeScanBackoff(`deps:${path}`);
        errorMsg = held?.reason ?? null;
      });
    } else {
      untrack(() => {
        pending = true;
        cancelPending = scheduleAutoScan({
          key: `deps:${path}`,
          stillNeeded: () => $currentRepoPath === path,
          run: () => void scan(path),
        });
      });
    }
    // Launch also fetches these; this call joins that in-flight request or
    // hydrates from its cache so opening Health after a warning is not empty.
    if ($interfaceStore.autoScanGithubAlerts && !github) void scanDependabot(path);
  }

  // Declared last: the first call runs synchronously, during this script.
  onDestroy(currentRepoPath.subscribe((path) => untrack(() => followRepository(path))));

  async function openExternal(url: string) {
    // The shared opener throws on failure (no window.open fallback: inside a
    // Tauri webview it can navigate the app shell itself). Surface it
    // in-place on the panel error banner and in the diagnostics ring.
    try {
      await openExternalUrl(url);
    } catch (err) {
      actionError = reportPanelError("health", err);
    }
  }
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden">
  <!-- The local scan failed. When an earlier report of this repository is still
       on screen the banner says so, so its findings are not read as current. -->
  {#snippet scanFailureBanner()}
    <div role="alert" class="gp-notice flex-wrap items-center justify-between" data-tone="danger">
      <span class="min-w-0 wrap-break-word"
        ><span class="font-medium">{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? "")}{report ? ". Showing results from the previous scan." : "."}{#if held}
          <span class="block opacity-80" data-testid="health-backoff">{describeBackoff(held)}</span>{/if}</span
      >
      <span class="flex items-center gap-2 shrink-0">
        <button type="button" onclick={() => scan()} disabled={loading} class="gp-btn" data-size="sm">
          Try again
        </button>
        <button
          type="button"
          onclick={() => window.dispatchEvent(new CustomEvent("waylode:diagnostics"))}
          class="gp-btn"
          data-size="sm"
        >
          Open Diagnostics
        </button>
      </span>
    </div>
  {/snippet}
  {#snippet dependabotRows()}
    {#each keyedList(previewed("dependabot", dependabot?.alerts ?? []), (alert) => `${alert.number}:${alert.package}:${alert.manifest_path}`) as { item: alert, key } (key)}
      {@const where = `${alert.ecosystem}${alert.scope ? ` · ${alert.scope}` : ""}${alert.manifest_path ? ` · ${alert.manifest_path}` : ""}${alert.vulnerable_range ? ` · ${alert.vulnerable_range}` : ""}`}
      <tr class="align-top">
        <td class="px-3 py-1.5">
          <span class="gp-chip" data-kind="label" data-tone={severityTone(alert.severity)}>{severityLabel(alert.severity)}</span>
        </td>
        <td class="px-3 py-1.5">
          <div class="font-mono text-textPrimary truncate" title={alert.package}>{alert.package}</div>
          <div class="text-micro text-textMuted truncate" title={where}>{where}</div>
        </td>
        <td class="px-3 py-1.5 text-textPrimary">
          {alert.title}
          {#if alert.advisory_id || alert.cve_id}
            <div class="text-micro font-mono text-textMuted">
              {[alert.advisory_id, alert.cve_id].filter(Boolean).join(" · ")}
            </div>
          {/if}
        </td>
        <td class="px-3 py-1.5 font-mono text-textMuted">{alert.first_patched || "no fix yet"}</td>
        <td class="px-2 py-1.5">
          {#if alert.url}
            <AlertLinkButton
              url={alert.url}
              label={`Open the Dependabot alert for ${alert.package} on GitHub`}
              onopen={openExternal}
            />
          {/if}
        </td>
      </tr>
    {/each}
  {/snippet}

  {#snippet codeScanningRows()}
    {#each keyedList(previewed("code-scanning", codeScanning?.alerts ?? []), (alert) => `${alert.number}:${alert.rule_id}:${alert.path}:${alert.start_line}`) as { item: alert, key } (key)}
      {@const location = alert.path ? `${alert.path}${alert.start_line > 0 ? `:${alert.start_line}` : ""}` : "—"}
      <tr class="align-top">
        <td class="px-3 py-1.5">
          <span class="gp-chip" data-kind="label" data-tone={severityTone(alert.severity)}>{severityLabel(alert.severity)}</span>
        </td>
        <td class="px-3 py-1.5">
          <div class="font-mono text-textPrimary truncate" title={alert.rule_id || alert.rule_name}>{alert.rule_id || alert.rule_name || "rule"}</div>
          <div class="text-micro text-textMuted">{alert.title}</div>
        </td>
        <td class="px-3 py-1.5 font-mono text-textMuted truncate" title={alert.path ? location : undefined}>{location}</td>
        <td class="px-3 py-1.5 text-textMuted">
          {alert.tool || "—"}{#if alert.tool_version} {alert.tool_version}{/if}
        </td>
        <td class="px-2 py-1.5">
          {#if alert.url}
            <AlertLinkButton
              url={alert.url}
              label={`Open the code scanning alert ${alert.rule_id || alert.rule_name || "rule"} on GitHub`}
              onopen={openExternal}
            />
          {/if}
        </td>
      </tr>
    {/each}
  {/snippet}

  <!-- Rendered by both the load-error branch and the report branch: a failed
       local scan says nothing about GitHub alerts that were fetched fine. -->
  {#snippet githubSections()}
    {#if sectionVisible("dependabot") || sectionVisible("code-scanning")}
      {@render githubFreshness()}
    {/if}
    {#if !dependabot && !codeScanning}
      {#if sectionVisible("dependabot") || sectionVisible("code-scanning")}
        <div role="status" class="gp-notice" data-tone="unknown" data-testid="github-alerts-unchecked">
          <div class="min-w-0 flex-1">
            GitHub Dependabot and Code Scanning are not checked. Use
            <span class="font-medium">Check GitHub alerts</span> above to fetch them — no result has
            been loaded for this repository, which is not the same as there being none.
          </div>
        </div>
      {/if}
    {:else}
      {#if sectionVisible("dependabot")}
        <GithubAlertsSection
          id="dependabot"
          report={dependabot}
          requestFailed={dependabotRequestFailed}
          count={dependabotCount}
          tone={facetTone("dependabot")}
          summaryPresent={hasSummary}
          noun="Dependabot alerts"
          rowCount={dependabot?.alerts.length ?? 0}
          bind:expanded={expandedLists.dependabot}
          hasMore={Boolean(dependabot?.has_more && dependabot?.next_cursor)}
          loadingMore={dependabotLoadingMore}
          loadMoreError={dependabotLoadMoreError}
          onLoadMore={() => void loadMoreDependabotAlerts()}
          onRefreshFromStart={() => void scanDependabot(undefined, { force: true })}
          collapsible={Boolean(shownReport)}
          open={isSectionOpen("dependabot")}
          ontoggle={(next) => setSectionOpen("dependabot", next)}
          columns={DEPENDABOT_COLUMNS}
          row={dependabotRows}
        />
      {/if}
      {#if sectionVisible("code-scanning")}
        <GithubAlertsSection
          id="code-scanning"
          report={codeScanning}
          requestFailed={codeScanningRequestFailed}
          count={codeScanningCount}
          tone={facetTone("code-scanning")}
          summaryPresent={hasSummary}
          noun="code scanning alerts"
          rowCount={codeScanning?.alerts.length ?? 0}
          bind:expanded={expandedLists["code-scanning"]}
          hasMore={Boolean(codeScanning?.has_more && codeScanning?.next_cursor)}
          loadingMore={codeScanningLoadingMore}
          loadMoreError={codeScanningLoadMoreError}
          onLoadMore={() => void loadMoreCodeScanningAlerts()}
          onRefreshFromStart={() => void scanDependabot(undefined, { force: true })}
          collapsible={Boolean(shownReport)}
          open={isSectionOpen("code-scanning")}
          ontoggle={(next) => setSectionOpen("code-scanning", next)}
          columns={CODE_SCANNING_COLUMNS}
          row={codeScanningRows}
        />
      {/if}
    {/if}
  {/snippet}

  <!-- Its own scan, independent of the dependency scan: rendered whether that
       is loading, failed or loaded. A remount between those states joins the
       Kingfisher scan already running rather than starting another. -->
  {#snippet secretsSection()}
    {#if sectionVisible("secrets")}
      <SecretsSection
        bind:report={secretsReport}
        bind:envParityReport={envParityReport}
        tone={facetTone("secrets")}
        summaryPresent={hasSummary}
        onagent={sendSecretsToAgent}
        collapsible={Boolean(shownReport)}
        open={isSectionOpen("secrets")}
        ontoggle={(next) => setSectionOpen("secrets", next)}
      />
    {/if}
  {/snippet}

  <PageHeader title="Health">
    {#snippet meta()}
      <!-- One verdict, from one owner, instead of the five `truncate` spans
           this row used to carry. Those rendered as "58 outd… · Dependabot 0
           … · Code scanning unav…" — the summary was unreadable at exactly
           the moment it mattered, and three of the five were saying "nothing
           to report" at full price. The states that are not findings now live
           in the summary card below, which wraps instead of clipping. -->
      <!-- The tone word, not the whole headline. The summary card repeats the
           headline verbatim about 130px below this, so printing it twice cost
           header width to say nothing new — and it was the long string that
           needed truncating. The card scrolls away and this does not, which is
           what the header badge is for; the full sentence stays on the title. -->
      {#if summary}
        <span
          class="gp-chip shrink-0 first-letter:uppercase"
          data-kind="label"
          data-tone={roleTone(summary.tone)}
          title={summary.headline}
        >{toneLabel(summary.tone)}</span>
      {/if}
    {/snippet}
    {#snippet actions()}
      <button
        type="button"
        onclick={() => scan()}
        disabled={loading}
        class="gp-btn"
        data-size="md"
        title="Rescan local vulnerabilities, updates, and code health"
      >
        <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
        Scan local
      </button>
      {#if report}
        <button
          type="button"
          onclick={copyReport}
          class="gp-icon-btn"
          data-size="md"
          aria-label="Copy report"
          title={copied ? "Copied" : "Copy the full health report as text"}
        >
          {#if copied}
            <Check size={14} class="text-ok" aria-hidden="true" />
          {:else}
            <Clipboard size={14} aria-hidden="true" />
          {/if}
        </button>
        {#if copied}<span role="status" class="sr-only">Health report copied</span>{/if}
      {/if}
      <div class="relative" data-health-fix-popover>
        <button
          type="button"
          bind:this={fixTriggerEl}
          class="gp-btn"
          data-variant="primary"
          data-size="md"
          data-health-fix-trigger
          aria-haspopup="true"
          aria-expanded={fixMenuOpen}
          aria-controls={fixMenuOpen && $repoStore.currentPath ? "health-fix-popover" : undefined}
          disabled={!$repoStore.currentPath}
          onclick={() => (fixMenuOpen = !fixMenuOpen)}
          title="Generate a Manvi remediation plan or send a health task to a coding agent"
        >
          {#if fixing}
            <LoaderCircle size={13} class="animate-spin" />
          {:else}
            <Sparkles size={13} />
          {/if}
          Fix
          <ChevronDown size={12} aria-hidden="true" />
        </button>
      </div>
      <InsightsToolsMenu />
    {/snippet}
  </PageHeader>

  {#if fixMenuOpen && $repoStore.currentPath}
    <div
      id="health-fix-popover"
      use:portal={"body"}
      use:popover={fixPopoverOptions}
      out:popoverExit
      data-health-fix-popover
      data-health-fix-popover-panel
      data-width-cap="anchored popover clamped to the viewport"
      class="fixed gp-menu gp-pop p-3 w-96 max-w-[calc(100vw-16px)] max-h-[calc(100vh-80px)] overflow-y-auto flex flex-col gap-2.5 text-meta font-sans"
      style="z-index: {LAYERS.MENU}"
      role="dialog"
      aria-label="Fix repository health"
    >
      <div class="space-y-1.5">
        <button
          type="button"
          onclick={() => {
            fixMenuOpen = false;
            void fixWithManvi();
          }}
          disabled={!report || fixing}
          class="gp-btn w-full justify-start"
          data-size="md"
          title={aiReady
            ? `Ask ${aiTarget} for a remediation plan`
            : $aiReadiness.target === "cloud" ? $aiReadiness.reason : "Needs a local model server. See Settings → Agents → Local model servers. The exact error is reported if none is running."}
        >
          {#if fixing}
            <LoaderCircle size={13} class="animate-spin" />
            Planning…
          {:else}
            <Sparkles size={13} />
            Generate Manvi plan
          {/if}
        </button>
        <p class="px-0.5 text-micro text-textMuted">
          Creates an interactive step-by-step plan from the current health report.
        </p>
      </div>

      <div class="gp-menu-sep" role="separator"></div>

      <div
        role="group"
        aria-label="Send a health task to a coding agent"
        class="space-y-2"
      >
        <div class="flex items-center gap-1.5 text-textMuted font-medium">
          <Terminal size={13} class="shrink-0" aria-hidden="true" />
          <span>Coding agent</span>
        </div>
        <div class="grid grid-cols-2 gap-2">
          <select aria-label="Health coding agent" bind:value={agentLauncher} class="gp-select w-full min-w-0">
            {#each PROMPT_LAUNCHERS as kind (kind)}<option value={kind}>{PROVIDER_LABELS[kind]}</option>{/each}
          </select>
          <select aria-label="Health agent task" bind:value={agentAction} class="gp-select w-full min-w-0">
            {#each HEALTH_AGENT_ACTIONS as action (action.id)}<option value={action.id}>{action.label}</option>{/each}
          </select>
        </div>
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            bind:this={agentRunButton}
            aria-label={extendVisibleLabel("Run", `${agentActionLabel} in ${PROVIDER_LABELS[agentLauncher]}`)}
            title="Runs in Waylode’s terminal with this repository as the working directory"
            disabled={!agentPrompt || agentLaunching}
            onclick={() => void runHealthAgent()}
          >
            {#if agentLaunching}<LoaderCircle size={12} class="animate-spin" />{:else}<Terminal size={12} />{/if}
            Run
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            title="Copy the prompt for an agent session you already have open"
            aria-label={agentCopied ? extendVisibleLabel("Copied", "health agent prompt") : extendVisibleLabel("Copy prompt", "for health agent")}
            disabled={!agentPrompt}
            onclick={() => void copyHealthAgentPrompt()}
          >
            {#if agentCopied}<Check size={12} />{:else}<Clipboard size={12} />{/if}
            {agentCopied ? "Copied" : "Copy prompt"}
          </button>
          <button
            type="button"
            class="gp-btn ml-auto shrink-0"
            data-size="sm"
            aria-expanded={agentPreviewOpen}
            aria-controls={agentPreviewOpen ? "health-agent-prompt-preview" : undefined}
            onclick={() => (agentPreviewOpen = !agentPreviewOpen)}
          >
            Preview prompt
          </button>
        </div>
        {#if agentPreviewOpen}
          <div id="health-agent-prompt-preview" class="w-full space-y-1.5">
            <p class="text-textMuted">
              {#if agentAction === "deps"}
                {report ? "Attaches the health report shown below." : "No health report is loaded yet; the prompt tells the agent to audit before changing anything."}
              {:else if agentAction === "secrets"}
                {secretsReport ? "Attaches the secrets scan shown below: rule, path, line and location, never a value." : "No secrets scan is loaded yet; the prompt tells the agent to scan before changing anything."}
              {:else}
                Health attaches no snapshot for this task; the prompt tells the agent to measure first.
              {/if}
            </p>
            <textarea
              aria-label="Health agent prompt"
              readonly
              value={agentPrompt}
              spellcheck={false}
              class="gp-field gp-field-multi h-48 w-full resize-y p-3 font-mono text-meta leading-relaxed"
            ></textarea>
          </div>
        {/if}
        {#if agentLaunching}<p role="status" class="w-full text-textMuted">Opening agent terminal…</p>{/if}
        {#if agentCopied}<p role="status" class="sr-only">Health agent prompt copied</p>{/if}
        {#if agentError}
          <div role="alert" class="gp-notice w-full" data-tone="danger">
            <div class="min-w-0 flex-1">{agentError}</div>
          </div>
        {/if}
        {#if agentNotice}<p role="status" class="w-full text-textMuted">{agentNotice}</p>{/if}
      </div>
    </div>
  {/if}

  <!-- Compact GitHub alerts strip combining the freshness/permission disclosure
       with the Check GitHub alerts trigger. Rendered directly above the
       GitHub Dependabot and Code Scanning sections whenever they appear, and
       once in loading/empty states so the permission note and refresh control
       stay reachable without duplicating #dependabot-permission-note. -->
  {#snippet githubFreshness()}
    <div
      data-health-github-strip
      class="flex flex-wrap items-start justify-between gap-2 rounded-xl border border-edge bg-surface px-3 py-1.5 text-meta text-textMuted"
    >
      <details
        data-health-github-freshness
        class="min-w-0 flex-1 py-0.5"
      >
        <!-- `role="status"` belongs on the text, not on the `<summary>`: a
             summary is an interactive disclosure control and cannot also be a
             live region. The freshness is what re-announces after a check. -->
        <summary class="cursor-pointer select-none">
          <span role="status">
            {#if displayedGithubFreshness}
              GitHub alerts · last checked
              <time datetime={displayedGithubFreshness.iso}>{displayedGithubFreshness.label}</time>
              · may be cached
            {:else}
              GitHub alerts · no result loaded for this repository
            {/if}
          </span>
        </summary>
        <p id="dependabot-permission-note" class="pt-2 leading-relaxed">
          GitHub alerts are checked when Waylode starts and when this repository
          opens, unless turned off in Settings → Analysis. The check uses the GitHub CLI,
          its credentials, and the network to fetch Dependabot and code scanning alerts.
          Critical and high findings raise a warning.
        </p>
      </details>
      <button
        type="button"
        aria-describedby="dependabot-permission-note"
        onclick={() => scanDependabot(undefined, { force: true })}
        disabled={checkingGithub}
        class="gp-btn shrink-0"
        data-size="sm"
        title="Use the GitHub CLI, its credentials, and the network to check Dependabot and code scanning alerts"
      >
        <ShieldAlert size={13} class={checkingGithub ? "animate-pulse" : ""} />
        {checkingGithub ? "Checking GitHub…" : "Check GitHub alerts"}
      </button>
    </div>
  {/snippet}

  <PageBody>
    {#if !shownReport && !errorMsg}
      {@render githubFreshness()}
    {/if}
    <!-- Non-fatal action failures render ahead of the state chain so they stay
         visible in every state instead of shadowing (or being shadowed by) the
         load-error branch. Same shape as GitHubPanel's actionError banner. -->
    {#if actionError}
      <div role="status" class="gp-notice" data-tone="warn">
        <div class="min-w-0 flex-1">{actionError}</div>
      </div>
    {/if}
    {#if (loading || pending) && !shownReport}
      <div class="space-y-4">
        <div class="grid grid-cols-1 @2xl:grid-cols-3 gap-3">
          <Skeleton variant="card" count={3} />
        </div>
        <div class="space-y-2 pt-2">
          <Skeleton variant="text" count={4} height="2rem" />
        </div>
      </div>
      {@render secretsSection()}
    {:else if errorMsg && !shownReport}
      {@render scanFailureBanner()}
      {@render githubSections()}
      {@render secretsSection()}
    {:else if shownReport}
      {#if errorMsg}
        {@render scanFailureBanner()}
      {/if}
      {#if summary}
        <HealthSection id="summary">
          <HealthSummaryCard {summary} rendered={renderedSections} onjump={handleSummaryJump} />
        </HealthSection>
      {/if}
      <div class="flex flex-wrap items-center justify-between gap-2" data-health-filter-bar>
        <div class="gp-segmented flex-wrap" role="group" aria-label="Filter health sections by domain">
          {#each HEALTH_DOMAINS as domain (domain.id)}
            <button
              type="button"
              aria-pressed={domainFilter === domain.id}
              data-active={domainFilter === domain.id ? "true" : "false"}
              data-health-domain-filter={domain.id}
              class="gp-seg-btn"
              onclick={() => selectDomainFilter(domain.id)}
            >{domain.label}</button>
          {/each}
        </div>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          data-health-collapse-toggle
          disabled={!anyVisibleCollapsed && !anyVisibleClearExpanded}
          onclick={toggleExpandCollapseAll}
        >
          {anyVisibleCollapsed ? "Expand all" : "Collapse clear"}
        </button>
      </div>

      {#if planError}
        <div role="alert" class="gp-notice" data-tone="danger">
          <div class="min-w-0 flex-1">
            <span class="font-medium">{PLAN_FAILED}</span>
            {planError}
          </div>
        </div>
      {/if}

      {#if plan || fixing}
        <HealthSection id="plan">
          {#snippet actions()}
            <div class="flex items-center gap-2">
              {#if plan}
                {#if planSteps.some((s) => s.argv)}
                  <button
                    type="button"
                    onclick={runAllSteps}
                    disabled={runningAll || Object.values(stepResults).some((r) => r.running)}
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    title="Run every executable plan step, one after another"
                  >
                    {#if runningAll}
                      <LoaderCircle size={12} class="animate-spin" />
                      <span>Running all…</span>
                    {:else}
                      <Play size={12} />
                      <span>Run all steps</span>
                    {/if}
                  </button>
                {/if}
                <button
                  type="button"
                  onclick={() => repoStore.setTerminalOpen(true)}
                  class="gp-btn"
                  data-size="sm"
                  title="Open the terminal below this panel, so the plan stays on screen while you run it"
                >
                  <Terminal size={12} />
                  <span>Terminal</span>
                </button>
                <button type="button" onclick={copyPlan} class="gp-btn" data-size="sm" title="Copy the remediation plan">
                  <Clipboard size={12} />
                  {planCopied ? "Copied" : "Copy plan"}
                </button>
              {/if}
            </div>
          {/snippet}
          <div class="space-y-3 rounded-2xl border border-accent/35 bg-surface shadow-card p-4">
            {#if fixing && !plan}
              <div class="space-y-2 py-2">
                <p class="text-textMuted">Sending the health report to {aiTarget}…</p>
                <Skeleton variant="text" count={3} height="1.25rem" />
              </div>
            {:else if plan}
              <p class="text-meta text-textMuted font-mono truncate">
                {plan.model} @ {plan.base_url} · {plan.elapsed_ms} ms
              </p>
              {#each keyedList(plan.warnings, (warning) => warning) as { item: warning, key } (key)}
                <div class="text-warn leading-relaxed">{warning}</div>
              {/each}

              {#if planSteps.length > 0}
                <div class="space-y-2.5 pt-1">
                  {#each planSteps as step (step.id)}
                    {@const res = stepResults[step.id]}
                    <div class="p-3 rounded-xl border border-edge bg-background/60 space-y-2">
                      <div class="flex items-start justify-between gap-2">
                        <div class="space-y-1 min-w-0">
                          <div class="flex items-center gap-2">
                            {#if step.number !== null}
                              <span class="gp-chip" data-kind="count" data-tone="accent">{step.number}</span>
                            {/if}
                            <span class="font-medium text-textPrimary text-xs">{step.text}</span>
                          </div>
                        </div>

                        {#if step.argv}
                          <button
                            type="button"
                            onclick={() => void runStep(step, beginSteps())}
                            disabled={res?.running || runningAll}
                            class="gp-btn shrink-0"
                            data-size="sm"
                            title="Run this command step directly"
                          >
                            {#if res?.running}
                              <LoaderCircle size={12} class="animate-spin text-accent" />
                              <span>Running…</span>
                            {:else if res?.status === "passed"}
                              <Check size={12} class="text-ok" />
                              <span>Run again</span>
                            {:else if res?.status === "failed"}
                              <Play size={12} class="text-danger" />
                              <span>Try again</span>
                            {:else}
                              <Play size={12} class="text-accent" />
                              <span>Run</span>
                            {/if}
                          </button>
                        {/if}
                      </div>

                      {#if step.command}
                        <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg bg-surface border border-edge font-mono text-meta">
                          <span class="text-textPrimary truncate">{step.command}</span>
                          {#if res?.status}
                            <span class="gp-chip shrink-0" data-kind="label" data-tone={res.status === "passed" ? "ok" : "danger"}>
                              {res.status} {res.duration_ms ? `(${res.duration_ms}ms)` : ""}
                            </span>
                          {/if}
                        </div>
                      {/if}

                      {#if step.error}
                        <div class="text-micro text-warn">
                          {step.error}
                        </div>
                      {/if}

                      {#if res?.detail}
                        <div class="p-2 rounded bg-surface/80 border border-edgeSoft font-mono text-micro text-textMuted whitespace-pre-wrap max-h-32 overflow-y-auto">
                          {res.detail}
                        </div>
                      {/if}
                    </div>
                  {/each}
                </div>
              {:else}
                <MarkdownBody source={plan.text} class="text-textSecondary select-text" />
              {/if}

              <p class="pt-2 text-textMuted text-meta">
                Review each remediation step. Run commands individually or execute all sequentially.
              </p>
            {/if}
          </div>
        </HealthSection>
      {/if}

      {#if sectionVisible("vulnerabilities")}
      <HealthSection
        id="vulnerabilities"
        count={vulnerabilityCount}
        tone={facetTone("vulnerabilities")}
        collapsible
        open={isSectionOpen("vulnerabilities")}
        ontoggle={(next) => setSectionOpen("vulnerabilities", next)}
        summaryPresent={hasSummary}
      >
        {#snippet actions()}
          <div class="gp-segmented" role="group" aria-label="Vulnerability scope">
            <button
              type="button"
              aria-pressed={filter === "all"}
              data-active={filter === "all" ? "true" : "false"}
              class="gp-seg-btn"
              onclick={() => (filter = "all")}
            >All</button>
            <button
              type="button"
              aria-pressed={filter === "direct"}
              data-active={filter === "direct" ? "true" : "false"}
              class="gp-seg-btn"
              onclick={() => (filter = "direct")}
            >Direct</button>
          </div>
        {/snippet}
        {#if auditCensus}
          <p class="text-textMuted" data-testid="audit-coverage">{auditCensus}.</p>
        {/if}
        {#if !shownReport.npm_cli_present && shownReport.manifests.length > 0}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">Install npm on PATH to run <span class="font-mono">npm audit</span> against this lockfile. Waylode does not apply <span class="font-mono">npm audit fix</span>.</div>
          </div>
        {:else if visibleVulns.length === 0}
          {#if shownReport.audit.total !== 0}
            <p class="text-textMuted">{vulnerabilityEmptyMessage(filter, vulnerabilitiesCapped)}</p>
          {:else if auditComplete}
            <EmptyState icon={ShieldCheck} title="No vulnerabilities found by completed local audits." compact />
          {:else}
            <!-- An audit that did not finish, or never ran, is not "none": the
                 unknown tone is drawn dashed so it cannot pass for a clean one. -->
            <div role="status" class="gp-notice" data-tone="unknown">
              <div class="min-w-0 flex-1">
                {auditsRan
                  ? `Local audit incomplete${gap ? ` (${gap})` : ""}; no all-clear is available.`
                  : `Local audit did not run${gap ? ` (${gap})` : ""}.`}
              </div>
            </div>
          {/if}
        {:else}
          <HealthTable caption="Known vulnerabilities in this repository's dependencies" columns={VULNERABILITY_COLUMNS}>
            {#each keyedList(previewed("vulnerabilities", visibleVulns), (vuln) => `${vuln.ecosystem}:${vuln.name}:${vuln.range}:${vuln.title}`) as { item: vuln, key } (key)}
              {@const vulnWhere = `${vuln.ecosystem}${vuln.is_direct ? " · direct" : " · transitive"}${vuln.range ? ` · ${vuln.range}` : ""}`}
              <tr class="align-top">
                <td class="px-3 py-1.5">
                  <span class="gp-chip" data-kind="label" data-tone={severityTone(vuln.severity)}>{severityLabel(vuln.severity)}</span>
                </td>
                <td class="px-3 py-1.5">
                  <div class="font-mono text-textPrimary truncate" title={vuln.name}>{vuln.name}</div>
                  <div class="text-micro text-textMuted truncate" title={vulnWhere}>{vulnWhere}</div>
                </td>
                <td class="px-3 py-1.5 text-textPrimary">{vuln.title}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{vuln.fix_available}</td>
                <td class="px-2 py-1.5">
                  {#if vuln.url}
                    <AlertLinkButton
                      url={vuln.url}
                      label={`Open the advisory for ${vuln.name}`}
                      onopen={openExternal}
                    />
                  {/if}
                </td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle
            total={visibleVulns.length}
            noun="vulnerabilities"
            bind:expanded={expandedLists.vulnerabilities}
          />
        {/if}
      </HealthSection>
      {/if}

      {@render githubSections()}
      {@render secretsSection()}

      {#if sectionVisible("issues")}
      <HealthSection
        id="issues"
        count={issuesCount}
        tone={facetTone("issues")}
        summaryPresent={hasSummary}
        collapsible
        open={isSectionOpen("issues")}
        ontoggle={(next) => setSectionOpen("issues", next)}
      >
        {#if shownReport.issues.length === 0}
          <EmptyState icon={ShieldCheck} title="No repository configuration issues were reported by this scan." compact />
        {:else}
          <div class="space-y-1.5">
            {#each keyedList(previewed("issues", shownReport.issues), (issue) => `${issue.code}:${issue.path ?? ""}:${issue.message}`) as { item: issue, key } (key)}
              <div class="gp-notice flex-col" data-tone={issueNoticeTone(issue.severity)}>
                <div class="flex items-center gap-2 min-w-0 w-full">
                  <TriangleAlert size={12} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
                  <span class="font-medium text-micro shrink-0">{severityLabel(issue.severity)}</span>
                  <!-- A flex item has to be allowed to shrink before `truncate`
                       can clip it; without `min-w-0` it sizes to its content. -->
                  <span class="font-mono text-micro opacity-70 truncate min-w-0">{issue.code}</span>
                  {#if issue.path}
                    <span class="font-mono truncate opacity-70 min-w-0">{issue.path}</span>
                  {/if}
                </div>
                <p class="w-full min-w-0 leading-relaxed [overflow-wrap:anywhere]">{issue.message}</p>
              </div>
            {/each}
          </div>
          <ListPreviewToggle total={shownReport.issues.length} noun="issues" bind:expanded={expandedLists.issues} />
        {/if}
      </HealthSection>
      {/if}

      {#if sectionVisible("outdated")}
      <HealthSection
        id="outdated"
        count={outdatedCount}
        tone={facetTone("outdated")}
        summaryPresent={hasSummary}
        collapsible
        open={isSectionOpen("outdated")}
        ontoggle={(next) => setSectionOpen("outdated", next)}
      >
        {#if shownReport.outdated.length === 0}
          {#if shownReport.npm_cli_present}
            <EmptyState icon={Package} title="No outdated npm packages reported." compact />
          {:else}
            <div role="status" class="gp-notice" data-tone="unknown">
              <div class="min-w-0 flex-1">Outdated checks need npm on PATH.</div>
            </div>
          {/if}
        {:else}
          <HealthTable caption="npm packages behind their latest published release" columns={OUTDATED_COLUMNS}>
            {#each keyedList(previewed("outdated", shownReport.outdated), (pkg) => `${pkg.location}:${pkg.name}:${pkg.current}`) as { item: pkg, key } (key)}
              {@const kind = updateKind(pkg.current, pkg.latest)}
              <tr>
                <td class="px-3 py-1.5 font-mono text-textPrimary truncate" title={pkg.name}>{pkg.name}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{pkg.current}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{pkg.wanted}</td>
                <td class="px-3 py-1.5 font-mono {updateKindTextClass(kind)}">
                  {pkg.latest}
                  <span class="text-micro ml-1">{kind}</span>
                </td>
                <td class="px-3 py-1.5 text-textMuted">{pkg.dep_type || "—"}</td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle
            total={shownReport.outdated.length}
            noun="outdated packages"
            bind:expanded={expandedLists.outdated}
          />
        {/if}
      </HealthSection>
      {/if}

      {#if sectionVisible("packages")}
      <HealthSection
        id="packages"
        collapsible
        open={isSectionOpen("packages")}
        ontoggle={(next) => setSectionOpen("packages", next)}
      >
        {#snippet actions()}
          <!-- The toolchain the local scan actually used. It sat between the
               header buttons, where it wrapped to a second line and read as a
               control; it is evidence about this scan, so it belongs beside
               the manifests it was run against. -->
          <!-- Optional chaining, not the branch's narrowing: a snippet is
               compiled as its own function, so `report` is not narrowed here
               even though the branch that declares it has checked. -->
          <span class="text-meta text-textMuted font-mono">
            {shownReport?.node_version ? `node ${shownReport.node_version}` : "node —"}
            ·
            {shownReport?.npm_version ? `npm ${shownReport.npm_version}` : "npm —"}
          </span>
        {/snippet}
        {#if shownReport.manifests.length === 0}
          <EmptyState
            icon={Package}
            title="No package.json found"
            hint="Other ecosystems are listed below when detected."
            compact
          />
        {:else}
          <div class="grid gap-2 @2xl:grid-cols-2">
            {#each keyedList(previewed("packages", shownReport.manifests), (pkg) => pkg.path) as { item: pkg, key } (key)}
              <!-- Grid items default to `min-width: auto`, so a long manifest
                   path widens its column instead of wrapping inside it. -->
              <div class="p-3.5 rounded-2xl border border-edge bg-surface shadow-card min-w-0 [overflow-wrap:anywhere]">
                <div class="flex items-center gap-2 text-textPrimary font-medium">
                  <Package size={13} class="text-accent shrink-0" aria-hidden="true" />
                  <span class="truncate">{pkg.name || pkg.path}</span>
                  {#if pkg.version}
                    <span class="font-mono text-textMuted font-normal">{pkg.version}</span>
                  {/if}
                  {#if pkg.private}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">private</span>
                  {/if}
                </div>
                <div class="mt-1.5 text-meta text-textMuted font-mono space-y-0.5">
                  <div>{pkg.path} · {pkg.package_manager}{pkg.lockfile ? ` · ${pkg.lockfile}` : ""}</div>
                  <div>
                    {pkg.dep_count} deps · {pkg.dev_dep_count} dev
                    {#if pkg.has_workspaces} · workspaces{/if}
                    {#if pkg.license} · {pkg.license}{/if}
                  </div>
                  {#if pkg.engines_node}
                    <div>engines.node {pkg.engines_node}</div>
                  {/if}
                  {#if pkg.lifecycle_scripts.length > 0}
                    <div class="text-warn">scripts: {pkg.lifecycle_scripts.join(", ")}</div>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
          <ListPreviewToggle
            total={shownReport.manifests.length}
            noun="package manifests"
            bind:expanded={expandedLists.packages}
          />
        {/if}
        {#if shownReport.ecosystems.length > 0}
          <!-- One row per family, as a definition list rather than a prose run.
               These used to render as family + note + a comma-joined path list
               in a single wrapping paragraph, so a repository with four Rust
               crates produced three lines of run-together file paths with no
               structure to scan. -->
          <dl class="pt-1 space-y-1.5">
            {#each keyedList(previewed("ecosystems", shownReport.ecosystems), (eco) => eco.family) as { item: eco, key } (key)}
              {@const shown = eco.manifests.slice(0, 4)}
              {@const seen = ecosystemArtifactTotal(eco)}
              <!-- `minmax(0,1fr)`, not `1fr`: a grid track's default minimum is
                   its content's min-content width, so one unbreakable artifact
                   path pushes the column — and the page — wider than the pane. -->
              <div class="grid grid-cols-[6rem_minmax(0,1fr)] gap-x-3 gap-y-0.5 items-baseline">
                <dt class="text-textPrimary font-medium truncate">{eco.family}</dt>
                <dd class="text-textMuted min-w-0">
                  <div>{eco.note}</div>
                  <ul class="mt-0.5 flex flex-wrap gap-x-2 gap-y-0.5 font-mono text-micro opacity-70 [overflow-wrap:anywhere]">
                    {#each keyedList(shown, (path) => path) as { item: path, key: pathKey } (pathKey)}
                      <li class="min-w-0 max-w-full">{path}</li>
                    {/each}
                    {#if seen > shown.length}
                      <li class="text-warn">+{seen - shown.length} more</li>
                    {/if}
                  </ul>
                </dd>
              </div>
            {/each}
          </dl>
          <ListPreviewToggle
            total={shownReport.ecosystems.length}
            noun="ecosystems"
            bind:expanded={expandedLists.ecosystems}
          />
        {/if}
      </HealthSection>
      {/if}

      <!-- Stated whether or not there is anything to show. Impact edges,
           symbol search and the dead-code table all go quiet without a code
           map, and this is the only thing that says which kind of quiet
           it is. -->
      {#if sectionVisible("code-graph")}
      <HealthSection
        id="code-graph"
        tone={codegraph?.available ? "clear" : "unknown"}
        collapsible
        open={isSectionOpen("code-graph")}
        ontoggle={(next) => setSectionOpen("code-graph", next)}
      >
        {#if codegraph?.available}
          <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card">
            <div class="grid grid-cols-3 gap-2 text-center">
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_files ?? "—"}</div>
                <div class="gp-label">Files</div>
              </div>
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_symbols ?? "—"}</div>
                <div class="gp-label">Symbols</div>
              </div>
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_edges ?? "—"}</div>
                <div class="gp-label">Edges</div>
              </div>
            </div>
            <p class="mt-2 text-meta text-textMuted">
              Agents query this map for symbol search, impact, traces and dead symbols. A dash means that count was
              not stored, not that it is zero.
            </p>
          </div>
        {:else if codegraph}
          {#if codegraphReadError}
            <div role="status" class="gp-notice" data-tone="unknown">
              <div class="min-w-0 flex-1">
                Couldn't read the code map status: {codegraphReadError}. That is not the same as
                there being no code map.
              </div>
            </div>
          {:else}
            <MissingToolNotice
              repoPath={$currentRepoPath}
              graph={codegraph}
              reason={codegraph.reason}
              feature="impact edges, symbol search and dead-code detection"
              onBuilt={() => void scan()}
            />
          {/if}
        {:else}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">Code map status has not been read for this repository.</div>
          </div>
        {/if}
      </HealthSection>
      {/if}

      {#if sectionVisible("dead-code")}
      <HealthSection
        id="dead-code"
        count={deadSymbols.length > 0 ? deadCodeCount : null}
        tone={facetTone("dead-code")}
        summaryPresent={hasSummary}
        caveat={deadCodeCaveat}
        collapsible
        open={isSectionOpen("dead-code")}
        ontoggle={(next) => setSectionOpen("dead-code", next)}
      >
        {#if codegraph?.available && !deadSymbolsAvailable}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">
              Dead-code check couldn't run{#if deadSymbolsReason}: {deadSymbolsReason}{/if}.
              That is not the same as finding no unreferenced symbols.
            </div>
          </div>
        {:else if deadSymbolsAvailable && deadSymbols.length === 0 && !deadSymbolsIncomplete}
          {#if deadSymbolsTruncated}
            <div role="status" class="gp-notice" data-tone="warn">
              <div class="min-w-0 flex-1">
                The dead-symbol query stopped at its token budget before returning anything; this is not an all-clear.
              </div>
            </div>
          {:else}
            <EmptyState icon={Code} title="No dead-code candidates in the indexed graph." compact />
          {/if}
        {:else if deadSymbolsAvailable && deadSymbols.length > 0}
          <HealthTable caption="Symbols the code map found no reference to" columns={DEAD_CODE_COLUMNS}>
            {#each keyedList(previewed("dead-code", deadSymbols), (sym) => `${sym.file_path}:${sym.symbol_name}`) as { item: sym, key } (key)}
              <tr>
                <td class="px-3 py-1.5 font-mono text-textPrimary font-medium truncate" title={sym.symbol_name}>{sym.symbol_name}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted truncate" title={sym.file_path}>{sym.file_path}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{(sym.confidence * 100).toFixed(0)}%</td>
                <td class="px-3 py-1.5 text-textMuted">
                  {#if sym.is_exempt}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">
                      Exempt{sym.exemption_reason ? `: ${sym.exemption_reason}` : ""}
                    </span>
                  {:else}
                    <span class="gp-chip" data-kind="label" data-tone="warn">
                      {formatDeadCodeStatus(sym)}
                    </span>
                  {/if}
                </td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle
            total={deadSymbols.length}
            noun="candidates"
            bind:expanded={expandedLists["dead-code"]}
          />
        {:else if codegraph && !codegraph.available && !codegraphReadError}
          <p class="text-meta text-textMuted" data-testid="dead-code-needs-map">
            Dead-code detection requires a code map — set up or build the code map above.
          </p>
        {:else}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">No dead-code result for this repository yet.</div>
          </div>
        {/if}
      </HealthSection>
      {/if}
    {:else}
      <EmptyState icon={FolderOpen} title="Open a repository to scan dependency health" />
    {/if}
  </PageBody>
</div>
