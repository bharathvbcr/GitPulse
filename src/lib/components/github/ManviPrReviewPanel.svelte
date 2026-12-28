<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  import {
    DEFAULT_MANVI_BUDGET_USD,
    formatNanoUsd,
    manviVerdictTone,
    runManviPrReview,
    usdToNanoUsd,
    type LappiMode,
    type PRReviewResult,
  } from "../../github/manviReview";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { SvelteSet } from "svelte/reactivity";

  interface Props {
    repoPath: string;
    baseRef: string;
    headRef: string;
    pullNumber?: number;
    repository?: string;
    title?: string;
    description?: string;
    disabled?: boolean;
    /** Optional pre-populated review result (also used for testing/controlled display). */
    result?: PRReviewResult | null;
    onResult?: (result: PRReviewResult) => void;
    onCopyText?: (text: string) => void;
  }

  let {
    repoPath,
    baseRef,
    headRef,
    pullNumber,
    repository,
    title,
    description,
    disabled = false,
    result = null,
    onResult,
    onCopyText,
  }: Props = $props();

  let egressConsent = $state(false);
  let budgetUsd = $state(String(DEFAULT_MANVI_BUDGET_USD));
  let lappiMode = $state<LappiMode>("shadow");
  let running = $state(false);
  let runError = $state<string | null>(null);
  let localResult = $state<PRReviewResult | null>(null);
  let dismissedUnanchored = new SvelteSet<string>();

  const activeResult = $derived(localResult ?? result);
  const budgetNanoUsd = $derived(usdToNanoUsd(Number(budgetUsd)));
  const canStart = $derived(
    !disabled &&
      !running &&
      egressConsent &&
      budgetNanoUsd > 0 &&
      baseRef.trim().length > 0 &&
      headRef.trim().length > 0,
  );

  const visibleUnanchored = $derived(
    (activeResult?.unanchored_findings ?? []).filter((item) => !dismissedUnanchored.has(item)),
  );

  async function startReview() {
    if (!canStart) return;
    running = true;
    runError = null;
    try {
      const next = await runManviPrReview(repoPath, {
        checkout_path: repoPath,
        base_sha: baseRef.trim(),
        head_sha: headRef.trim(),
        budget_envelope: {
          max_spend_nano_usd: budgetNanoUsd,
        },
        egress_consent: {
          approved: egressConsent,
        },
        lappi_mode: lappiMode,
        ...(pullNumber !== undefined ? { pull_number: pullNumber } : {}),
        ...(repository ? { repository } : {}),
        ...(title ? { title } : {}),
        ...(description ? { description } : {}),
      });
      localResult = next;
      dismissedUnanchored.clear();
      onResult?.(next);
    } catch (err) {
      const copy = describeFailure({ verb: "run Manvi PR review for", object: headRef }, err);
      runError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      running = false;
    }
  }

  function copyUnanchored(text: string) {
    if (onCopyText) {
      onCopyText(text);
    } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text);
    }
  }
</script>

