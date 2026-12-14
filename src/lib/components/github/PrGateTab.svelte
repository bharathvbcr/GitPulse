<script lang="ts">
  /**
   * Unified PR Review Control Plane rendered inside the PullRequestDetail `Gate` tab.
   *
   * Execution tiers:
   * - `local-deterministic`: Free DevMap blast radius + `devcouncil pr-gate`
   *   (zero sign-in, zero paywalls, zero Manvi requirement).
   * - `local-byok`: Local Manvi sidecar `work.review.pr` multi-persona review
   *   with explicit positive `max_spend_nano_usd` budget ceiling, `flex` tier,
   *   DevMap call-graph slices, incremental SHA diffing, Ed25519 `dc.ReviewRecord`
   *   verification, and optional read-only `PRAutoFixResult` patch preview.
   *
   * Honesty & fail-closed invariants:
   * - Deterministic gate exit code 2, `outcome === "error"`, `!binary_available`,
   *   or any `degraded` item renders an amber degraded banner and NEVER passes.
   * - Missing Manvi sidecar, repo-local binary, budget ceiling hit, failed
   *   isolation probe, or invalid Ed25519 signature fails closed with an amber
   *   degraded warning while preserving deterministic gate results.
   * - `PRAutoFixResult` patches are read-only previews only — never applied or
   *   committed automatically.
   */
  import Checkbox from "../Checkbox.svelte";
  import type {
    PrGateFindingItem,
    PrGateLocalReport,
    PrGateRemoteCheck,
    PrInlineComment,
    PrReviewExecutionReport,
  } from "../../github/types";
  import type { ComposedBlastRadius } from "../../codeintel/blastCompose";
  import type { AddReviewCommentInput } from "../../diff/reviewComments";
  import LazyMount from "../LazyMount.svelte";
  import { loadBlastRadiusPanel } from "../lazyLoaders";
  import { shortHash } from "../../format";

  let {
    baseOid,
    headOid,
    remoteChecks = [],
    blast = null,
    blastLoading = false,
    changedFileCount = 0,
    report = null,
    running = false,
    runError = null,
    reviewReport = null,
    reviewRunning = false,
    reviewError = null,
    lastReviewedSha = null,
    busy = false,
    locked = false,
    onRunGate,
    onRunByokReview,
    onOpenWorktree,
    onCheckoutInPlace,
    onAddComment,
  }: {
    baseOid: string;
    headOid: string;
    remoteChecks?: PrGateRemoteCheck[];
    blast?: ComposedBlastRadius | null;
    blastLoading?: boolean;
    changedFileCount?: number;
    report?: PrGateLocalReport | null;
    running?: boolean;
    runError?: string | null;
    reviewReport?: PrReviewExecutionReport | null;
    reviewRunning?: boolean;
    reviewError?: string | null;
    lastReviewedSha?: string | null;
    busy?: boolean;
    locked?: boolean;
    onRunGate: () => void;
    onRunByokReview?: (options: { maxSpendNanoUsd: number; autoFixEnabled: boolean }) => void;
    onOpenWorktree: () => void;
    onCheckoutInPlace: () => void;
    onAddComment: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
  } = $props();

  const SHA40_RE = /^[0-9a-f]{40}$/;
  const hasValidShas = $derived(SHA40_RE.test(baseOid) && SHA40_RE.test(headOid));

  // Default budget ceiling: $0.25 (250,000,000 nano-USD). Must be strictly positive.
  let maxSpendUsdInput = $state("0.25");
  let autoFixEnabled = $state(false);

  const parsedBudgetNanoUsd = $derived.by(() => {
    const num = Number.parseFloat(maxSpendUsdInput);
    if (!Number.isFinite(num) || num <= 0) return 0;
    return Math.round(num * 1_000_000_000);
  });
  const hasValidBudget = $derived(parsedBudgetNanoUsd > 0);

  const isDegraded = $derived(
    report !== null &&
      (report.exit_code === 2 ||
        report.outcome === "error" ||
        !report.binary_available ||
        report.degraded.length > 0 ||
        report.blast.degraded.length > 0),
  );

  const isPassed = $derived(
    report !== null &&
      !isDegraded &&
      report.outcome === "success" &&
      report.exit_code === 0,
  );

  const isBlocked = $derived(
    report !== null &&
      !isDegraded &&
      (report.outcome === "failure" || report.exit_code === 1),
  );

  const blockingFindings = $derived(
    report ? report.findings.filter((f) => f.blocking || f.hard_safety) : [],
  );

  const reviewResult = $derived(reviewReport?.result ?? null);
  const reviewVerified = $derived(
    reviewReport !== null &&
      reviewReport.ok &&
      !reviewReport.degraded &&
      reviewReport.verification.verified &&
      reviewReport.verification.signature_valid &&
      reviewReport.verification.isolation_passed,
  );
  const reviewIsStale = $derived(
    Boolean(
      reviewResult?.reviewed_head_sha &&
        headOid &&
        reviewResult.reviewed_head_sha !== headOid,
    ),
  );
  const effectivePriorSha = $derived(
    lastReviewedSha && lastReviewedSha !== headOid
      ? lastReviewedSha
      : reviewIsStale
        ? reviewResult?.reviewed_head_sha ?? null
        : null,
  );

  function formatNanoUsd(nano: number): string {
    const usd = nano / 1_000_000_000;
    if (usd >= 0.01) return `$${usd.toFixed(4)}`;
    return `$${usd.toFixed(6)}`;
  }

  function remoteChipTone(state: string): string {
    switch (state) {
      case "success":
        return "ok";
      case "failure":
        return "danger";
      case "error":
      case "unknown":
        return "warn";
      default:
        return "neutral";
    }
  }

  function severityTone(severity: string): string {
    switch (severity.toLowerCase()) {
      case "blocker":
      case "error":
        return "danger";
      case "major":
      case "warning":
        return "warn";
      default:
        return "neutral";
    }
  }

  function findingToComment(finding: PrGateFindingItem): Omit<AddReviewCommentInput, "scopeKey"> {
    const line = finding.line > 0 ? finding.line : 1;
    const prefix = finding.hard_safety
      ? "[PR Gate hard-safety]"
      : finding.blocking
        ? "[PR Gate blocking]"
        : "[PR Gate advisory]";
    const typeTag = finding.gap_type ? ` (${finding.gap_type})` : "";
    return {
      filePath: finding.path || "(pull request)",
      startLine: line,
      endLine: line,
      side: "new",
      snippet: finding.evidence_redacted || `${finding.path || "PR"}:${line}`,
      note: `${prefix}${typeTag}: ${finding.message}`,
    };
  }

  function inlineCommentToReviewInput(comment: PrInlineComment): Omit<AddReviewCommentInput, "scopeKey"> {
    const line = comment.line > 0 ? comment.line : 1;
    return {
      filePath: comment.path || "(pull request)",
      startLine: line,
      endLine: line,
      side: comment.side === "LEFT" ? "old" : "new",
      snippet: `${comment.path || "PR"}:${line}`,
      note: comment.body,
    };
  }

  function addAllBlocking() {
    for (const finding of blockingFindings) {
      onAddComment(findingToComment(finding));
    }
  }

  function addAllPersonaComments() {
    if (!reviewResult) return;
    for (const comment of reviewResult.comments) {
      onAddComment(inlineCommentToReviewInput(comment));
    }
  }

  function triggerByokReview() {
    if (!onRunByokReview || !hasValidShas || !hasValidBudget || reviewRunning) return;
    onRunByokReview({
      maxSpendNanoUsd: parsedBudgetNanoUsd,
      autoFixEnabled,
    });
  }
