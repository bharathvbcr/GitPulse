<script lang="ts">
  import { describeFailure } from "../ui/copy/describeFailure";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import type { AddReviewCommentInput } from "../diff/reviewComments";
  import {
    formatNanoUsd,
    isBlockingManviComment,
    isBlockingPreReviewFinding,
    isBlockingPrGateFinding,
    isPrGateDegraded,
    isPrGatePassed,
    manviCommentToCommentInput,
    preReviewFindingToCommentInput,
    prGateFindingToCommentInput,
    prGateToPreReviewReport,
    runManviPrReview,
    runPreReviewScan,
    runPrGateLocal,
    usdToNanoUsd,
    type ManviPrReviewReport,
    type PreReviewReport,
    type PrGateLocalReport,
  } from "../workbench/preReview";

  let {
    repoPath,
    baseOid,
    headOid,
    branch,
    diffText = "",
    repository,
    pullNumber,
    title,
    description,
    commentsCount = 0,
    sendingComments = false,
    onAddComment,
    onSendComments,
    onReportChange,
  }: {
    repoPath: string;
    baseOid: string;
    headOid: string;
    branch: string;
    diffText?: string;
    repository?: string;
    pullNumber?: number;
    title?: string;
    description?: string;
    commentsCount?: number;
    sendingComments?: boolean;
    onAddComment: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onSendComments?: (target: "terminal" | "mavi") => void;
    onReportChange?: (report: PreReviewReport | null) => void;
  } = $props();

  let gateReport = $state<PrGateLocalReport | null>(null);
  let scanReport = $state<PreReviewReport | null>(null);
  let gateRunning = $state(false);
  let gateError = $state<string | null>(null);
  let gateGuard: AsyncGuard | null = null;

  let showAgentConfirm = $state(false);
  let spendCapUsd = $state("0.50");
  let agentRunning = $state(false);
  let agentError = $state<string | null>(null);
  let agentReport = $state<ManviPrReviewReport | null>(null);
  let agentGuard: AsyncGuard | null = null;

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  $effect(() => {
    void `${repoPath}:${baseOid}:${headOid}`;
    gateGuard?.cancel();
    agentGuard?.cancel();
    gateReport = null;
    scanReport = null;
    gateRunning = false;
    gateError = null;
    showAgentConfirm = false;
    agentRunning = false;
    agentError = null;
    agentReport = null;
    onReportChange?.(null);
    return () => {
      gateGuard?.cancel();
      agentGuard?.cancel();
    };
  });

  async function handleRunPrGate() {
    if (gateRunning) return;
    gateGuard?.cancel();
    const guard = createAsyncGuard();
    gateGuard = guard;
    gateRunning = true;
    gateError = null;
    try {
      const hasShas = /^[0-9a-f]{40}$/.test(baseOid.trim()) && /^[0-9a-f]{40}$/.test(headOid.trim());
      if (hasShas) {
        const nextGate = await runPrGateLocal(repoPath, baseOid.trim(), headOid.trim());
        if (!guard.isLive()) return;
        gateReport = nextGate;
        if (!nextGate.binary_available) {
          const fallback = await runPreReviewScan({
            branch,
            baseOid: baseOid.trim(),
            headOid: headOid.trim(),
            diffText,
            repoPath,
          });
          if (!guard.isLive()) return;
          scanReport = fallback;
          onReportChange?.(fallback);
        } else {
          scanReport = null;
          onReportChange?.(prGateToPreReviewReport(branch, nextGate));
        }
      } else {
        const fallback = await runPreReviewScan({
          branch,
          baseOid,
          headOid,
          diffText,
          repoPath,
        });
        if (!guard.isLive()) return;
        gateReport = null;
        scanReport = fallback;
        onReportChange?.(fallback);
      }
    } catch (error) {
      if (guard.isLive()) {
        gateError = failure("run", "local PR Gate", error);
      }
    } finally {
      if (guard.isLive()) gateRunning = false;
    }
  }

  async function handleRunAgentPreReview() {
    if (agentRunning) return;
    const capUsd = Number.parseFloat(spendCapUsd);
    const maxSpendNanoUsd = usdToNanoUsd(capUsd);
    if (maxSpendNanoUsd <= 0) {
      agentError = "Enter a strictly positive USD spend cap (for example 0.50) before running agent pre-review.";
      return;
    }
    agentGuard?.cancel();
    const guard = createAsyncGuard();
    agentGuard = guard;
    agentRunning = true;
    agentError = null;
    showAgentConfirm = false;
    try {
      const next = await runManviPrReview({
        repoPath,
        baseSha: baseOid.trim(),
        headSha: headOid.trim(),
        maxSpendNanoUsd,
        branch,
        repository: repository ?? null,
        pullNumber: pullNumber ?? null,
        title: title ?? null,
        description: description ?? null,
      });
      if (!guard.isLive()) return;
      agentReport = next;
      onReportChange?.(next.pre_review_report);
    } catch (error) {
      if (guard.isLive()) {
        agentError = failure("run", "Manvi agent pre-review", error);
      }
    } finally {
      if (guard.isLive()) agentRunning = false;
    }
  }

  const tier1BlockingGate = $derived(
    gateReport ? gateReport.findings.filter(isBlockingPrGateFinding) : [],
  );
  const tier1BlockingScan = $derived(
    scanReport ? scanReport.findings.filter(isBlockingPreReviewFinding) : [],
  );
  const tier2Blocking = $derived(
    agentReport ? agentReport.comments.filter(isBlockingManviComment) : [],
  );

  function queueAllBlockingTier1() {
    if (gateReport && gateReport.binary_available) {
      for (const f of tier1BlockingGate) onAddComment(prGateFindingToCommentInput(f));
    } else if (scanReport) {
      for (const f of tier1BlockingScan) onAddComment(preReviewFindingToCommentInput(f));
    }
  }

  function queueAllBlockingTier2() {
    if (!agentReport) return;
    for (const c of tier2Blocking) onAddComment(manviCommentToCommentInput(c));
  }

  const tier1Passed = $derived(
    gateReport !== null
      ? isPrGatePassed(gateReport)
      : scanReport !== null
        ? !scanReport.degraded && scanReport.recommendation === "approve"
        : false,
  );
  const tier1Degraded = $derived(
    (gateReport !== null && isPrGateDegraded(gateReport)) || (scanReport !== null && scanReport.degraded),
  );
