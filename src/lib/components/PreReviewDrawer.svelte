<script lang="ts">
  import { onDestroy } from "svelte";
  import {
    Bot,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Circle,
    Loader2,
    RefreshCw,
    Send,
    ShieldCheck,
    Square,
    X,
  } from "@lucide/svelte";
  import {
    applyPreReviewEvent,
    cancelPreReviewAgent,
    createInitialPreReviewState,
    filterPreReviewFindings,
    formatElapsedSeconds,
    formatTokenCount,
    listenPreReviewEvents,
    promoteFindingToReviewComment,
    startPreReviewAgent,
    type PreReviewConfidence,
    type PreReviewFinding,
    type PreReviewSeverity,
    type PreReviewState,
  } from "../ai/preReviewAgent";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
  } from "../diff/reviewComments";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import { composeMaviThread } from "../mavi/navigate";
  import { toastStore } from "../stores/toastStore";
  import type { UnlistenFn } from "@tauri-apps/api/event";

  let {
    repoPath,
    scopeKey,
    diffText = null,
    commitId = null,
    baseOid = null,
    headOid = null,
    label = undefined,
    prNumber = undefined,
    autoStart = false,
    initialState = undefined,
    onClose = undefined,
    onSelectLocation = undefined,
  }: {
    repoPath: string;
    scopeKey: string;
    diffText?: string | null;
    commitId?: string | null;
    baseOid?: string | null;
    headOid?: string | null;
    label?: string;
    prNumber?: number;
    autoStart?: boolean;
    initialState?: PreReviewState;
    onClose?: () => void;
    onSelectLocation?: (filePath: string, startLine: number, endLine: number) => void;
  } = $props();

  let state = $state<PreReviewState>(createInitialPreReviewState());
  let initialApplied = false;
  let severityFilter = $state<PreReviewSeverity | "all">("all");
  let confidenceFilter = $state<PreReviewConfidence | "all">("all");
  let dismissedIds = $state<Set<string>>(new Set());
  let promotedIds = $state<Set<string>>(new Set());
  let expandedEvidence = $state<Set<string>>(new Set());
  let dispatching = $state(false);
  let unlisten: UnlistenFn | null = null;
  let startedOnce = false;

  $effect(() => {
    if (initialState && !initialApplied) {
      initialApplied = true;
      state = initialState;
    }
  });

  const visibleFindings = $derived(
    filterPreReviewFindings(state.findings, {
      severity: severityFilter,
      confidence: confidenceFilter,
      dismissedIds,
    }),
  );

  const queuedComments = $derived($reviewCommentsStore[scopeKey] ?? []);

  const step1Status = $derived(
    state.stage === "idle"
      ? "pending"
      : state.stage === "partitioning" || state.stage === "scanning"
        ? "active"
        : "done",
  );
  const step2Status = $derived(
    state.stage === "verifying"
      ? "active"
      : state.stage === "synthesizing" || state.stage === "completed" || state.stage === "cancelled"
        ? "done"
        : "pending",
  );
  const step3Status = $derived(
    state.stage === "synthesizing"
      ? "active"
      : state.stage === "completed" || state.stage === "cancelled"
        ? "done"
        : "pending",
  );

  async function ensureListener() {
    if (unlisten) return;
    unlisten = await listenPreReviewEvents((ev) => {
      state = applyPreReviewEvent(state, ev);
      if (ev.finding && expandedEvidence.size === 0) {
        expandedEvidence = new Set([ev.finding.id]);
      }
    });
  }

  export async function startScan() {
    if (!repoPath.trim() || state.running) return;
    dismissedIds = new Set();
    promotedIds = new Set();
    expandedEvidence = new Set();
    state = {
      ...createInitialPreReviewState(),
      stage: "partitioning",
      running: true,
      message: "Preparing diff partitions…",
    };
    try {
      await ensureListener();
      const res = await startPreReviewAgent({
        repoPath,
        diffText,
        commitId,
        baseOid,
        headOid,
      });
      state = { ...state, runId: res.runId };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      state = {
        ...state,
        stage: "failed",
        running: false,
        error: msg,
        message: `Pre-review failed: ${msg}`,
      };
    }
  }

  async function stopScan() {
    if (!state.runId || !state.running || state.cancelling) return;
    state = { ...state, cancelling: true, message: "Stopping scan…" };
    try {
      await cancelPreReviewAgent(state.runId);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      toastStore.error(`Couldn't stop pre-review scan: ${msg}`);
      state = { ...state, cancelling: false };
    }
  }

  function toggleEvidence(id: string) {
    const next = new Set(expandedEvidence);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    expandedEvidence = next;
  }

  function dismissFinding(id: string) {
    const next = new Set(dismissedIds);
    next.add(id);
    dismissedIds = next;
  }

  function promoteFinding(finding: PreReviewFinding) {
    const added = promoteFindingToReviewComment(scopeKey, finding);
    if (added) {
      const next = new Set(promotedIds);
      next.add(finding.id);
      promotedIds = next;
      toastStore.success(`Added ${finding.filePath}:${finding.startLine} to review queue.`);
    }
  }

  async function dispatchQueued(target: "terminal" | "mavi") {
    if (queuedComments.length === 0 || dispatching) return;
    dispatching = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        queuedComments,
        { target, checkout: repoPath, label, prNumber },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${queuedComments.length} review comment${queuedComments.length === 1 ? "" : "s"}.`
            : `Sent ${queuedComments.length} review comment${queuedComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      dispatching = false;
    }
  }

  function severityTone(severity: PreReviewSeverity): string {
    switch (severity) {
      case "critical":
        return "bg-danger/20 text-danger border-danger/35";
      case "high":
        return "bg-danger/12 text-danger border-danger/35";
      case "medium":
        return "bg-warn/15 text-warn border-warn/35";
      case "low":
        return "bg-surfaceHover text-textMuted border-edge";
    }
  }

  function severityLabel(severity: PreReviewSeverity): string {
    return severity.charAt(0).toUpperCase() + severity.slice(1);
  }

  $effect(() => {
    if (autoStart && !startedOnce && !initialState && repoPath.trim()) {
      startedOnce = true;
      void startScan();
    }
  });

  onDestroy(() => {
    if (state.running && state.runId) {
      void cancelPreReviewAgent(state.runId);
    }
    unlisten?.();
    unlisten = null;
  });