</script>

<div class="space-y-3" data-testid="pr-gate-tab">
  <!-- Remote devcouncil/pr-gate status checks from GitHub statusCheckRollup -->
  {#if remoteChecks.length > 0}
    <div class="rounded-lg border border-edge bg-surface/50 px-2.5 py-2 space-y-1.5" data-testid="pr-gate-remote-checks">
      <div class="text-micro font-medium text-textMuted">Remote GitHub PR Gate checks</div>
      {#each remoteChecks as check, idx (`${check.context}:${idx}`)}
        <div class="flex flex-wrap items-center gap-2 text-meta">
          <span class="gp-chip" data-tone={remoteChipTone(check.state)} data-testid="pr-gate-remote-chip">
            {check.context}: {check.state}
          </span>
          {#if check.description}
            <span class="min-w-0 flex-1 truncate text-textMuted">{check.description}</span>
          {/if}
          {#if check.target_url}
            <a
              href={check.target_url}
              target="_blank"
              rel="noopener noreferrer"
              class="text-accent hover:underline shrink-0"
            >
              View on GitHub
            </a>
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  <!-- Local DevMap blast radius (zero sign-in, always local) -->
  <div class="space-y-1" data-testid="pr-gate-blast-section">
    <div class="flex items-center justify-between text-micro text-textMuted">
      <span>Local DevMap blast radius ({changedFileCount} changed {changedFileCount === 1 ? "file" : "files"})</span>
    </div>
    <LazyMount
      name="PR blast radius"
      load={loadBlastRadiusPanel}
      props={{ blast, loading: blastLoading, title: "PR blast radius" }}
    />
  </div>

  <!-- Tier 1: Local deterministic devcouncil pr-gate runner -->
  <div class="rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2.5" data-testid="pr-gate-local-section">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="space-y-0.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-meta font-medium text-textPrimary">Local DevCouncil PR Gate</span>
          <span class="gp-chip font-mono" data-tone="neutral" data-testid="tier-badge-local-deterministic">
            local-deterministic
          </span>
        </div>
        <div class="text-micro text-textMuted font-mono">
          {#if hasValidShas}
            {shortHash(baseOid)}…{shortHash(headOid)} · deterministic, zero sign-in
          {:else}
            Base/head 40-hex commit SHAs unavailable from GitHub metadata
          {/if}
        </div>
      </div>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={running || !hasValidShas}
          data-testid="pr-gate-run-btn"
          onclick={onRunGate}
        >
          {running ? "Running PR Gate…" : "Run PR Gate"}
        </button>
      </div>
    </div>

    {#if runError}
      <div class="gp-notice" data-tone="warn" role="alert" data-testid="pr-gate-run-error">
        <span>{runError}</span>
      </div>
    {/if}

    {#if report}
      <!-- Explicit degraded / exit-code-2 / missing-binary amber banner (never green/pass) -->
      {#if isDegraded}
        <div
          class="gp-notice flex flex-col gap-2"
          data-tone="warn"
          role="alert"
          data-testid="pr-gate-degraded-banner"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="gp-chip" data-tone="warn" data-testid="pr-gate-outcome-chip">
              degraded · exit {report.exit_code}
            </span>
            <span class="text-meta font-medium">
              {#if !report.binary_available}
                Local `devcouncil` binary is unavailable or blocked.
              {:else}
                PR Gate verification is incomplete (exit code {report.exit_code}) and cannot be treated as passed.
              {/if}
            </span>
          </div>
          {#if report.degraded.length > 0}
            <ul class="list-disc pl-4 space-y-0.5 text-micro" data-testid="pr-gate-degraded-list">
              {#each report.degraded as item, i (`${item.code}:${item.path}:${i}`)}
                <li>
                  <span class="font-mono">{item.code}</span>{#if item.path} ({item.path}){/if}: {item.message}
                </li>
              {/each}
            </ul>
          {/if}
          {#if report.blast.degraded.length > 0}
            <ul class="list-disc pl-4 space-y-0.5 text-micro">
              {#each report.blast.degraded as item, i (`blast:${item.code}:${item.path}:${i}`)}
                <li>
                  <span class="font-mono">blast/{item.code}</span>{#if item.path} ({item.path}){/if}: {item.message}
                </li>
              {/each}
            </ul>
          {/if}
          <div class="flex flex-wrap items-center gap-1.5 pt-1">
            <span class="text-micro text-textMuted">Missing local commits? Fetch this PR locally and re-run:</span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked}
              data-testid="pr-gate-open-worktree-btn"
              onclick={onOpenWorktree}
            >
              Open in new worktree
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked}
              data-testid="pr-gate-checkout-btn"
              onclick={onCheckoutInPlace}
            >
              Checkout in place
            </button>
          </div>
        </div>
      {:else}
        <div class="flex flex-wrap items-center gap-2" data-testid="pr-gate-outcome-row">
          {#if isPassed}
            <span class="gp-chip" data-tone="ok" data-testid="pr-gate-outcome-chip">
              passed · exit 0
            </span>
          {:else if isBlocked}
            <span class="gp-chip" data-tone="danger" data-testid="pr-gate-outcome-chip">
              blocked · exit {report.exit_code}
            </span>
          {:else}
            <span class="gp-chip" data-tone="neutral" data-testid="pr-gate-outcome-chip">
              {report.outcome || "unknown"} · exit {report.exit_code}
            </span>
          {/if}
          {#if report.status_description}
            <span class="text-meta text-textMuted">{report.status_description}</span>
          {/if}
        </div>
      {/if}

      <!-- Gates run -->
      {#if report.gates_run.length > 0}
        <div class="flex flex-wrap items-center gap-1.5 text-micro" data-testid="pr-gate-gates-run">
          <span class="text-textMuted">Gates run:</span>
          {#each report.gates_run as gate (gate)}
            <span class="gp-chip font-mono" data-tone="neutral">{gate}</span>
          {/each}
        </div>
      {/if}

      <!-- PR Gate Blast qualification -->
      {#if report.blast.available || report.blast.error}
        <div class="rounded-md border border-edgeSoft bg-background/50 px-2.5 py-1.5 text-micro space-y-1" data-testid="pr-gate-blast-qualification">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-medium text-textPrimary">Gate blast qualification</span>
            <span
              class="gp-chip"
              data-tone={report.blast.error || isDegraded ? "warn" : report.blast.complete ? "ok" : "neutral"}
            >
              {report.blast.error ? "error" : report.blast.complete ? "complete" : "partial"}
            </span>
            <span class="text-textMuted font-mono">
              {report.blast.changed_files_count} files · {report.blast.seeds_count} seeds · {report.blast.impacted_count} impacted · {report.blast.affected_tests.length} affected tests
            </span>
          </div>
          {#if report.blast.affected_tests.length > 0}
            <div class="text-textMuted font-mono truncate">
              Tests: {report.blast.affected_tests.slice(0, 5).join(", ")}{report.blast.affected_tests.length > 5 ? ` (+${report.blast.affected_tests.length - 5} more)` : ""}
            </div>
          {/if}
        </div>
      {/if}

      <!-- Sensitive paths & dependency paths -->
      {#if report.sensitive_paths.length > 0 || report.dependency_paths.length > 0}
        <div class="grid gap-2 sm:grid-cols-2 text-micro">
          {#if report.sensitive_paths.length > 0}
            <div class="rounded-md border border-edgeSoft bg-background/40 p-2 space-y-1" data-testid="pr-gate-sensitive-paths">
              <div class="font-medium text-warn">Sensitive paths ({report.sensitive_paths.length})</div>
              <ul class="space-y-0.5 font-mono text-textMuted">
                {#each report.sensitive_paths as path (path)}
                  <li class="truncate">{path}</li>
                {/each}
              </ul>
            </div>
          {/if}
          {#if report.dependency_paths.length > 0}
            <div class="rounded-md border border-edgeSoft bg-background/40 p-2 space-y-1" data-testid="pr-gate-dependency-paths">
              <div class="font-medium text-textPrimary">Dependency paths ({report.dependency_paths.length})</div>
              <ul class="space-y-0.5 font-mono text-textMuted">
                {#each report.dependency_paths as path (path)}
                  <li class="truncate">{path}</li>
                {/each}
              </ul>
            </div>
          {/if}
        </div>
      {/if}

      <!-- Findings list with send-to-review-comments bridge -->
      {#if report.findings.length > 0}
        <div class="space-y-1.5" data-testid="pr-gate-findings">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="text-micro font-medium text-textPrimary">
              Findings ({report.findings.length} total · {blockingFindings.length} blocking)
            </span>
            {#if blockingFindings.length > 0}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-gate-add-all-blocking"
                onclick={addAllBlocking}
              >
                Add {blockingFindings.length} blocking to review
              </button>
            {/if}
          </div>
          <div class="space-y-1.5">
            {#each report.findings as finding, idx (`${finding.id}:${finding.path}:${finding.line}:${idx}`)}
              <div
                class="rounded-md border border-edgeSoft bg-background/50 px-2.5 py-2 space-y-1"
                data-testid="pr-gate-finding-row"
              >
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
                  <span
                    class="gp-chip"
                    data-tone={finding.hard_safety || finding.blocking ? "danger" : "warn"}
                  >
                    {finding.hard_safety ? "hard-safety" : finding.blocking ? "blocking" : finding.severity || "advisory"}
                  </span>
                  {#if finding.gap_type}
                    <span class="font-mono text-textMuted">{finding.gap_type}</span>
                  {/if}
                  {#if finding.path}
                    <span class="font-mono text-textPrimary">
                      {finding.path}{#if finding.line > 0}:{finding.line}{/if}
                    </span>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-size="sm"
                    data-testid="pr-gate-add-finding-comment"
                    onclick={() => onAddComment(findingToComment(finding))}
                  >
                    Add to review
                  </button>
                </div>
                <div class="text-meta text-textPrimary/90">{finding.message}</div>
              </div>
            {/each}
          </div>
        </div>
      {:else if isPassed}
        <div class="text-micro text-textMuted" data-testid="pr-gate-no-findings">
          No findings reported across {report.summary.changed_files} changed {report.summary.changed_files === 1 ? "file" : "files"}.
        </div>
      {/if}
    {/if}
  </div>

  <!-- Tier 2: Local BYOK Multi-Persona Review via Managed Manvi Sidecar (`work.review.pr`) -->
  <div class="rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2.5" data-testid="pr-review-byok-section">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="space-y-0.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-meta font-medium text-textPrimary">Local BYOK Multi-Persona Review</span>
          <span class="gp-chip font-mono" data-tone="accent" data-testid="tier-badge-local-byok">
            local-byok
          </span>
          <span class="gp-chip font-mono" data-tone="neutral">flex tier</span>
        </div>
        <div class="text-micro text-textMuted">
          Managed Manvi checks (`work.review.pr`) · explicit spend ceiling · Ed25519 signed `dc.ReviewRecord`
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <label class="flex items-center gap-1 text-micro text-textMuted">
          <span>Max spend (USD)</span>
          <input
            type="number"
            min="0.01"
            step="0.05"
            aria-label="Maximum review spend in USD"
            bind:value={maxSpendUsdInput}
            class="gp-field w-20 text-micro font-mono"
            data-testid="pr-review-budget-input"
          />
        </label>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={reviewRunning || !hasValidShas || !hasValidBudget || !onRunByokReview}
          data-testid="pr-review-byok-run-btn"
          onclick={triggerByokReview}
        >
          {reviewRunning ? "Running local review…" : "Run local multi-persona review"}
        </button>
      </div>
    </div>

    <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
      <Checkbox
        checked={autoFixEnabled}
        label="Request read-only auto-fix preview (never applied or committed automatically)"
        ariaLabel="Request read-only auto-fix patch preview"
        testId="pr-review-autofix-toggle"
        onchange={(next) => {
          autoFixEnabled = next;
        }}
      />
      {#if effectivePriorSha}
        <span class="font-mono text-warn" data-testid="pr-review-incremental-hint">
          Incremental delta from {shortHash(effectivePriorSha)} → {shortHash(headOid)}
        </span>
      {/if}
    </div>

    {#if !hasValidBudget}
      <div class="gp-notice text-micro" data-tone="warn" role="alert" data-testid="pr-review-budget-invalid">
        <span>Enter a strictly positive spend ceiling (&gt; $0) before running `work.review.pr`.</span>
      </div>
    {/if}

    {#if reviewError}
      <div class="gp-notice text-micro" data-tone="warn" role="alert" data-testid="pr-review-run-error">
        <span>{reviewError}</span>
      </div>
    {/if}

    {#if reviewReport}
      {#if reviewReport.degraded || !reviewReport.ok}
        <div
          class="gp-notice flex flex-col gap-1.5 text-micro"
          data-tone="warn"
          role="alert"
          data-testid="pr-review-degraded-banner"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="gp-chip" data-tone="warn" data-testid="pr-review-status-chip">
              degraded · {reviewReport.error_code || "unverified"}
            </span>
            <span class="font-medium text-textPrimary">
              {#if !reviewReport.binary_available}
                Manvi checks engine is unavailable or blocked outside this repository. Deterministic PR Gate results above remain preserved.
              {:else}
                Local multi-persona review did not verify cleanly and cannot mark this PR as passed.
              {/if}
            </span>
          </div>
          {#if reviewReport.error_message}
            <div class="font-mono text-textMuted">{reviewReport.error_message}</div>
          {/if}
        </div>
      {/if}

      {#if reviewResult}
        <!-- Provenance + Stale SHA + Budget summary -->
        <div class="rounded-md border border-edgeSoft bg-background/50 p-2 space-y-2 text-micro" data-testid="pr-review-provenance">
          <div class="flex flex-wrap items-center gap-1.5">
            {#if reviewVerified}
              <span class="gp-chip" data-tone="ok" data-testid="pr-review-verified-badge">
                Ed25519 verified · isolation passed
              </span>
            {:else}
              <span class="gp-chip" data-tone="warn" data-testid="pr-review-unverified-badge">
                unverified · {reviewReport.verification.isolation_passed ? "signature check failed" : `isolation ${reviewResult.review_record.isolation.probe || "unknown"}`}
              </span>
            {/if}
            <span class="gp-chip font-mono" data-tone="neutral">
              key: {reviewResult.review_record.key_id || "none"}
            </span>
            <span class="gp-chip font-mono" data-tone="neutral" data-testid="pr-review-budget-summary">
              {formatNanoUsd(reviewResult.budget.settled_nano_usd)} / {formatNanoUsd(reviewResult.budget.ceiling_nano_usd)} · {reviewResult.budget.inference_tier || "flex"}
            </span>
            <span class="text-textMuted font-mono">
              {reviewResult.budget.input_tokens} in / {reviewResult.budget.output_tokens} out tok
            </span>
          </div>

          {#if reviewIsStale}
            <div class="gp-notice text-micro" data-tone="warn" data-testid="pr-review-stale-banner">
              <span>
                Stale review: evaluated {shortHash(reviewResult.reviewed_head_sha)}, current PR head is {shortHash(headOid)}. Re-run to review only the incremental delta.
              </span>
            </div>
          {/if}

          <!-- Incremental SHA delta summary -->
          <div class="flex flex-wrap items-center gap-2 font-mono text-textMuted" data-testid="pr-review-sha-delta">
            <span>Reviewed head: {shortHash(reviewResult.reviewed_head_sha)}</span>
            {#if reviewResult.incremental_from_sha}
              <span>· incremental from {shortHash(reviewResult.incremental_from_sha)}</span>
            {/if}
            <span>· {reviewResult.files_reviewed.length} reviewed</span>
            <span>· {reviewResult.files_skipped.length} skipped</span>
          </div>

          <!-- Per-persona reviewer runs -->
          {#if reviewResult.review_record.reviewers.length > 0}
            <div class="flex flex-wrap items-center gap-1.5" data-testid="pr-review-personas">
              <span class="text-textMuted">Personas:</span>
              {#each reviewResult.review_record.reviewers as reviewer (reviewer.id)}
                <span
                  class="gp-chip font-mono"
                  data-tone={reviewer.status === "completed" ? "ok" : "warn"}
                >
                  {reviewer.persona}: {reviewer.status}
                </span>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Inline comments with one-click send-to-review-comments -->
        {#if reviewResult.comments.length > 0}
          <div class="space-y-1.5" data-testid="pr-review-comments">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="text-micro font-medium text-textPrimary">
                Persona inline comments ({reviewResult.comments.length})
              </span>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-review-add-all-comments"
                onclick={addAllPersonaComments}
              >
                Add all {reviewResult.comments.length} to review
              </button>
            </div>
            {#each reviewResult.comments as comment, idx (`${comment.persona}:${comment.path}:${comment.line}:${idx}`)}
              <div class="rounded-md border border-edgeSoft bg-background/50 px-2.5 py-2 space-y-1" data-testid="pr-review-comment-row">
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
                  <span class="gp-chip" data-tone={severityTone(comment.severity)}>
                    {comment.severity}
                  </span>
                  <span class="gp-chip font-mono" data-tone="neutral">{comment.persona}</span>
                  <span class="font-mono text-textPrimary">{comment.path}:{comment.line}</span>
                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-size="sm"
                    data-testid="pr-review-add-comment"
                    onclick={() => onAddComment(inlineCommentToReviewInput(comment))}
                  >
                    Add to review
                  </button>
                </div>
                <div class="text-meta text-textPrimary/90">{comment.body}</div>
              </div>
            {/each}
          </div>
        {/if}

        <!-- Optional read-only PRAutoFixResult patch preview (never applied automatically) -->
        {#if reviewResult.auto_fix && reviewResult.auto_fix.requested}
          <div class="rounded-md border border-edgeSoft bg-background/50 p-2 space-y-1.5 text-micro" data-testid="pr-review-autofix-preview">
            <div class="flex flex-wrap items-center gap-2">
              <span class="font-medium text-textPrimary">Read-only auto-fix patch preview</span>
              <span class="gp-chip" data-tone={reviewResult.auto_fix.verified ? "ok" : "warn"}>
                {reviewResult.auto_fix.verified ? "verified patch (read-only)" : "not verified"}
              </span>
              <span class="text-textMuted">Not applied or committed automatically</span>
            </div>
            {#if reviewResult.auto_fix.skipped_reason}
              <div class="text-textMuted">{reviewResult.auto_fix.skipped_reason}</div>
            {/if}
            {#if reviewResult.auto_fix.verify_summary}
              <div class="font-mono text-textMuted">{reviewResult.auto_fix.verify_summary}</div>
            {/if}
            {#if reviewResult.auto_fix.verified && reviewResult.auto_fix.patch_diff}
              <pre class="max-h-48 overflow-auto rounded border border-edge bg-background p-2 font-mono text-meta text-textPrimary whitespace-pre-wrap" data-testid="pr-review-autofix-diff">{reviewResult.auto_fix.patch_diff}</pre>
            {/if}
          </div>
        {/if}
      {/if}
    {/if}
  </div>
</div>