</script>

<div class="space-y-3 text-xs" data-testid="pre-review-panel">
  <div class="flex flex-wrap items-center gap-2">
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={gateRunning}
      data-testid="run-pr-gate-btn"
      onclick={() => void handleRunPrGate()}
    >
      {gateRunning ? "Running PR Gate…" : "Run PR Gate"}
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={agentRunning}
      data-testid="run-agent-pre-review-btn"
      onclick={() => {
        agentError = null;
        showAgentConfirm = !showAgentConfirm;
      }}
    >
      {agentRunning ? "Running Agent Pre-Review…" : "Run Agent Pre-Review"}
    </button>
    <span class="text-micro text-textMuted">
      Tier 1 runs locally (zero sign-in, read-only). Tier 2 is opt-in BYOK with an explicit spend cap.
    </span>
  </div>

  {#if showAgentConfirm}
    <div class="rounded-lg border border-edge bg-surface p-2.5 space-y-2" data-testid="agent-pre-review-confirm">
      <div class="text-micro text-textMuted">
        Manvi <code>work.review.pr</code> runs read-only multi-persona review through your configured BYOK provider with egress secret redaction and Ed25519 attestation.
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <label class="inline-flex items-center gap-1.5 text-micro">
          <span>Max spend (USD)</span>
          <input
            type="number"
            min="0.01"
            step="0.05"
            class="gp-field w-24"
            aria-label="Max spend in USD"
            bind:value={spendCapUsd}
            data-testid="agent-spend-cap-input"
          />
        </label>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={agentRunning}
          data-testid="confirm-agent-pre-review-btn"
          onclick={() => void handleRunAgentPreReview()}
        >
          Confirm &amp; run
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => (showAgentConfirm = false)}
        >
          Cancel
        </button>
      </div>
    </div>
  {/if}

  {#if commentsCount > 0 && onSendComments}
    <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pre-review-comments-bar">
      <span class="gp-chip" data-tone="accent">
        {commentsCount} review comment{commentsCount === 1 ? "" : "s"} queued
      </span>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pre-review-send-terminal"
        onclick={() => onSendComments("terminal")}
      >
        Send {commentsCount} to agent
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pre-review-send-mavi"
        onclick={() => onSendComments("mavi")}
      >
        Open in Mavi
      </button>
    </div>
  {/if}

  {#if gateError}
    <div class="gp-notice" data-tone="danger" role="alert">{gateError}</div>
  {/if}

  {#if gateReport || scanReport}
    <div class="rounded-lg border border-edge bg-surface p-2.5 space-y-2" data-testid="tier1-gate-section">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <span class="font-medium">Tier 1 · Deterministic PR Gate</span>
          {#if tier1Degraded}
            <span class="gp-chip" data-tone="warn" data-testid="tier1-status-badge">Degraded</span>
          {:else if tier1Passed}
            <span class="gp-chip" data-tone="ok" data-testid="tier1-status-badge">Passed</span>
          {:else}
            <span class="gp-chip" data-tone="danger" data-testid="tier1-status-badge">Blocking findings</span>
          {/if}
        </div>
        {#if (gateReport && gateReport.binary_available && tier1BlockingGate.length > 0) || (!gateReport?.binary_available && tier1BlockingScan.length > 0)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pre-review-queue-blocking-btn"
            onclick={queueAllBlockingTier1}
          >
            Queue all blocking findings ({gateReport?.binary_available ? tier1BlockingGate.length : tier1BlockingScan.length})
          </button>
        {/if}
      </div>

      {#if tier1Degraded}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="tier1-degraded-warning">
          {#if scanReport?.degraded_reason}
            {scanReport.degraded_reason}
          {:else if gateReport?.degraded.length}
            {gateReport.degraded.map((d) => `${d.code}: ${d.message}`).join(" · ")}
          {:else}
            PR Gate ran in degraded mode; results are incomplete and cannot be treated as a clean pass.
          {/if}
        </div>
      {/if}

      {#if gateReport && gateReport.binary_available}
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
          <span>changed: {gateReport.summary.changed_files}</span>
          <span>blocking: {gateReport.summary.blocking_findings}</span>
          <span>advisory: {gateReport.summary.advisory_findings}</span>
          <span>blast impacted: {gateReport.blast.impacted_count}</span>
          <span>affected tests: {gateReport.blast.affected_tests.length}</span>
          {#if gateReport.sensitive_paths.length > 0}
            <span>sensitive paths: {gateReport.sensitive_paths.length}</span>
          {/if}
        </div>
        {#if gateReport.blast.affected_tests.length > 0}
          <div class="text-micro text-textMuted">
            <span class="font-medium">Affected tests:</span>
            <span class="font-mono">{gateReport.blast.affected_tests.slice(0, 8).join(", ")}</span>
          </div>
        {/if}
        {#if gateReport.findings.length > 0}
          <ul class="space-y-1.5" data-testid="tier1-findings-list">
            {#each gateReport.findings as finding}
              <li class="rounded border border-edge bg-background/60 p-2 flex flex-wrap items-start justify-between gap-2">
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-1.5 font-mono text-micro">
                    <span class="gp-chip" data-tone={isBlockingPrGateFinding(finding) ? "danger" : "warn"}>
                      {finding.hard_safety ? "hard-safety" : finding.severity || "finding"}
                    </span>
                    <span>{finding.path || "(pull request)"}:{finding.line || 1}</span>
                    {#if finding.gap_type}<span class="text-textMuted">· {finding.gap_type}</span>{/if}
                  </div>
                  <p class="text-xs">{finding.message}</p>
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="pre-review-add-comment-btn"
                  onclick={() => onAddComment(prGateFindingToCommentInput(finding))}
                >
                  Add as review comment
                </button>
              </li>
            {/each}
          </ul>
        {:else if tier1Passed}
          <p class="text-micro text-textMuted">No blocking or advisory findings detected by local PR Gate.</p>
        {/if}
      {:else if scanReport}
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
          <span>critical: {scanReport.counts.critical ?? 0}</span>
          <span>error: {scanReport.counts.error ?? 0}</span>
          <span>warning: {scanReport.counts.warning ?? 0}</span>
          <span>recommendation: {scanReport.recommendation}</span>
        </div>
        {#if scanReport.findings.length > 0}
          <ul class="space-y-1.5" data-testid="tier1-findings-list">
            {#each scanReport.findings as finding}
              <li class="rounded border border-edge bg-background/60 p-2 flex flex-wrap items-start justify-between gap-2">
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-1.5 font-mono text-micro">
                    <span class="gp-chip" data-tone={isBlockingPreReviewFinding(finding) ? "danger" : "warn"}>
                      {finding.severity} · {finding.category}
                    </span>
                    <span>{finding.file}:{finding.line}</span>
                  </div>
                  <p class="text-xs">{finding.message}</p>
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="pre-review-add-comment-btn"
                  onclick={() => onAddComment(preReviewFindingToCommentInput(finding))}
                >
                  Add as review comment
                </button>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="text-micro text-textMuted">Static fallback scan found no added secrets, debug leftovers, or placeholders.</p>
        {/if}
      {/if}
    </div>
  {/if}

  {#if agentError}
    <div class="gp-notice" data-tone="danger" role="alert">{agentError}</div>
  {/if}

  {#if agentReport}
    <div class="rounded-lg border border-edge bg-surface p-2.5 space-y-2" data-testid="tier2-agent-section">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <span class="font-medium">Tier 2 · Manvi Agent Pre-Review</span>
          {#if !agentReport.attestation_verified}
            <span class="gp-chip" data-tone="danger" data-testid="tier2-attestation-badge">Unverified attestation</span>
          {:else}
            <span class="gp-chip" data-tone="ok" data-testid="tier2-attestation-badge">
              Ed25519 verified{agentReport.ephemeral_key ? " (ephemeral)" : ""}
            </span>
          {/if}
          <span
            class="gp-chip"
            data-tone={!agentReport.attestation_verified || agentReport.verdict.recommendation === "changes_required"
              ? "danger"
              : agentReport.verdict.recommendation === "no_concerns_found" && !agentReport.degraded
                ? "ok"
                : "warn"}
            data-testid="tier2-verdict-badge"
          >
            {agentReport.verdict.recommendation === "no_concerns_found"
              ? "No concerns found"
              : agentReport.verdict.recommendation === "changes_required"
                ? "Changes required"
                : "Needs review"}
          </span>
        </div>
        {#if tier2Blocking.length > 0}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="tier2-queue-blocking-btn"
            onclick={queueAllBlockingTier2}
          >
            Queue all blocking findings ({tier2Blocking.length})
          </button>
        {/if}
      </div>

      {#if agentReport.degraded && agentReport.degraded_reason}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="tier2-degraded-warning">
          {agentReport.degraded_reason}
        </div>
      {/if}

      <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono" data-testid="tier2-spend-summary">
        <span>
          spend: {formatNanoUsd(agentReport.budget.review_nano_usd ?? agentReport.budget.settled_nano_usd)} / {formatNanoUsd(agentReport.budget.ceiling_nano_usd)}
        </span>
        <span>tokens: {agentReport.budget.input_tokens} in / {agentReport.budget.output_tokens} out</span>
        <span>files reviewed: {agentReport.files_reviewed.length}</span>
        {#if agentReport.files_omitted.length > 0}
          <span>omitted: {agentReport.files_omitted.length}</span>
        {/if}
        {#if agentReport.redaction}
          <span>redaction: {agentReport.redaction}</span>
        {/if}
      </div>

      {#if agentReport.files_omitted.length > 0}
        <div class="text-micro text-textMuted">
          <span class="font-medium">Omitted files:</span>
          <span class="font-mono">
            {agentReport.files_omitted.slice(0, 6).map((f) => `${f.path} (${f.reason})`).join(", ")}
          </span>
        </div>
      {/if}

      {#if agentReport.summary}
        <p class="text-xs whitespace-pre-line">{agentReport.summary}</p>
      {/if}

      {#if agentReport.comments.length > 0}
        <ul class="space-y-1.5" data-testid="tier2-comments-list">
          {#each agentReport.comments as comment}
            <li class="rounded border border-edge bg-background/60 p-2 flex flex-wrap items-start justify-between gap-2">
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5 font-mono text-micro">
                  <span class="gp-chip" data-tone={isBlockingManviComment(comment) ? "danger" : "neutral"}>
                    {comment.persona} · {comment.severity}
                  </span>
                  <span>{comment.path}:{comment.line}</span>
                </div>
                <p class="text-xs">{comment.body}</p>
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-testid="pre-review-add-comment-btn"
                onclick={() => onAddComment(manviCommentToCommentInput(comment))}
              >
                Add as review comment
              </button>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}
</div>