<div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2" data-testid="manvi-pr-review-panel">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex flex-wrap items-center gap-2">
      <span class="gp-label">Manvi AI PR Review</span>
      {#if activeResult?.verdict}
        <span
          class="gp-chip"
          data-tone={manviVerdictTone(activeResult.verdict.recommendation)}
          data-testid="manvi-review-verdict"
        >
          {activeResult.verdict.recommendation.replaceAll("_", " ")}
        </span>
      {/if}
      {#if activeResult?.redaction}
        <span class="gp-chip" data-tone="accent" data-testid="manvi-review-redaction">
          redaction: {activeResult.redaction}
        </span>
      {/if}
      {#if activeResult?.attestation}
        <span
          class="gp-chip"
          data-tone="ok"
          title={`Signed by ${activeResult.attestation.key_id}`}
          data-testid="manvi-review-attestation"
        >
          attested ({activeResult.attestation.key_id})
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant="primary"
      disabled={!canStart}
      data-testid="manvi-review-run-btn"
      onclick={() => void startReview()}
    >
      {running ? "Running Manvi review…" : "Run Manvi review"}
    </button>
  </div>

  <div class="flex flex-wrap items-center gap-3 text-micro text-textMuted">
    <label class="flex items-center gap-1.5">
      <span>Budget ($)</span>
      <input
        type="number"
        min="0.05"
        step="0.05"
        class="gp-field w-20 text-micro!"
        data-size="sm"
        aria-label="Manvi budget ceiling USD"
        data-testid="manvi-budget-input"
        bind:value={budgetUsd}
        disabled={running || disabled}
      />
    </label>
    <label class="flex items-center gap-1.5">
      <span>Lappi mode</span>
      <select
        class="gp-select text-micro!"
        data-size="sm"
        aria-label="Manvi Lappi mode"
        data-testid="manvi-lappi-mode"
        bind:value={lappiMode}
        disabled={running || disabled}
      >
        <option value="shadow">shadow</option>
        <option value="enforce">enforce</option>
        <option value="off">off</option>
        <option value="local-only">local-only</option>
      </select>
    </label>
    <Checkbox
      label="Approve remote model egress"
      ariaLabel="Approve remote model egress for Manvi PR review"
      testId="manvi-egress-consent"
      checked={egressConsent}
      disabled={running || disabled}
      onchange={(next) => (egressConsent = next)}
    />
  </div>

  {#if !egressConsent}
    <div class="text-micro text-textMuted" data-testid="manvi-egress-hint">
      Confirm egress consent before starting a Manvi PR review.
    </div>
  {/if}

  {#if runError}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="manvi-review-error">
      {runError}
    </div>
  {/if}

  {#if activeResult}
    {#if activeResult.degraded.length > 0}
      <div class="gp-notice flex flex-col gap-1" data-tone="warn" role="alert" data-testid="manvi-review-degraded">
        <span class="font-medium">Degraded review ({activeResult.degraded.length} warning{activeResult.degraded.length === 1 ? "" : "s"}) — inspect carefully before approving.</span>
        {#each activeResult.degraded as item, idx (idx)}
          <span class="text-micro font-mono">
            {item.code}{item.reviewer_id ? ` [${item.reviewer_id}]` : ""}{item.detail ? `: ${item.detail}` : ""}
          </span>
        {/each}
      </div>
    {/if}

    {#if activeResult.files_omitted.length > 0}
      <div class="gp-notice flex flex-col gap-1" data-tone="warn" role="status" data-testid="manvi-review-omitted">
        <span class="font-medium">{activeResult.files_omitted.length} file{activeResult.files_omitted.length === 1 ? "" : "s"} omitted from review</span>
        <div class="flex flex-wrap gap-1.5 text-micro font-mono">
          {#each activeResult.files_omitted as omitted (omitted.path)}
            <span>{omitted.path} ({omitted.reason})</span>
          {/each}
        </div>
      </div>
    {/if}

    {#if activeResult.summary}
      <p class="text-micro text-textPrimary whitespace-pre-wrap" data-testid="manvi-review-summary">
        {activeResult.summary}
      </p>
    {/if}

    <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro font-mono text-textMuted" data-testid="manvi-review-budget">
      <span>Spend: {formatNanoUsd(activeResult.budget.settled_nano_usd)} / {formatNanoUsd(activeResult.budget.ceiling_nano_usd)}</span>
      <span>Tokens: {activeResult.budget.input_tokens} in / {activeResult.budget.output_tokens} out</span>
      {#if activeResult.budget.inference_tier}
        <span>Tier: {activeResult.budget.inference_tier}</span>
      {/if}
      <span>Inline findings: {activeResult.comments.length}</span>
    </div>

    {#if visibleUnanchored.length > 0}
      <div class="rounded border border-warn/35 bg-warn/5 p-2 space-y-1.5" data-testid="manvi-unanchored-tray">
        <div class="text-micro font-medium text-textPrimary">
          Unanchored findings ({visibleUnanchored.length})
        </div>
        <ul class="space-y-1">
          {#each visibleUnanchored as finding (finding)}
            <li class="flex items-start justify-between gap-2 text-micro text-textPrimary" data-testid="manvi-unanchored-item">
              <span class="min-w-0 flex-1 whitespace-pre-wrap break-words">{finding}</span>
              <span class="flex items-center gap-1 shrink-0">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="ghost"
                  onclick={() => copyUnanchored(finding)}
                >Copy</button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="ghost"
                  onclick={() => dismissedUnanchored.add(finding)}
                >Dismiss</button>
              </span>
            </li>
          {/each}
        </ul>
      </div>
    {/if}
  {/if}
</div>