</script>

<aside
  class="flex h-full min-h-0 flex-col bg-surface/95 font-sans text-xs text-textPrimary"
  aria-label="Pre-review agent"
  data-testid="pre-review-drawer"
>
  <!-- Drawer Header & Progress Strip -->
  <div class="shrink-0 bg-surfaceHover/35 px-3 py-2.5">
    <div class="mb-2 flex items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-2">
        <Bot size={15} class="shrink-0 text-accent" />
        <h2 class="truncate text-sm font-semibold text-textPrimary">Pre-review agent</h2>
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        {#if state.running}
          <button
            type="button"
            class="gp-btn"
            data-variant="danger"
            data-size="sm"
            disabled={state.cancelling}
            onclick={() => void stopScan()}
            data-testid="pre-review-stop"
          >
            <Square size={11} />
            <span>{state.cancelling ? "Stopping…" : "Stop scan"}</span>
          </button>
        {:else}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={!repoPath.trim()}
            onclick={() => void startScan()}
            data-testid="pre-review-rerun"
          >
            <RefreshCw size={12} />
            <span>{state.stage === "idle" ? "Run scan" : "Re-run"}</span>
          </button>
        {/if}
        {#if onClose}
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            onclick={onClose}
            aria-label="Close pre-review drawer"
            data-testid="pre-review-close"
          >
            <X size={14} />
          </button>
        {/if}
      </div>
    </div>

    <!-- 3-Stage Verification Progress Strip -->
    <ol class="flex flex-col gap-1 text-meta text-textMuted" data-testid="pre-review-steps">
      <li class="flex items-center gap-1.5">
        {#if step1Status === "done"}
          <CheckCircle2 size={13} class="shrink-0 text-ok" />
        {:else if step1Status === "active"}
          <Loader2 size={13} class="shrink-0 animate-spin text-accent" />
        {:else}
          <Circle size={13} class="shrink-0 text-faint" />
        {/if}
        <span>
          1. Scan {state.filesTotal > 0 ? `${state.filesTotal} file${state.filesTotal === 1 ? "" : "s"}` : "diff partitions"}
        </span>
      </li>
      <li class="flex items-center gap-1.5">
        {#if step2Status === "done"}
          <CheckCircle2 size={13} class="shrink-0 text-ok" />
        {:else if step2Status === "active"}
          <Loader2 size={13} class="shrink-0 animate-spin text-accent" />
        {:else}
          <Circle size={13} class="shrink-0 text-faint" />
        {/if}
        <span>
          2. Verify {state.candidatesFound} candidate{state.candidatesFound === 1 ? "" : "s"} with read-only tools
        </span>
      </li>
      <li class="flex items-center gap-1.5">
        {#if step3Status === "done"}
          <CheckCircle2 size={13} class="shrink-0 text-ok" />
        {:else if step3Status === "active"}
          <Loader2 size={13} class="shrink-0 animate-spin text-accent" />
        {:else}
          <Circle size={13} class="shrink-0 text-faint" />
        {/if}
        <span>3. Synthesize findings</span>
      </li>
    </ol>

    {#if state.running && state.message}
      <div
        class="mt-2 truncate rounded border border-edgeSoft bg-background/70 px-2 py-1 font-mono text-micro text-textMuted"
        role="status"
        data-testid="pre-review-live-message"
      >
        {state.message}
      </div>
    {/if}
  </div>

  <!-- Filter & Queue Dispatch Bar -->
  {#if state.findings.length > 0 || queuedComments.length > 0}
    <div class="flex shrink-0 flex-wrap items-center gap-1.5 bg-background/50 px-3 py-1.5">
      {#each ["all", "critical", "high", "medium", "low"] as const as sev}
        <button
          type="button"
          class="rounded px-1.5 py-0.5 text-micro font-medium transition-colors {severityFilter === sev
            ? 'bg-accent/20 text-accent'
            : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
          onclick={() => (severityFilter = sev)}
          data-testid={`pre-review-filter-${sev}`}
        >
          {sev === "all" ? "All" : severityLabel(sev)}
        </button>
      {/each}
      <span class="mx-0.5 h-3 w-px bg-edge"></span>
      {#each ["all", "verified", "likely"] as const as conf}
        <button
          type="button"
          class="rounded px-1.5 py-0.5 text-micro font-medium transition-colors {confidenceFilter === conf
            ? 'bg-ok/20 text-ok'
            : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
          onclick={() => (confidenceFilter = conf)}
          data-testid={`pre-review-conf-${conf}`}
        >
          {conf === "all" ? "Any conf." : conf === "verified" ? "Verified" : "Likely"}
        </button>
      {/each}
      {#if queuedComments.length > 0}
        <div class="ml-auto flex items-center gap-1">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={dispatching}
            onclick={() => void dispatchQueued("terminal")}
            data-testid="pre-review-dispatch-terminal"
          >
            <Send size={11} />
            <span>Send {queuedComments.length} to agent</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={dispatching}
            onclick={() => void dispatchQueued("mavi")}
            data-testid="pre-review-dispatch-mavi"
          >
            Mavi
          </button>
        </div>
      {/if}
    </div>
  {/if}

  <!-- Findings Body -->
  <div class="min-h-0 flex-1 space-y-2.5 overflow-y-auto p-3" data-testid="pre-review-findings-list">
    {#if state.error}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="pre-review-error">
        {state.error}
      </div>
    {/if}

    {#if state.warnings.length > 0}
      <div class="gp-notice space-y-0.5" data-tone="warn" role="status">
        {#each state.warnings as warning}
          <div>{warning}</div>
        {/each}
      </div>
    {/if}

    {#if visibleFindings.length === 0 && !state.running && !state.error}
      <div class="rounded-lg border border-edgeSoft bg-background/50 p-4 text-center text-meta text-textMuted">
        {#if state.stage === "idle"}
          Run the read-only pre-review agent to scan diff partitions and verify cross-file callers.
        {:else if state.findings.length > 0}
          All {state.findings.length} finding{state.findings.length === 1 ? "" : "s"} hidden by current filters or dismissed.
        {:else}
          No verified defects found.
        {/if}
      </div>
    {/if}

    {#each visibleFindings as finding (finding.id)}
      {@const isExpanded = expandedEvidence.has(finding.id)}
      {@const isPromoted = promotedIds.has(finding.id)}
      <article
        class="flex flex-col gap-2 rounded-lg border border-edge bg-background/85 p-3"
        data-testid="pre-review-finding-card"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-1.5">
            <span
              class="rounded border px-1.5 py-0.5 text-micro font-medium {severityTone(finding.severity)}"
            >
              {severityLabel(finding.severity)}
            </span>
            <span
              class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-micro font-medium {finding.confidence === 'verified'
                ? 'bg-ok/15 text-ok'
                : 'bg-warn/15 text-warn'}"
            >
              <ShieldCheck size={11} />
              {finding.confidence === "verified" ? "Verified" : "Likely"}
            </span>
          </div>
          <button
            type="button"
            class="truncate font-mono text-micro text-accent hover:underline"
            onclick={() => onSelectLocation?.(finding.filePath, finding.startLine, finding.endLine)}
            title={`Jump to ${finding.filePath}:${finding.startLine}`}
          >
            {finding.filePath}:{finding.startLine}{finding.endLine > finding.startLine ? `-${finding.endLine}` : ""}
          </button>
        </div>

        <div class="text-xs font-semibold text-textPrimary">{finding.title}</div>
        <p class="text-meta leading-relaxed text-textPrimary/90">{finding.description}</p>

        <!-- Collapsible Verification Evidence -->
        <div class="overflow-hidden rounded border border-edgeSoft bg-surface/60">
          <button
            type="button"
            class="flex w-full items-center justify-between px-2.5 py-1.5 text-micro font-medium text-textMuted hover:bg-surfaceHover/60 hover:text-textPrimary"
            onclick={() => toggleEvidence(finding.id)}
            aria-expanded={isExpanded}
            data-testid="pre-review-toggle-evidence"
          >
            <span>Verification evidence ({finding.verificationTrace.length} step{finding.verificationTrace.length === 1 ? "" : "s"})</span>
            {#if isExpanded}
              <ChevronDown size={13} />
            {:else}
              <ChevronRight size={13} />
            {/if}
          </button>
          {#if isExpanded}
            <div class="space-y-1.5 bg-background/40 px-2.5 py-2 font-mono text-micro text-textMuted">
              {#if finding.evidenceSummary}
                <div class="text-textPrimary">{finding.evidenceSummary}</div>
              {/if}
              {#each finding.verificationTrace as step}
                <div class="space-y-0.5 pt-1 first:pt-0">
                  <div class="text-textPrimary/85">
                    <span class="text-accent">{step.tool}</span>: {step.summary}
                  </div>
                  {#if step.snippet}
                    <pre class="overflow-x-auto whitespace-pre-wrap rounded bg-background/70 p-1.5 text-micro text-textMuted">{step.snippet}</pre>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <div class="flex items-center gap-2 pt-0.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={isPromoted}
            onclick={() => promoteFinding(finding)}
            data-testid="pre-review-promote"
          >
            {isPromoted ? "Added to review queue" : "Add to review queue"}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => dismissFinding(finding.id)}
            data-testid="pre-review-dismiss"
          >
            Dismiss
          </button>
        </div>
      </article>
    {/each}
  </div>

  <!-- Drawer Footer Stats -->
  <footer
    class="flex shrink-0 items-center justify-between bg-surfaceHover/35 px-3 py-2 text-micro text-textMuted tabular-nums"
    data-testid="pre-review-footer"
  >
    <span>
      {state.toolCallsUsed} read-only tool call{state.toolCallsUsed === 1 ? "" : "s"} · {formatElapsedSeconds(state.elapsedMs)} · {formatTokenCount(state.promptTokens, state.completionTokens)} · {state.falsePositivesFiltered} false positive{state.falsePositivesFiltered === 1 ? "" : "s"} filtered
    </span>
  </footer>
</aside>
