<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Manvi's review of the open pull request. Renders nothing until the setting
   * is read as on. The result lives here only, and another pull request or a
   * newer commit clears it. Text Manvi returned is shown as plain text.
   */
  import { untrack } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Loader from "@lucide/svelte/icons/loader";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { SEVERITY_LABELS, severityTone } from "../../diff/aiReview";
  import {
    coverageNote,
    findingPlace,
    manviReviewTarget,
    recommendationChip,
    requestManviReview,
    type ManviReview,
  } from "../../github/manviReview";
  import { aiReadiness, describeAiTarget, harnessStore } from "../../stores/harnessStore";
  import { askConfirm } from "../../stores/modalStore";
  import { getToolConfig } from "../../tools/externalTools";
  import { describeFailure } from "../../ui/copy/describeFailure";

  let {
    repoPath,
    number,
    headOid,
    enabled: given = undefined,
    review: shown = undefined,
    onJump = undefined,
  }: {
    repoPath: string | null;
    number: number;
    headOid: string;
    /** The setting, when the caller already knows it. */
    enabled?: boolean;
    /** A review to show as it is. */
    review?: ManviReview;
    /** Opens the diff at a line. Left out while the diff is of another commit. */
    onJump?: (path: string, line: number) => void;
  } = $props();

  let stored = $state(false);
  let made = $state<ManviReview | null>(null);
  let running = $state(false);
  let error = $state("");
  let guard: AsyncGuard | null = null;

  const enabled = $derived(given ?? stored);
  const review = $derived(shown ?? made);
  const target = $derived(manviReviewTarget($aiReadiness));

  $effect(() => {
    let current = true;
    // A setting that cannot be read is off; Settings shows why.
    getToolConfig().then(
      (view) => {
        if (current) stored = view.config.manvi_pr_review === true;
      },
      () => {},
    );
    return () => {
      current = false;
    };
  });

  $effect(() => {
    void [repoPath, number, headOid];
    return () => {
      untrack(() => {
        guard?.cancel();
        guard = null;
        made = null;
        error = "";
        running = false;
      });
    };
  });

  async function start(): Promise<void> {
    if (!repoPath || running) return;
    const mine = createAsyncGuard();
    guard = mine;
    running = true;
    error = "";
    try {
      const next = await requestManviReview({ repoPath, number, headOid }, $aiReadiness, async (question) =>
        // An answer given after this pull request was left is not a yes to it.
        (await askConfirm(question)) && mine.isLive(),
      );
      if (mine.isLive() && next) made = next;
    } catch (cause: unknown) {
      // The refusal may be that Manvi's model changed: read it again, so the
      // next question names the right one.
      void harnessStore.refreshAi();
      if (!mine.isLive()) return;
      const copy = describeFailure({ verb: "review", object: `#${number} with Manvi` }, cause);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      if (mine.isLive()) running = false;
    }
  }
</script>

{#if enabled}
  <section class="space-y-2" aria-label="Review by Manvi" data-testid="manvi-pr-review">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="manvi-pr-review-start"
      disabled={running || !target || !repoPath}
      title={target
        ? `Review #${number} with ${describeAiTarget($aiReadiness)}. Asks first.`
        : ($aiReadiness.reason || "Manvi has no model to review this pull request with.")}
      onclick={() => void start()}
    >
      {#if running}
        <Loader size={12} class="animate-spin" />
        <span>Manvi is reviewing…</span>
      {:else}
        <Sparkles size={12} class="text-accent" />
        <span>{made ? "Review with Manvi again" : "Review with Manvi"}</span>
      {/if}
    </button>
    {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
    {#if review}
      {@const chip = recommendationChip(review.recommendation)}
      <div class="space-y-2" data-testid="manvi-pr-review-result">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="gp-chip" data-tone={chip.tone}>{chip.label}</span>
          {#if review.withheld}<span class="text-micro text-textMuted">{review.withheld}</span>{/if}
        </div>
        {#if review.summary}<p class="text-meta text-textPrimary whitespace-pre-wrap break-words">{review.summary}</p>{/if}
        {#if review.findings.length === 0}<p class="text-meta text-textMuted">Manvi reported no findings.</p>{/if}
        {#each review.findings as finding}
          {@const place = onJump ? findingPlace(finding) : null}
          <article class="rounded-lg border border-edge bg-surface px-3 py-2 space-y-1" data-testid="manvi-pr-review-finding">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
              {#if finding.persona}<span class="gp-chip" data-tone="neutral">{finding.persona}</span>{/if}
              <span class="min-w-0 text-meta font-medium text-textPrimary break-words">{finding.summary}</span>
            </div>
            <div class="font-mono text-micro text-textMuted break-all">
              {#if place}
                <button
                  type="button"
                  class="text-accent hover:underline font-mono text-left break-all"
                  data-testid="manvi-pr-review-jump"
                  aria-label={`${place.path}:${place.line}, show in the diff`}
                  onclick={() => onJump?.(place.path, place.line)}
                >{place.path}:{place.line}</button>
              {:else}
                {finding.path ? `${finding.path}${finding.line === null ? "" : `:${finding.line}`}` : "No place in this change"}
              {/if}
            </div>
            {#if finding.note}<p class="text-meta text-textMuted whitespace-pre-wrap break-words">{finding.note}</p>{/if}
            {#if finding.quote}
              <pre class="max-h-40 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.quote}</pre>
            {/if}
          </article>
        {/each}
        {#each review.warnings as warning}
          <div class="text-micro text-warn flex items-start gap-1">
            <AlertTriangle size={11} class="mt-px shrink-0" />
            <span class="break-words">{warning}</span>
          </div>
        {/each}
        {#if review.files_omitted.length > 0}
          <details class="text-micro text-warn">
            <summary class="cursor-pointer">Files Manvi left out: {review.files_omitted.length}</summary>
            <ul class="mt-1 list-disc pl-4 font-mono">
              {#each review.files_omitted as file}<li class="break-all">{file.path} ({file.reason.replaceAll("_", " ")})</li>{/each}
            </ul>
          </details>
        {/if}
        <p class="text-micro text-textMuted">
          {coverageNote(review)} Reported by Manvi; not independently verified. Advice only. It does not approve, comment or merge.
        </p>
      </div>
    {/if}
  </section>
{/if}
