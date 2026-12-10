<script module lang="ts">
  import { createRepoPanelCache } from "../../panels/repoPanelCache";
  import { invoke } from "../../ipc/invoke";
  import { parseSecretsReport, type SecretsReport } from "../../secrets/types";
  import { parseEnvParityReport, type EnvFileParity, type EnvParityReport } from "../../secrets/envParityTypes";
  import { shouldCache } from "../../secrets/summary";
  import { createScanJoin } from "../../runtime/autoScan";

  // Survives the per-tab remount so revisiting Health renders the last scan
  // instantly. Written by every scan that finishes, including one whose
  // section was closed before it returned, so leaving mid-scan does not throw
  // the result away.
  const secretsCache = createRepoPanelCache<SecretsReport>();
  // Metadata-only cache (paths, .gitignore status, key names — never values).
  const envParityCache = createRepoPanelCache<EnvParityReport>();
  const inflightEnvParity = createScanJoin<EnvParityReport>();

  function scanEnvParityRepository(repoPath: string): Promise<EnvParityReport> {
    return inflightEnvParity.run(repoPath, () =>
      invoke<unknown>("cmd_scan_env_parity", { repoPath }).then((payload) => {
        const next = parseEnvParityReport(payload);
        if (next.ok) envParityCache.set(repoPath, next);
        return next;
      }),
    );
  }

  /**
   * The scan in flight for each repository.
   *
   * Module-level, not per instance. Health renders this section from more
   * than one branch (the local scan loading, failed, or loaded), so a
   * dependency scan that finishes remounts it. A per-instance guard let the
   * new instance see no cache and start a second scan beside the first; now
   * it joins the one already running.
   */
  const inflightScans = createScanJoin<SecretsReport>();

  // Scans with different scopes (second opinion, commit history, ignored files)
  // are distinct requests and must not coalesce into the automatic working-tree
  // scan or into each other. The automatic scan stays keyed by `repoPath`.
  function scanKey(
    repoPath: string,
    secondOpinion: boolean,
    includeHistory: boolean,
    includeIgnored: boolean,
  ): string {
    if (!secondOpinion && !includeHistory && !includeIgnored) return repoPath;
    return `${repoPath}\0${secondOpinion ? "so" : ""}:${includeHistory ? "hist" : ""}:${includeIgnored ? "ign" : ""}`;
  }

  function scanRepository(
    repoPath: string,
    secondOpinion: boolean,
    includeHistory: boolean,
    includeIgnored: boolean,
  ): Promise<SecretsReport> {
    const args: {
      repoPath: string;
      secondOpinion?: boolean;
      includeHistory?: boolean;
      includeIgnored?: boolean;
    } = { repoPath };
    if (secondOpinion) args.secondOpinion = true;
    if (includeHistory) args.includeHistory = true;
    if (includeIgnored) args.includeIgnored = true;
    return inflightScans.run(scanKey(repoPath, secondOpinion, includeHistory, includeIgnored), () =>
      invoke<unknown>("cmd_scan_secrets", args).then((payload) => {
        const next = parseSecretsReport(payload);
        if (shouldCache(secretsCache.get(repoPath), next)) secretsCache.set(repoPath, next);
        return next;
      }),
    );
  }
</script>

