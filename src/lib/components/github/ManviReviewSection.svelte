<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Manvi's review of an open pull request or a pre-open local `base..head`
   * branch range. Renders nothing until the opt-in `manvi_pr_review` setting
   * is read as on. Text Manvi returned is always rendered as plain text.
   */
  import { untrack } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import Loader from "@lucide/svelte/icons/loader";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { SEVERITY_LABELS, severityTone, type AiReviewSeverity } from "../../diff/aiReview";
  import {
    distinctPersonas,
    filterManviFindings,
    severityCounts,
  } from "../../diff/manviFindings";
  import {
    attestationBanner,
    confidenceLabel,
    coverageNote,
    degradedBanner,
    manviReviewTarget,
    recommendationChip,
    redactionBanner,
    requestManviBranchReview,
    requestManviReview,
    type ManviReview,
    type ManviReviewFinding,
  } from "../../github/manviReview";
  import { aiReadiness, describeAiTarget, harnessStore } from "../../stores/harnessStore";
  import { askConfirm } from "../../stores/modalStore";
  import { getToolConfig } from "../../tools/externalTools";
  import { describeFailure } from "../../ui/copy/describeFailure";

  export interface ManviBranchReviewInput {
    base: string;
    head: string;
    title: string;
    body: string;
  }

  let {
    repoPath,
    number,
    headOid,
    branchReview = undefined,
    compact = false,
    enabled: given = undefined,
    review: shown = undefined,
    onReview = undefined,
    dismissedIds: givenDismissed = undefined,
    onDismissFinding = undefined,
    severityFilter: givenSeverity = undefined,
    onSeverityFilter = undefined,
    personaFilter: givenPersona = undefined,
    onPersonaFilter = undefined,
    onJumpToFinding = undefined,
    onPostFindingToReview = undefined,
    onSendFindingToAgent = undefined,
  }: {
    repoPath: string | null;
    number: number;
    headOid: string;
    /** When set, runs a pre-open review on a local `base..head` range. */
    branchReview?: ManviBranchReviewInput;
    /** When true (e.g. above PullRequestDiffViewer), keep the finding list collapsed in a jump-to drawer so inline diff cards are not duplicated. */
    compact?: boolean;
    /** The setting, when the caller already knows it. */
    enabled?: boolean;
    /** A review to show as it is (controlled mode when paired with `onReview`). */
    review?: ManviReview | null;
    onReview?: (review: ManviReview | null) => void;
    dismissedIds?: ReadonlySet<string>;
    onDismissFinding?: (id: string) => void;
    severityFilter?: AiReviewSeverity | "all";
    onSeverityFilter?: (severity: AiReviewSeverity | "all") => void;
    personaFilter?: string;
    onPersonaFilter?: (persona: string) => void;
    onJumpToFinding?: (finding: ManviReviewFinding) => void;
    onPostFindingToReview?: (finding: ManviReviewFinding) => void;
    onSendFindingToAgent?: (finding: ManviReviewFinding) => void;
  } = $props();

  let stored = $state(false);
  let made = $state<ManviReview | null>(null);
  let localDismissed = $state<Set<string>>(new Set());
  let localSeverity = $state<AiReviewSeverity | "all">("all");
  let localPersona = $state<string>("all");
  let running = $state(false);
  let error = $state("");
  let guard: AsyncGuard | null = null;

  const enabled = $derived(given ?? stored);
  const review = $derived(shown !== undefined ? shown : made);
  const dismissedIds = $derived(givenDismissed ?? localDismissed);
  const severityFilter = $derived(givenSeverity ?? localSeverity);
  const personaFilter = $derived(givenPersona ?? localPersona);
  const target = $derived(manviReviewTarget($aiReadiness));

  const countsBySeverity = $derived(
    review ? severityCounts(review.findings, dismissedIds) : [],
  );
  const personas = $derived(
    review ? distinctPersonas(review.findings, dismissedIds) : [],
  );
  const visibleFindings = $derived(
    review ? filterManviFindings(review.findings, dismissedIds, severityFilter, personaFilter) : [],
  );

  function setSeverity(next: AiReviewSeverity | "all") {
    if (onSeverityFilter) onSeverityFilter(next);
    else localSeverity = next;
  }

  function setPersona(next: string) {
    if (onPersonaFilter) onPersonaFilter(next);
    else localPersona = next;
  }

  function dismissFinding(id: string) {
    if (onDismissFinding) {
      onDismissFinding(id);
      return;
    }
    const next = new Set(localDismissed);
    next.add(id);
    localDismissed = next;
  }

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
    void [repoPath, number, headOid, branchReview?.base, branchReview?.head];
    return () => {
      untrack(() => {
        guard?.cancel();
        guard = null;
        made = null;
        localDismissed = new Set();
        localSeverity = "all";
        localPersona = "all";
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
      const next = branchReview
        ? await requestManviBranchReview(
            {
              repoPath,
              baseRef: branchReview.base,
              headRef: branchReview.head,
              title: branchReview.title,
              body: branchReview.body,
            },
            $aiReadiness,
            async (question) => (await askConfirm(question)) && mine.isLive(),
          )
        : await requestManviReview(
            { repoPath, number, headOid },
            $aiReadiness,
            async (question) =>
              // An answer given after this pull request was left is not a yes to it.
              (await askConfirm(question)) && mine.isLive(),
          );
      if (mine.isLive() && next) {
        if (onReview) onReview(next);
        else made = next;
        localDismissed = new Set();
        setSeverity("all");
        setPersona("all");
      }
    } catch (cause: unknown) {
      // The refusal may be that Manvi's model changed: read it again, so the
      // next question names the right one.
      void harnessStore.refreshAi();
      if (!mine.isLive()) return;
      const object = branchReview
        ? `${branchReview.base}..${branchReview.head} with Manvi`
        : `#${number} with Manvi`;
      const copy = describeFailure({ verb: "review", object }, cause);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      if (mine.isLive()) running = false;
    }
  }
</script>

{#if enabled}
  <section class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2" aria-label="Review by Manvi" data-testid="manvi-pr-review">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2">
        {#if review}
          {@const chip = recommendationChip(review.recommendation)}
          <span class="gp-chip" data-tone={chip.tone} data-testid="manvi-pr-review-verdict">{chip.label}</span>
          <span class="text-micro text-textMuted">{coverageNote(review)}</span>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="manvi-pr-review-start"
          disabled={running || !target || !repoPath}
          title={target
            ? `Review ${branchReview ? `${branchReview.base}..${branchReview.head}` : `#${number}`} with ${describeAiTarget($aiReadiness)}. Asks first.`
            : ($aiReadiness.reason || "Manvi has no model to review this change with.")}
          onclick={() => void start()}
        >
          {#if running}
            <Loader size={12} class="animate-spin" />
            <span>Manvi is reviewing…</span>
          {:else}
            <Sparkles size={12} class="text-accent" />
            <span>{review ? "Review with Manvi again" : branchReview ? "Review branch with Manvi" : "Review with Manvi"}</span>
          {/if}
        </button>
      </div>

      {#if review}
        {@const att = attestationBanner(review.attestation)}
        {@const red = redactionBanner(review.redaction, review.target.provider)}
        <div class="flex flex-wrap items-center gap-1.5" data-testid="manvi-trust-banners">
          <span
            class="gp-chip inline-flex items-center gap-1"
            data-tone={att.tone}
            title={att.detail}
            data-testid="manvi-trust-attestation"
          >
            {#if att.tone === "accent"}
              <ShieldCheck size={11} />
            {:else}
              <AlertTriangle size={11} />
            {/if}
            <span>{att.label}</span>
          </span>
          <span
            class="gp-chip inline-flex items-center gap-1"
            data-tone={red.tone}
            title={red.detail}
            data-testid="manvi-trust-redaction"
          >
            <EyeOff size={11} />
            <span>{red.label}</span>
          </span>
          {#each review.degraded as entry, degIdx (degIdx)}
            {@const deg = degradedBanner(entry)}
            <span
              class="gp-chip inline-flex items-center gap-1"
              data-tone={deg.tone}
              title={deg.detail || deg.label}
              data-testid="manvi-trust-degraded"
            >
              <AlertTriangle size={11} />
              <span>{deg.label}</span>
            </span>
          {/each}
        </div>
      {/if}
    </div>

    {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}

    {#if review}
      <div class="space-y-2" data-testid="manvi-pr-review-result">
        {#if review.withheld}
          <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="manvi-pr-review-withheld">
            {review.withheld}
          </div>
        {/if}

        {#if review.degraded.some((entry) => entry.detail)}
          <div class="space-y-1">
            {#each review.degraded as entry, dIdx (dIdx)}
              {#if entry.detail}
                <div class="text-micro text-warn flex items-start gap-1">
                  <AlertTriangle size={11} class="mt-px shrink-0" />
                  <span class="break-words">{entry.code.replaceAll("_", " ")}: {entry.detail}</span>
                </div>
              {/if}
            {/each}
          </div>
        {/if}

        {#if review.summary}
          <p class="text-meta text-textPrimary whitespace-pre-wrap break-words">{review.summary}</p>
        {/if}

        {#if review.findings.length > 0}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-edge bg-background/60 px-2.5 py-1.5" data-testid="manvi-review-filters">
            <div class="flex flex-wrap items-center gap-3">
              <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Severity filters">
                <span class="text-micro text-textMuted mr-0.5">Severity:</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant={severityFilter === "all" ? "primary" : "ghost"}
                  aria-pressed={severityFilter === "all"}
                  data-testid="manvi-filter-severity-all"
                  onclick={() => setSeverity("all")}
                >All</button>
                {#each countsBySeverity as item (item.severity)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant={severityFilter === item.severity ? "primary" : "ghost"}
                    aria-pressed={severityFilter === item.severity}
                    data-testid="manvi-filter-severity-{item.severity}"
                    onclick={() => setSeverity(item.severity)}
                  >{SEVERITY_LABELS[item.severity]} ({item.count})</button>
                {/each}
              </div>

              {#if personas.length > 0}
                <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Persona filters">
                  <span class="text-micro text-textMuted mr-0.5">Persona:</span>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant={personaFilter === "all" ? "primary" : "ghost"}
                    aria-pressed={personaFilter === "all"}
                    data-testid="manvi-filter-persona-all"
                    onclick={() => setPersona("all")}
                  >All personas</button>
                  {#each personas as persona (persona)}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant={personaFilter === persona ? "primary" : "ghost"}
                      aria-pressed={personaFilter === persona}
                      data-testid="manvi-filter-persona-{persona}"
                      onclick={() => setPersona(persona)}
                    >{persona}</button>
                  {/each}
                </div>
              {/if}
            </div>

            <span class="text-micro text-textMuted font-mono" data-testid="manvi-filter-count">
              {visibleFindings.length} {visibleFindings.length === 1 ? "finding" : "findings"}
            </span>
          </div>
        {/if}

        {#if review.findings.length === 0}
          <p class="text-meta text-textMuted">Manvi reported no findings.</p>
        {:else if visibleFindings.length === 0}
          <p class="text-meta text-textMuted">No findings match the current filters.</p>
        {:else if compact}
          <details class="text-micro text-textMuted" data-testid="manvi-summary-jump-list">
            <summary class="cursor-pointer hover:text-textPrimary">
              Jump to finding ({visibleFindings.length})
            </summary>
            <div class="mt-1.5 space-y-1">
              {#each visibleFindings as finding (finding.id)}
                <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-edge bg-background/60 px-2 py-1">
                  <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                    <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
                    <span class="text-micro text-textPrimary truncate">{finding.summary}</span>
                  </div>
                  <div class="flex items-center gap-1.5 shrink-0">
                    <span class="font-mono text-micro text-textMuted">
                      {finding.path ? `${finding.path}${finding.line === null ? "" : `:${finding.line}`}` : "Unanchored"}
                    </span>
                    {#if onJumpToFinding && finding.path}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="manvi-finding-jump"
                        onclick={() => onJumpToFinding?.(finding)}
                      >Jump to line</button>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          </details>
        {:else}
          <div class="space-y-1.5">
            {#each visibleFindings as finding (finding.id)}
              {@const conf = confidenceLabel(finding.confidence)}
              <article class="rounded-lg border border-edge bg-surface px-3 py-2 space-y-1.5" data-testid="manvi-pr-review-finding">
                <div class="flex flex-wrap items-center justify-between gap-1.5">
                  <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                    <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
                    {#if finding.persona}<span class="gp-chip" data-tone="neutral">{finding.persona}</span>{/if}
                    {#if conf}
                      <span class="gp-chip" data-tone="accent" data-testid="manvi-finding-confidence">{conf}</span>
                    {/if}
                    <span class="min-w-0 text-meta font-medium text-textPrimary break-words">{finding.summary}</span>
                  </div>
                  <div class="font-mono text-micro text-textMuted break-all">
                    {finding.path ? `${finding.path}${finding.line === null ? "" : `:${finding.line}`}` : "No place in this change"}
                  </div>
                </div>
                {#if finding.note}<p class="text-meta text-textMuted whitespace-pre-wrap break-words">{finding.note}</p>{/if}
                {#if finding.quote}
                  <pre class="max-h-40 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.quote}</pre>
                {/if}
                {#if onJumpToFinding || onPostFindingToReview || onSendFindingToAgent || onDismissFinding}
                  <div class="flex flex-wrap items-center gap-1.5 pt-1">
                    {#if onJumpToFinding && finding.path}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="manvi-finding-jump"
                        onclick={() => onJumpToFinding?.(finding)}
                      >Jump to line</button>
                    {/if}
                    {#if onPostFindingToReview && finding.path}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-variant="primary"
                        data-testid="manvi-finding-post-review"
                        onclick={() => onPostFindingToReview?.(finding)}
                      >Post to GitHub review</button>
                    {/if}
                    {#if onSendFindingToAgent}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="manvi-finding-send-agent"
                        onclick={() => onSendFindingToAgent?.(finding)}
                      >Send to agent</button>
                    {/if}
                    {#if onDismissFinding}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-variant="ghost"
                        data-testid="manvi-finding-dismiss"
                        onclick={() => dismissFinding(finding.id)}
                      >Dismiss</button>
                    {/if}
                  </div>
                {/if}
              </article>
            {/each}
          </div>
        {/if}

        {#each review.warnings as warning, wIdx (wIdx)}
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
