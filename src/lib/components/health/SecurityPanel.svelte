<script lang="ts">
  import { onDestroy, tick, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { describeBackoff } from "../../runtime/autoScan";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import {
    ShieldAlert,
    RefreshCw,
    Clipboard,
    LoaderCircle,
    Sparkles,
    Play,
    Check,
    Terminal,
    FolderOpen,
    ShieldCheck,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import {
    harnessStore,
    aiReadiness,
    describeAiTarget,
    type AiGeneration,
  } from "../../stores/harnessStore";
  import { copyText, createCopyFlash } from "../../desktop/clipboard";
  import { coverageGap, formatHealthReport } from "../../health/report";
  import { githubAlertsCache } from "../../health/githubAlerts";
  import {
    dependabotFreshness,
    healthScanStore,
  } from "../../health/scanStore";
  import { buildRunnablePlanSteps, type RunnablePlanStep } from "../../terminal/tokenize";
  import { PROMPT_LAUNCHERS, terminalLaunchRequests, type PromptLauncher } from "../../terminal/launchRequests";
  import { PROVIDER_LABELS } from "../../workbench/taskHandoff";
  import { HEALTH_AGENT_ACTIONS, healthAgentPrompt, type HealthAgentAction } from "../../health/agentPrompts";
  import type { Vulnerability } from "../../health/types";
  import {
    dependabotBadgeClass as badgeClassFor,
    formatAuditCoverage,
    severityLabel,
    toneLabel,
  } from "../../health/format";
  import { roleTone, severityTone } from "./tone";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import EmptyState from "../EmptyState.svelte";
  import PageHeader from "../PageHeader.svelte";
  import { summarizeHealth, type HealthSummary, type HealthTone } from "../../health/summary";
  import PageBody from "../PageBody.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import type { SecretsReport } from "../../secrets/types";
  import { vulnerabilityEmptyMessage, type SectionCount } from "../../health/counts";
  import { withoutTrailingPeriod } from "../../format";
  import { keyedList } from "../../ui/eachKeys";
  import HealthSection from "./HealthSection.svelte";
  import HealthTable from "./HealthTable.svelte";
  import HealthSummaryCard from "./HealthSummaryCard.svelte";
  import GithubAlertsSection from "./GithubAlertsSection.svelte";
  import AlertLinkButton from "./AlertLinkButton.svelte";
  import SecretsSection from "./SecretsSection.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import { runManviAction } from "../../terminal/manviAction";
  import { formatError } from "../../ui/formatError";
  import {
    formatRunDetail,
    formatRunSummary,
    runPassed,
  } from "../../terminal/runResult";
  import { reportPanelError } from "../../diagnostics/report";
  import Skeleton from "../Skeleton.svelte";

  const SCAN_FAILED = describeFailure({ verb: "scan", object: "this repository" }, "").headline;
  const PLAN_FAILED = describeFailure({ verb: "plan", object: "the fix with Manvi" }, "").headline;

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

  const COLLAPSED_LISTS = {
    vulnerabilities: false,
    dependabot: false,
    "code-scanning": false,
  };
  type PreviewedList = keyof typeof COLLAPSED_LISTS;
  let expandedLists = $state({ ...COLLAPSED_LISTS });
  function previewed<T>(list: PreviewedList, rows: readonly T[]): T[] {
    return previewSlice(rows, expandedLists[list], LIST_PREVIEW_ROWS);
  }

  let filter = $state<"all" | "direct">("all");
  let actionError = $state<string | null>(null);
  let secretsReport = $state<SecretsReport | null>(null);

  let copied = $state(false);
  let fixing = $state(false);
  let plan = $state<AiGeneration | null>(null);
  let planError = $state<string | null>(null);
  let planCopied = $state(false);
  let runningAll = $state(false);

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
        detail?: string;
        summary?: string;
        duration_ms?: number;
      }
    >
  >({});

  let report = $derived($healthScanStore.report);
  let reportPath = $derived($healthScanStore.reportPath);
  let loading = $derived($healthScanStore.loading);
  let pending = $derived($healthScanStore.pending);
  let errorMsg = $derived($healthScanStore.errorMsg);
  let held = $derived($healthScanStore.held);
  let dependabot = $derived($healthScanStore.dependabot);
  let dependabotCheckedAt = $derived($healthScanStore.dependabotCheckedAt);
  let dependabotRequestFailed = $derived($healthScanStore.dependabotRequestFailed);
  let codeScanning = $derived($healthScanStore.codeScanning);
  let codeScanningCheckedAt = $derived($healthScanStore.codeScanningCheckedAt);
  let codeScanningRequestFailed = $derived($healthScanStore.codeScanningRequestFailed);
  let checkingGithub = $derived($healthScanStore.checkingGithub);

  let shownReport = $derived(report && reportPath === $currentRepoPath ? report : null);

  let visibleVulns = $derived.by(() => {
    const current = report;
    if (!current) return [] as Vulnerability[];
    if (filter === "direct") {
      return current.vulnerabilities.filter((v) => v.is_direct);
    }
    return current.vulnerabilities;
  });

  let gap = $derived(report ? coverageGap(report) : null);
  let auditComplete = $derived(report?.audit_complete === true);
  let auditCensus = $derived(formatAuditCoverage(report?.audit_coverage));
  let auditsRan = $derived((report?.scanners_ran ?? []).length > 0);

  let openDependabotCount = $derived(
    dependabot?.available ? dependabot.alerts.length : 0,
  );
  let dependabotBadgeClass = $derived(
    dependabot?.available ? badgeClassFor(dependabot.alerts) : "",
  );
  let displayedDependabotFreshness = $derived(
    dependabotCheckedAt === null ? null : dependabotFreshness(dependabotCheckedAt),
  );
  let openCodeScanningCount = $derived(
    codeScanning?.available ? codeScanning.alerts.length : 0,
  );
  let codeScanningBadgeClass = $derived(
    codeScanning?.available ? badgeClassFor(codeScanning.alerts) : "",
  );
  let displayedCodeScanningFreshness = $derived(
    codeScanningCheckedAt === null ? null : dependabotFreshness(codeScanningCheckedAt),
  );
  let displayedGithubFreshness = $derived(
    displayedDependabotFreshness ?? displayedCodeScanningFreshness,
  );

  let vulnerabilitiesTotal = $derived(
    report ? Math.max(report.audit.total, report.vulnerabilities.length) : 0,
  );
  let vulnerabilitiesCapped = $derived(
    report ? vulnerabilitiesTotal > report.vulnerabilities.length : false,
  );

  let summary = $derived.by<HealthSummary | null>(() => {
    const current = report;
    if (!current) return null;
    return summarizeHealth({
      report: current,
      dependabot,
      codeScanning,
      codegraph: $healthScanStore.codegraph,
      deadCode:
        $healthScanStore.deadSymbolsAvailable || $healthScanStore.deadSymbolsReason != null
          ? {
              available: $healthScanStore.deadSymbolsAvailable,
              reason: $healthScanStore.deadSymbolsReason,
              total: Math.max($healthScanStore.deadSymbolsTotal, $healthScanStore.deadSymbols.length),
              shown: $healthScanStore.deadSymbols.length,
              truncated: $healthScanStore.deadSymbolsTruncated,
              walkIncomplete: $healthScanStore.deadSymbolsIncomplete,
            }
          : null,
      secrets: secretsReport,
    });
  });

  let facetById = $derived.by(
    () => new Map((summary?.facets ?? []).map((facet) => [facet.id, facet])),
  );

  function facetTone(id: string): HealthTone | null {
    return facetById.get(id)?.tone ?? null;
  }

  let renderedSections = $derived.by(() => {
    const ids = new Set<string>();
    if (!report) return ids;
    ids.add("summary");
    if (plan || fixing) ids.add("plan");
    for (const id of [
      "vulnerabilities",
      "dependabot",
      "code-scanning",
      "secrets",
    ]) {
      ids.add(id);
    }
    return ids;
  });

  let vulnerabilityCount = $derived.by<SectionCount>(() =>
    filter === "direct"
      ? {
          shown: visibleVulns.length,
          total: visibleVulns.length,
          atLeast: vulnerabilitiesCapped,
          qualifier: "direct",
        }
      : { shown: visibleVulns.length, total: vulnerabilitiesTotal },
  );
  let dependabotCount = $derived.by<SectionCount>(() => ({
    shown: dependabot?.alerts.length ?? 0,
    total: dependabot?.alerts.length ?? 0,
    atLeast: dependabot?.truncated === true,
  }));
  let codeScanningCount = $derived.by<SectionCount>(() => ({
    shown: codeScanning?.alerts.length ?? 0,
    total: codeScanning?.alerts.length ?? 0,
    atLeast: codeScanning?.truncated === true,
  }));

  $effect(() => {
    healthScanStore.setSecretsReport(secretsReport);
  });

  let fixInflight: AsyncGuard | null = null;
  let stepsInflight: AsyncGuard | null = null;

  function beginSteps(): AsyncGuard {
    stepsInflight?.cancel();
    const guard = createAsyncGuard();
    stepsInflight = guard;
    return guard;
  }

  async function scanLocal() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    actionError = null;
    plan = null;
    planError = null;
    await healthScanStore.scanDeps(repoPath);
  }

  async function scanDependabot(options?: { force?: boolean }) {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    actionError = null;
    await healthScanStore.scanGithubAlerts(repoPath, options);
  }

  function renderedReport(): string | null {
    const current = report;
    const repoPath = $repoStore.currentPath;
    if (!current || !repoPath) return null;
    const deadCode =
      $healthScanStore.deadSymbolsAvailable || $healthScanStore.deadSymbolsReason != null
        ? {
            available: $healthScanStore.deadSymbolsAvailable,
            reason: $healthScanStore.deadSymbolsReason,
            items: $healthScanStore.deadSymbols,
            total: Math.max($healthScanStore.deadSymbolsTotal, $healthScanStore.deadSymbols.length),
            truncated: $healthScanStore.deadSymbolsTruncated,
            walk_incomplete: $healthScanStore.deadSymbolsIncomplete,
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
          if (!ok) break;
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
  let agentLaunchController: AbortController | null = null;

  const agentActionLabel = $derived(HEALTH_AGENT_ACTIONS.find((action) => action.id === agentAction)?.label ?? "");
  const agentPrompt = $derived.by(() => {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return "";
    return healthAgentPrompt(
      agentAction,
      repoPath,
      agentAction === "deps" ? renderedReport() : null,
      agentAction === "secrets" ? secretsReport : null,
    );
  });

  let agentRunButton = $state<HTMLButtonElement | null>(null);

  async function sendSecretsToAgent() {
    agentAction = "secrets";
    agentPreviewOpen = true;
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
      repoStore.setTerminalOpen(true);
      await opened;
      if (agentLaunchController !== controller) return;
      agentNotice = `${PROVIDER_LABELS[launcher]} session opened in the terminal. Rescan security after it finishes.`;
    } catch (err) {
      if (agentLaunchController !== controller) return;
      const failure = describeFailure({ verb: "open", object: "the agent session" }, err);
      agentError = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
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
      fixInflight?.cancel();
      stepsInflight?.cancel();
      cancelHealthAgentLaunch();
      copyFlash.dispose();
      planCopyFlash.dispose();
      agentCopyFlash.dispose();
    };
  });

  let followedPath = "";

  function followRepository(path: string | null) {
    if (!path) {
      fixInflight?.cancel();
      stepsInflight?.cancel();
      cancelHealthAgentLaunch();
      followedPath = "";
      untrack(() => {
        agentNotice = null;
        secretsReport = null;
        actionError = null;
        plan = null;
        planError = null;
      });
      healthScanStore.syncRepo(null);
      return;
    }
    if (path === followedPath) return;
    followedPath = path;
    fixInflight?.cancel();
    stepsInflight?.cancel();
    cancelHealthAgentLaunch();
    untrack(() => {
      agentNotice = null;
      actionError = null;
      plan = null;
      planError = null;
      expandedLists = { ...COLLAPSED_LISTS };
    });
    healthScanStore.ensureDepsScan(path);
    if ($interfaceStore.autoScanGithubAlerts && !githubAlertsCache.get(path)) {
      void healthScanStore.scanGithubAlerts(path);
    }
  }

  onDestroy(currentRepoPath.subscribe((path) => untrack(() => followRepository(path))));

  async function openExternal(url: string) {
    try {
      await openExternalUrl(url);
    } catch (err) {
      actionError = reportPanelError("health", err);
    }
  }
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden" data-testid="security-panel">
  {#snippet scanFailureBanner()}
    <div role="alert" class="gp-notice flex-wrap items-center justify-between" data-tone="danger">
      <span class="min-w-0 wrap-break-word"
        ><span class="font-medium">{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? "")}{report ? ". Showing results from the previous scan." : "."}{#if held}
          <span class="block opacity-80" data-testid="health-backoff">{describeBackoff(held)}</span>{/if}</span
      >
      <span class="flex items-center gap-2 shrink-0">
        <button type="button" onclick={() => void scanLocal()} disabled={loading} class="gp-btn" data-size="sm">
          Try again
        </button>
        <button
          type="button"
          onclick={() => window.dispatchEvent(new CustomEvent("gitpulse:diagnostics"))}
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

  {#snippet githubSections()}
    <GithubAlertsSection
      id="dependabot"
      report={dependabot}
      requestFailed={dependabotRequestFailed}
      count={dependabotCount}
      tone={facetTone("dependabot")}
      noun="Dependabot alerts"
      rowCount={dependabot?.alerts.length ?? 0}
      bind:expanded={expandedLists.dependabot}
      columns={DEPENDABOT_COLUMNS}
      row={dependabotRows}
    />
    <GithubAlertsSection
      id="code-scanning"
      report={codeScanning}
      requestFailed={codeScanningRequestFailed}
      count={codeScanningCount}
      tone={facetTone("code-scanning")}
      noun="code scanning alerts"
      rowCount={codeScanning?.alerts.length ?? 0}
      bind:expanded={expandedLists["code-scanning"]}
      columns={CODE_SCANNING_COLUMNS}
      row={codeScanningRows}
    />
  {/snippet}

  {#snippet secretsSection()}
    <SecretsSection bind:report={secretsReport} tone={facetTone("secrets")} onagent={sendSecretsToAgent} />
  {/snippet}

  <PageHeader title="Security">
    {#snippet meta()}
      {#if summary}
        <span
          class="gp-chip shrink-0 first-letter:uppercase"
          data-kind="label"
          data-tone={roleTone(summary.tone)}
          title={summary.headline}
        >{toneLabel(summary.tone)}</span>
      {/if}
      {#if openDependabotCount > 0}
        <span class={`shrink-0 ${dependabotBadgeClass}`}>
          · Dependabot {openDependabotCount}{dependabot?.truncated ? "+" : ""}
        </span>
      {/if}
      {#if openCodeScanningCount > 0}
        <span class={`shrink-0 ${codeScanningBadgeClass}`}>
          · Code scanning {openCodeScanningCount}{codeScanning?.truncated ? "+" : ""}
        </span>
      {/if}
    {/snippet}
    {#snippet actions()}
      <button
        type="button"
        aria-describedby="dependabot-permission-note"
        onclick={() => void scanDependabot({ force: true })}
        disabled={checkingGithub}
        class="gp-btn" data-size="md"
        title="Use the GitHub CLI, its credentials, and the network to check Dependabot and code scanning alerts"
      >
        <ShieldAlert size={13} class={checkingGithub ? "animate-pulse" : ""} />
        {checkingGithub ? "Checking GitHub…" : "Check GitHub alerts"}
      </button>
      {#if report}
        <button
          type="button"
          onclick={copyReport}
          class="gp-btn"
          title="Copy the full security report as text"
        >
          <Clipboard size={13} />
          {copied ? "Copied" : "Copy report"}
        </button>
        <button
          type="button"
          onclick={fixWithManvi}
          disabled={fixing}
          class="gp-btn"
          data-variant="primary"
          title={aiReady
            ? `Ask ${aiTarget} for a remediation plan`
            : $aiReadiness.target === "cloud" ? $aiReadiness.reason : "Needs a local model server. See Settings → Agents → Local model servers. The exact error is reported if none is running."}
        >
          {#if fixing}
            <LoaderCircle size={13} class="animate-spin" />
            Planning…
          {:else}
            <Sparkles size={13} />
            Fix with Manvi
          {/if}
        </button>
      {/if}
      <button
        type="button"
        onclick={() => void scanLocal()}
        disabled={loading}
        class="gp-btn" data-size="md"
        title="Rescan local vulnerabilities and advisories"
      >
        <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
        Scan local
      </button>
    {/snippet}
  </PageHeader>

  {#if $repoStore.currentPath}
    <div
      role="group"
      aria-label="Send a health task to a coding agent"
      class="px-4 py-1.5 flex flex-wrap items-center gap-x-2 gap-y-1.5 shrink-0 text-meta"
    >
      <Terminal size={13} class="shrink-0 text-textMuted" />
      <span class="shrink-0 text-textMuted">Agent</span>
      <select aria-label="Health coding agent" bind:value={agentLauncher} class="gp-select max-w-40" data-width-cap="a single select, sized to its option labels">
        {#each PROMPT_LAUNCHERS as kind (kind)}<option value={kind}>{PROVIDER_LABELS[kind]}</option>{/each}
      </select>
      <select aria-label="Health agent task" bind:value={agentAction} class="gp-select max-w-44" data-width-cap="a single select, sized to its option labels">
        {#each HEALTH_AGENT_ACTIONS as action (action.id)}<option value={action.id}>{action.label}</option>{/each}
      </select>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        bind:this={agentRunButton}
        aria-label={`Run ${agentActionLabel} in ${PROVIDER_LABELS[agentLauncher]}`}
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
        aria-label={agentCopied ? "Health agent prompt copied" : "Copy health agent prompt"}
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
        aria-controls="health-agent-prompt-preview"
        onclick={() => (agentPreviewOpen = !agentPreviewOpen)}
      >
        Preview prompt
      </button>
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
  {/if}

  {#snippet githubFreshness()}
    <details
      data-health-github-freshness
      class="rounded-xl border border-edge bg-surface px-3 py-1.5 text-meta text-textMuted"
    >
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
  {/snippet}

  <PageBody>
    {#if !shownReport}
      {@render githubFreshness()}
    {/if}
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
          <HealthSummaryCard {summary} rendered={renderedSections} />
        </HealthSection>
      {/if}
      {@render githubFreshness()}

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
                <p class="text-textMuted">Sending the security report to {aiTarget}…</p>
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
                <div class="whitespace-pre-wrap leading-relaxed text-textSecondary">{plan.text}</div>
              {/if}

              <div class="pt-2 flex items-center justify-between gap-2 text-textMuted text-meta">
                <p>Review each remediation step. Run commands individually or execute all sequentially.</p>
                <button
                  type="button"
                  onclick={() => void scanLocal()}
                  disabled={loading}
                  class="gp-btn shrink-0"
                  data-size="sm"
                  title="Rescan repository security"
                >
                  <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
                  <span>Rescan security</span>
                </button>
              </div>
            {/if}
          </div>
        </HealthSection>
      {/if}

      <HealthSection
        id="vulnerabilities"
        count={vulnerabilityCount}
        tone={facetTone("vulnerabilities")}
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

      {@render githubSections()}
      {@render secretsSection()}
    {:else}
      <EmptyState icon={FolderOpen} title="Open a repository to scan security" />
    {/if}
  </PageBody>
</div>