<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import {
    RefreshCw,
    TriangleAlert,
    LoaderCircle,
    ShieldCheck,
    Info,
    FolderSearch,
    Clipboard,
    Check,
    Terminal,
    FileKey2,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { keyedList } from "../../ui/eachKeys";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import HealthSection from "./HealthSection.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import HealthTable from "./HealthTable.svelte";
  import EnvFileDrawer from "./EnvFileDrawer.svelte";
  import Skeleton from "../Skeleton.svelte";
  import Checkbox from "../Checkbox.svelte";
  import {
    applyEnvParityToVerdict,
    applyUpdatedEnvFile,
    envFileKey,
    gitignoreBadge,
  } from "../../secrets/envParitySummary";
  import { describeFailure, describeFailureText } from "../../ui/copy/describeFailure";
  import type { SectionCount } from "../../health/counts";
  import type { HealthTone } from "../../health/summary";
  import {
    LOCATION_COPY,
    capNote,
    distinctSecrets,
    filterFindings,
    findingKey,
    groupSizes,
    engineLabel,
    isStale,
    isSuperseded,
    locationChips,
    locationLabel,
    scopeNotes,
    scanFailureCopy,
    verdict,
    type LocationFilter,
  } from "../../secrets/summary";
  import { copyText } from "../../desktop/clipboard";
  import { formatError } from "../../ui/formatError";
  import { formatRelativeTime, plural } from "../../format";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import {
    activeScanBackoff,
    clearScanFailure,
    describeBackoff,
    noteScanFailure,
    scheduleAutoScan,
    type AutoScanBackoff,
  } from "../../runtime/autoScan";
  import { revealInFileManager } from "../../desktop/openInShell";
  import { toastStore } from "../../stores/toastStore";

  /**
   * Working-tree secrets, as a section of Health.
   *
   * Findings located against Git: tracked, untracked, ignored, nested
   * repository. The in-process scanner answers on its own; Rescan also asks
   * Kingfisher, when it is installed, for a second opinion. No
   * secret value is ever read or shown — a finding is a rule, a path and a
   * line.
   *
   * The scan is this section's own, independent of the dependency scan above
   * it: a failed npm audit says nothing about secrets, so the section renders
   * in every Health state that has a repository.
   */
  let {
    /**
     * The report on screen, for the Health summary and the agent prompt.
     * Null until a scan of the current repository has been shown.
     */
    report = $bindable(null),
    /**
     * Sanitized environment parity report (paths, .gitignore status, key names
     * only — never values), bound for Health's agent prompt.
     */
    envParityReport = $bindable(null),
    /** Verdict tone from the Health summary, for the heading chip. */
    tone = null,
    /** Whether `HealthSummaryCard` is rendered above this section. */
    summaryPresent = false,
    /**
     * Hands these findings to Health's coding-agent bar. Absent where no
     * agent bar exists to receive them, and then no button is offered.
     */
    onagent,
    collapsible = false,
    open = true,
    ontoggle,
  }: {
    report?: SecretsReport | null;
    envParityReport?: EnvParityReport | null;
    tone?: HealthTone | null;
    summaryPresent?: boolean;
    onagent?: () => void;
    collapsible?: boolean;
    open?: boolean;
    ontoggle?: (open: boolean) => void;
  } = $props();

  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let filter = $state<LocationFilter>("all");
  let expanded = $state(false);
  let envExpanded = $state(false);
  let envLoading = $state(false);
  let envError = $state<string | null>(null);
  let inspectedEnvKey = $state<string | null>(null);
  let includeHistory = $state(false);
  let includeIgnored = $state(false);
  let nowMs = $state(Date.now());
  let failureCopied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => clearTimeout(copiedTimer));

  let inflight: AsyncGuard | null = null;

  // Keeps "scanned 3m ago" true while the section stays open.
  const stopTick = createAdaptiveTimer(() => (nowMs = Date.now()), 30_000);
  onDestroy(stopTick);

  // The effect below must re-run when the repository changes and at no other
  // time. Reading `$repoStore.currentPath` inside it subscribes to the whole
  // store, so every status or branch refresh during the first scan re-ran it
  // and started a second full Kingfisher scan.
  const currentPath = $derived($currentRepoPath);

  const findings = $derived(report?.findings ?? []);
  const chips = $derived(locationChips(findings));
  const shownRows = $derived(filterFindings(findings, filter));
  const previewRows = $derived(previewSlice(shownRows, expanded, LIST_PREVIEW_ROWS));
  const envFiles = $derived(envParityReport?.files ?? []);
  const envPreviewRows = $derived(previewSlice(envFiles, envExpanded, LIST_PREVIEW_ROWS));
  const inspectedEnvFile = $derived<EnvFileParity | null>(
    inspectedEnvKey ? envFiles.find((f) => envFileKey(f) === inspectedEnvKey) ?? null : null,
  );
  const sizes = $derived(groupSizes(findings));
  const baseHeadline = $derived(report ? verdict(report) : null);
  const headline = $derived(baseHeadline ? applyEnvParityToVerdict(baseHeadline, envParityReport) : null);
  const cappedNote = $derived(report ? capNote(report) : null);
  const scannedAgo = $derived(
    report && report.scanned_at_ms > 0
      ? formatRelativeTime(Math.floor(report.scanned_at_ms / 1000), Math.floor(nowMs / 1000))
      : "",
  );
  /**
   * The heading count. `total` is the union of both engines' rows and a floor when it
   * dropped or could not read rows, so the heading never states only the rows
   * that reached the table.
   */
  const count = $derived.by<SectionCount | null>(() => {
    if (!report || report.findings_total === 0) return null;
    return {
      shown: report.findings.length,
      total: report.findings_total,
      atLeast: report.findings_truncated || report.findings_unreadable > 0,
    };
  });

  /**
   * An automatic scan waiting for this pane to settle (runtime/autoScan.ts).
   * Any scan that starts, a click included, ends the wait: the wait is only
   * for a scan nobody asked for.
   */
  let cancelPending: (() => void) | null = null;
  let pending = $state(false);
  /**
   * The failure holding automatic scans off for this repository, when one is.
   * It is printed, so a scan that could not complete never reads as a clean
   * result or as "not scanned yet".
   */
  let held = $state<AutoScanBackoff | null>(null);
  function stopPending() {
    cancelPending?.();
    cancelPending = null;
    pending = false;
  }

  /**
   * `secondOpinion`, `history`, and `ignored` are enabled only by explicit user
   * selection on Rescan: an automatic scan runs only the fast working-tree scan.
   */
  async function scan(
    path?: string,
    secondOpinion = false,
    history = false,
    ignored = false,
  ) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;
    if (secondOpinion) void scanEnvParity(repoPath);
    stopPending();
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    errorMsg = null;
    held = null;
    const failureKey = `secrets:${repoPath}`;
    try {
      const next = await scanRepository(repoPath, secondOpinion, history, ignored);
      if (!next.ok) recordFailure(scanFailureCopy(next));
      // Per repository, not per pane: it must be recorded even when this pane
      // was left before the scan returned. A scan a newer one replaced is
      // neither a success nor a failure of this repository.
      if (next.ok) clearScanFailure(failureKey);
      else if (!isSuperseded(next)) noteScanFailure(failureKey, scanFailureCopy(next));
      if (!guard.isLive()) return;
      report = next;
      held = next.ok ? null : activeScanBackoff(failureKey);
      nowMs = Date.now();
    } catch (err) {
      noteScanFailure(failureKey, formatError(err));
      if (!guard.isLive()) return;
      // Keep the last report on screen: its age is printed beside it, and
      // the error says this refresh did not replace it.
      errorMsg = formatError(err);
      held = activeScanBackoff(failureKey);
      recordFailure(errorMsg);
    } finally {
      // A cancelled scan must still release the spinner when nothing newer
      // has taken over; otherwise a closed-then-reopened path spins forever.
      if (inflight === guard) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const path = currentPath;
    filter = "all";
    expanded = false;
    includeHistory = false;
    includeIgnored = false;
    if (!path) {
      report = null;
      errorMsg = null;
      loading = false;
      return;
    }
    const cached = secretsCache.get(path);
    report = cached ?? null;
    errorMsg = null;
    held = null;
    untrack(() => {
      if (inflightScans.has(path)) {
        // A scan is already running for this repository: join it now, it costs
        // nothing to listen.
        void scan(path);
      } else if (!cached || isStale(cached, Date.now())) {
        const hold = activeScanBackoff(`secrets:${path}`);
        if (hold) {
          // The last automatic scan failed a moment ago. Starting another would
          // run the same scan into the same failure on every visit, so it waits
          // out the interval; the failure is shown, and a click retries now.
          held = hold;
          errorMsg = hold.reason;
          return;
        }
        // No result, or one too old to stand as the answer. Scanning is the
        // expensive part, so it waits for the pane to stay put. A visit
        // shorter than the settle starts nothing; a fresh cache is shown
        // as-is, with its age, and starts nothing either.
        pending = true;
        cancelPending = scheduleAutoScan({
          key: `secrets:${path}`,
          stillNeeded: () => {
            const latest = secretsCache.get(path);
            if (latest && !isStale(latest, Date.now())) {
              // A sibling pane finished it while this one waited.
              report = latest;
              stopPending();
              return false;
            }
            return true;
          },
          run: () => void scan(path),
        });
      }
    });
    return () => {
      stopPending();
      inflight?.cancel();
    };
  });

  function recordFailure(text: string) {
    void import("../../diagnostics/diagnostics")
      .then(({ diagnostics, redactDiagnosticText }) => {
        diagnostics.warn("secrets", redactDiagnosticText(text));
      })
      .catch(() => {
        // The banner already shows the failure. A diagnostics import that
        // cannot load must not replace it.
      });
  }

  let envInflight: AsyncGuard | null = null;

  async function scanEnvParity(path?: string) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;
    envInflight?.cancel();
    const guard = createAsyncGuard();
    envInflight = guard;
    envLoading = true;
    envError = null;
    try {
      const next = await scanEnvParityRepository(repoPath);
      if (!guard.isLive()) return;
      envParityReport = next;
    } catch (err) {
      if (!guard.isLive()) return;
      envError = formatError(err);
    } finally {
      if (envInflight === guard) {
        envLoading = false;
      }
    }
  }

  function handleEnvFileUpdated(updated: EnvFileParity) {
    const next = applyUpdatedEnvFile(envParityReport, updated);
    envParityReport = next;
    if (currentPath && next?.ok) {
      envParityCache.set(currentPath, next);
    }
  }

  $effect(() => {
    const path = currentPath;
    envExpanded = false;
    inspectedEnvKey = null;
    if (!path) {
      envParityReport = null;
      envError = null;
      envLoading = false;
      return;
    }
    const cached = envParityCache.get(path);
    envParityReport = cached ?? null;
    envError = null;
    untrack(() => {
      void scanEnvParity(path);
    });
    return () => {
      envInflight?.cancel();
    };
  });

  async function copyFailure(text: string) {
    try {
      const { redactDiagnosticText } = await import("../../diagnostics/diagnostics");
      if (await copyText(redactDiagnosticText(text))) {
        failureCopied = true;
        clearTimeout(copiedTimer);
        copiedTimer = setTimeout(() => (failureCopied = false), 2_000);
        return;
      }
    } catch {
      // Fall through to the toast. A failed import must not reject the click.
    }
    toastStore.error(describeFailure({ verb: "copy", object: "the secrets scan error" }, "").headline);
  }

  async function reveal(path: string) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    try {
      await revealInFileManager(repo, path);
    } catch (err) {
      toastStore.error(describeFailureText({ verb: "reveal", object: path }, err));
    }
  }

  /** A location's tone (secrets/summary.ts vocabulary) as a `gp-chip` role. */
  const chipTone = {
    danger: "danger",
    warn: "warn",
    muted: "neutral",
  } as const;

  const SCAN_FAILED = describeFailure({ verb: "scan", object: "the working tree for secrets" }, "").headline;
  const RESCAN_FAILED = describeFailure({ verb: "rescan", object: "the working tree for secrets" }, "").headline;

  const FINDING_COLUMNS = Object.freeze([
    { label: "Location", width: "w-28" },
    { label: "File" },
    { label: "Rule", width: "w-48" },
    { label: "Confidence", width: "w-24" },
    { label: "Actions", width: "w-10", hideLabel: true },
  ]);

  const ENV_PARITY_COLUMNS = Object.freeze([
    { label: "Worktree", width: "w-36" },
    { label: "File" },
    { label: ".gitignore", width: "w-28" },
    { label: "Missing", width: "w-24" },
    { label: "Extra", width: "w-20" },
    { label: "Inspect", width: "w-28", hideLabel: true },
  ]);
</script>

{#snippet copyErrorButton(text: string, label: string)}
  <button
    type="button"
    class="gp-btn shrink-0"
    data-size="sm"
    title={label}
    aria-label={label}
    onclick={() => void copyFailure(text)}
  >
    {#if failureCopied}
      <Check size={10} />
      <span>Copied</span>
    {:else}
      <Clipboard size={10} />
      <span>Copy error</span>
    {/if}
  </button>
{/snippet}

<HealthSection id="secrets" {count} {tone} {summaryPresent} {collapsible} {open} {ontoggle}>
  {#snippet actions()}
    <div class="flex items-center gap-2 min-w-0 flex-wrap justify-end">
      {#if report}
        <span class="text-meta text-textMuted" data-testid="secrets-meta">
          {#if !report.ok}<span class="text-warn">Unavailable</span>{/if}
          {#if scannedAgo}{report.ok ? "" : "· "}scanned {scannedAgo}{/if}
          <span data-testid="secrets-engine" title="The scanner that produced this result">· {engineLabel(report)}</span>
          {#if report.kingfisher_version_rejected}<span
              class="text-warn"
              title="The scan output named a version that was refused as unsafe to display.">
              · scan-reported version refused</span
            >{/if}
        </span>
      {/if}
      {#if onagent && $repoStore.currentPath}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          title="Open Fix to choose a coding agent for these findings"
          onclick={() => onagent?.()}
        >
          <Terminal size={13} />
          Fix with agent
        </button>
      {/if}
      <label
        class="inline-flex items-center gap-1 text-meta text-textMuted cursor-pointer select-none"
        title="Also scan local Git commit history (HEAD, branches, tags) on Rescan"
      >
        <Checkbox
          ariaLabel="History"
          checked={includeHistory}
          disabled={loading || !$repoStore.currentPath}
          testId="secrets-opt-history"
          onchange={(next) => (includeHistory = next)}
        />
        <span>History</span>
      </label>
      <label
        class="inline-flex items-center gap-1 text-meta text-textMuted cursor-pointer select-none"
        title="Also scan non-bulk gitignored files (such as .env) on Rescan, skipping dependency, build, and temporary folders"
      >
        <Checkbox
          ariaLabel="Ignored files"
          checked={includeIgnored}
          disabled={loading || !$repoStore.currentPath}
          testId="secrets-opt-ignored"
          onchange={(next) => (includeIgnored = next)}
        />
        <span>Ignored files</span>
      </label>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => scan(undefined, true, includeHistory, includeIgnored)}
        title="Rescan the working tree (plus any selected History or Ignored files scope), then ask Kingfisher (when installed) for a second opinion"
        disabled={loading || !$repoStore.currentPath}
        aria-label="Rescan secrets"
      >
        {#if loading}
          <LoaderCircle size={13} class="animate-spin" />
          {report ? "Rescanning…" : "Scanning…"}
        {:else}
          <RefreshCw size={13} />
          Rescan
        {/if}
      </button>
    </div>
  {/snippet}

  {#if held}
    <p class="text-meta text-textMuted" data-testid="secrets-backoff">{describeBackoff(held)}</p>
  {/if}
  {#if !$repoStore.currentPath}
    <p class="text-textMuted">No repository open. Open one to scan its working tree.</p>
  {:else if pending && !report && !loading}
    <p class="text-textMuted">The working-tree scan starts once you stay on this page. Rescan starts it now.</p>
  {:else if loading && !report}
    <!-- A full-tree scan can outlast a second, so the wait is a skeleton;
         the spinner lives only inside the busy Rescan button above. -->
    <div class="space-y-2">
      <p class="text-textMuted">Scanning working tree…</p>
      <Skeleton variant="text" count={3} height="1.5rem" />
    </div>
  {:else if errorMsg && !report}
    <div class="gp-notice" data-tone="danger" role="alert">
      <TriangleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      <span class="select-text min-w-0 flex-1">
        <span class="font-medium">{SCAN_FAILED}</span>
        {errorMsg}
      </span>
      {@render copyErrorButton(errorMsg ?? "", "Copy secrets scan error")}
    </div>
  {:else if report && headline}
    {#if errorMsg}
      <div class="gp-notice" data-tone="danger" role="alert">
        <TriangleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
        <span class="select-text min-w-0 flex-1">
          <span class="font-medium">{RESCAN_FAILED}</span>
          {errorMsg}
          {#if scannedAgo}Showing the scan from {scannedAgo}.{/if}
        </span>
        {@render copyErrorButton(errorMsg ?? "", "Copy rescan error")}
      </div>
    {/if}

    <div
      class="gp-notice"
      role={headline.tone === "ok" || headline.tone === "neutral" ? "status" : "alert"}
      data-testid="secrets-verdict"
      data-tone={headline.tone === "neutral" ? "unknown" : headline.tone}
    >
      {#if headline.tone === "ok"}
        <ShieldCheck size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      {:else if headline.tone === "neutral"}
        <Info size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      {:else}
        <TriangleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      {/if}
      <div class="space-y-1 min-w-0 flex-1">
        <p class="font-medium">
          {headline.title}{#if findings.length > 0}<span class="font-normal opacity-80"
              >{` · ${plural(distinctSecrets(findings), "distinct value")} shown`}</span
            >{/if}
        </p>
        {#if headline.detail}<p class="opacity-80 select-text">{headline.detail}</p>{/if}
        {#if report.diagnostic}
          <pre
            class="whitespace-pre-wrap wrap-break-word font-mono text-micro leading-relaxed select-text opacity-90"
            data-testid="secrets-diagnostic">{report.diagnostic}</pre>
        {/if}
        {#if cappedNote}<p class="opacity-80">{cappedNote}</p>{/if}
      </div>
      {#if !report.ok}
        {@render copyErrorButton(scanFailureCopy(report), "Copy secrets scan error")}
      {/if}
    </div>

    {#if chips.length > 0}
      <div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Filter findings by location">
        <button
          type="button"
          class="gp-chip cursor-pointer"
          data-kind="label"
          data-tone={filter === "all" ? "accent" : "neutral"}
          aria-pressed={filter === "all"}
          onclick={() => (filter = "all")}
        >
          All {findings.length}
        </button>
        {#each chips as chip (chip.location)}
          <button
            type="button"
            class="gp-chip cursor-pointer"
            data-kind="label"
            data-tone={filter === chip.location ? "accent" : chipTone[LOCATION_COPY[chip.location].tone]}
            aria-pressed={filter === chip.location}
            title={LOCATION_COPY[chip.location].hint}
            onclick={() => (filter = filter === chip.location ? "all" : chip.location)}
          >
            {LOCATION_COPY[chip.location].label} {chip.count}
          </button>
        {/each}
      </div>

      <HealthTable caption="Secret findings in the working tree" columns={FINDING_COLUMNS}>
        {#each keyedList(previewRows, findingKey) as { item: finding, key } (key)}
          {@const copy = LOCATION_COPY[finding.location]}
          {@const sameValue = sizes.get(finding.secret_group) ?? 0}
          <tr data-location={finding.location}>
            <td class="px-3 py-1.5">
              <span class="gp-chip" data-kind="label" data-tone={chipTone[copy.tone]} title={copy.hint}>{copy.label}</span>
            </td>
            <td class="px-3 py-1.5 font-mono text-textPrimary break-all">
              <span title={finding.path}>{finding.path}</span>{#if finding.line !== null}<span
                  class="text-textMuted">:{finding.line}</span
                >{/if}
              {#if sameValue > 1}
                <span
                  class="ml-1 font-sans text-micro text-warn whitespace-nowrap"
                  title="Kingfisher matched the same value in {sameValue} shown locations; rotating it means fixing all of them."
                  >same value ×{sameValue}</span
                >
              {/if}
            </td>
            <td class="px-3 py-1.5 min-w-0">
              <div class="text-textPrimary truncate" title={finding.rule_id}>
                {finding.rule_name || finding.rule_id}
              </div>
              {#if finding.rule_name}
                <div class="font-mono text-micro text-textMuted truncate">{finding.rule_id}</div>
              {/if}
            </td>
            <td class="px-3 py-1.5 text-textMuted capitalize">{finding.confidence || "—"}</td>
            <td class="px-2 py-1.5 text-right">
              {#if finding.location !== "outside" && finding.location !== "history"}
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Reveal {locationLabel(finding)} in file manager"
                  title="Reveal in file manager"
                  onclick={() => reveal(finding.path)}
                >
                  <FolderSearch size={13} />
                </button>
              {/if}
            </td>
          </tr>
        {/each}
      </HealthTable>
      <ListPreviewToggle total={shownRows.length} noun="findings" bind:expanded />
    {/if}

    {#if report.ok || report.kingfisher_present}
      <details class="text-meta text-textMuted px-0.5" data-testid="secrets-scope">
        <summary class="cursor-pointer select-none">What this scan covers</summary>
        <ul class="mt-1.5 space-y-0.5 list-disc pl-4">
          {#each scopeNotes(report) as note (note)}
            <li>{note}</li>
          {/each}
        </ul>
      </details>
    {/if}
  {/if}

  {#if $repoStore.currentPath}
    <div class="pt-3 space-y-2" data-testid="env-parity-subsection">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="flex items-baseline gap-2 min-w-0">
          <h4 class="gp-label">Environment parity</h4>
          {#if envParityReport?.baseline_source}
            <span class="text-meta text-textMuted font-mono truncate">
              baseline: {envParityReport.baseline_source} ({envParityReport.baseline_key_count} keys)
            </span>
          {/if}
        </div>
        {#if envLoading}
          <span class="text-meta text-textMuted inline-flex items-center gap-1">
            <LoaderCircle size={11} class="animate-spin" />
            Checking .env files…
          </span>
        {/if}
      </div>

      {#if envError}
        <div class="gp-notice" data-tone="warn" role="alert">
          <TriangleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
          <span class="text-xs min-w-0 flex-1 select-text">
            Environment parity scan couldn't complete: {envError}
          </span>
        </div>
      {:else if envFiles.length > 0}
        <HealthTable caption="Environment file parity across worktrees" columns={ENV_PARITY_COLUMNS}>
          {#each keyedList(envPreviewRows, envFileKey) as { item: envFile, key } (key)}
            {@const badge = gitignoreBadge(envFile)}
            <tr data-env-file={envFile.relative_path}>
              <td class="px-3 py-1.5 text-textPrimary truncate" title={envFile.worktree_path}>
                <span>{envFile.worktree_name}</span>{#if envFile.is_main}<span
                    class="ml-1 text-micro text-textMuted">(main)</span
                  >{/if}
              </td>
              <td class="px-3 py-1.5 font-mono text-textPrimary break-all">
                {envFile.relative_path}
              </td>
              <td class="px-3 py-1.5">
                <span class="gp-chip" data-kind="label" data-tone={badge.tone} title={badge.hint}>
                  {badge.label}
                </span>
              </td>
              <td class="px-3 py-1.5 font-mono">
                {#if envFile.missing_keys.length > 0}
                  <span
                    class="text-warn font-medium"
                    title={envFile.missing_keys.join(", ")}
                  >
                    {envFile.missing_keys.length} missing
                  </span>
                {:else}
                  <span class="text-textMuted">0</span>
                {/if}
              </td>
              <td class="px-3 py-1.5 font-mono text-textMuted">
                {envFile.extra_keys.length}
              </td>
              <td class="px-2 py-1.5 text-right">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="inspect-env-btn"
                  onclick={() => (inspectedEnvKey = envFileKey(envFile))}
                >
                  <FileKey2 size={12} />
                  Inspect .env
                </button>
              </td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={envFiles.length} noun="env files" bind:expanded={envExpanded} />
      {:else if envParityReport && !envLoading}
        <p class="text-meta text-textMuted">
          No <code class="font-mono">.env*</code> files found across the main or linked worktrees.
        </p>
      {/if}
    </div>
  {/if}
</HealthSection>

<EnvFileDrawer
  open={inspectedEnvFile !== null}
  repoPath={currentPath ?? ""}
  file={inspectedEnvFile}
  onclose={() => (inspectedEnvKey = null)}
  onupdated={handleEnvFileUpdated}
/>
