<script lang="ts">
  import { shortHash } from "../../format";
  import type {
    PrReviewAttestationVerification,
    PrReviewFinding,
    PrReviewResponse,
  } from "../../github/prReview";

  let {
    headOid,
    busy = false,
    reviewRunning = false,
    reviewError = null,
    result = null,
    verification = null,
    onRunReview,
    onJumpToFileLine,
  }: {
    headOid: string;
    busy?: boolean;
    reviewRunning?: boolean;
    reviewError?: string | null;
    result?: PrReviewResponse | null;
    verification?: PrReviewAttestationVerification | null;
    onRunReview: () => void;
    onJumpToFileLine: (path: string, line: number) => void;
  } = $props();

  function severityTone(severity: string): "danger" | "warn" | "accent" | "neutral" {
    switch (severity.trim().toLowerCase()) {
      case "critical":
      case "high":
      case "error":
        return "danger";
      case "medium":
      case "warning":
      case "warn":
        return "warn";
      case "low":
        return "accent";
      default:
        return "neutral";
    }
  }

  function verdictTone(recommendation: string): "ok" | "danger" | "warn" | "neutral" {
    switch (recommendation.trim().toLowerCase()) {
      case "no_concerns_found":
        return "ok";
      case "changes_required":
        return "danger";
      case "needs_review":
        return "warn";
      default:
        return "neutral";
    }
  }

  function isAnchored(finding: PrReviewFinding): boolean {
    return !finding.unanchored && finding.line !== null && finding.line > 0 && finding.path.trim().length > 0;
  }
</script>

<section
  class="rounded-lg border border-edge bg-surface/50 p-2.5 space-y-2"
  data-testid="pr-ai-review-section"
  aria-label="Automated AI PR review"
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="space-y-0.5">
      <div class="font-medium text-textPrimary">Automated AI Review</div>
      <div class="text-micro text-textMuted">
        Read-only Manvi <code class="font-mono">work.review.pr</code> at <code class="font-mono">{shortHash(headOid)}</code>. Requires egress consent; never auto-merges or auto-submits.
      </div>
    </div>
    <button
      type="button"
      class="gp-btn shrink-0"
      data-variant="primary"
      data-size="sm"
      data-testid="pr-run-ai-review-btn"
      disabled={busy || reviewRunning}
      onclick={onRunReview}
    >
      {reviewRunning ? "Running AI Review…" : "Run AI Review"}
    </button>
  </div>

  {#if reviewError}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="pr-review-error">
      {reviewError}
    </div>
  {/if}

  {#if result}
    {#if !verification || !verification.verified}
      <div
        class="gp-notice"
        data-tone="danger"
        role="alert"
        data-testid="pr-review-unverified-warning"
      >
        <div class="space-y-0.5">
          <div class="font-medium">Unverified review attestation — verdict is not trusted</div>
          <div class="text-micro">
            {verification?.reason || "PRReviewAttestation or redaction metadata couldn't be verified."}
          </div>
        </div>
      </div>
    {:else}
      <div
        class="flex flex-wrap items-center gap-1.5 text-micro"
        data-testid="pr-review-verified-badge"
      >
        {#if result.verdict}
          <span class="gp-chip font-mono" data-tone={verdictTone(result.verdict.recommendation)}>
            verdict: {result.verdict.recommendation.replaceAll("_", " ")}
          </span>
        {/if}
        <span class="gp-chip font-mono" data-tone="ok">attestation verified</span>
        <span class="gp-chip font-mono" data-tone="neutral">redaction: {verification.redaction_mode}</span>
        {#if result.provider}
          <span class="gp-chip font-mono" data-tone="neutral">
            provider: {result.provider.name} ({result.provider.endpoint_class})
          </span>
        {/if}
        {#if verification.is_ephemeral_key}
          <span class="gp-chip font-mono" data-tone="warn">ephemeral key</span>
        {/if}
      </div>
    {/if}

    {#if result.summary}
      <p class="text-textPrimary/90 font-sans leading-relaxed" data-testid="pr-review-summary">
        {result.summary}
      </p>
    {/if}

    {#if result.files_omitted.length > 0}
      <div
        class="gp-notice"
        data-tone="warn"
        role="status"
        data-testid="pr-review-omitted-files"
      >
        <div class="space-y-1">
          <div class="font-medium">
            {result.files_omitted.length} file{result.files_omitted.length === 1 ? "" : "s"} withheld or truncated from review
          </div>
          <ul class="list-disc pl-4 font-mono text-micro space-y-0.5">
            {#each result.files_omitted as item, idx (`${item.path}:${idx}`)}
              <li>{item.path} ({item.reason})</li>
            {/each}
          </ul>
        </div>
      </div>
    {/if}

    {#if result.findings.length === 0}
      <div class="text-micro text-textMuted italic" data-testid="pr-review-no-findings">
        No findings reported.
      </div>
    {:else}
      <div class="space-y-2" data-testid="pr-review-findings-list">
        {#each result.findings as finding, idx (`${finding.id}:${idx}`)}
          <article
            class="rounded-lg border border-edge bg-background/70 p-2.5 space-y-1.5"
            data-testid="pr-review-finding-card"
          >
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="gp-chip font-mono" data-tone={severityTone(finding.severity)}>
                {finding.severity}
              </span>
              <span class="gp-chip font-mono" data-tone="neutral">
                {finding.persona || "reviewer"}
              </span>
              {#if isAnchored(finding)}
                <button
                  type="button"
                  class="gp-chip font-mono text-accent hover:underline cursor-pointer"
                  data-tone="accent"
                  data-testid="pr-review-finding-citation"
                  onclick={() => onJumpToFileLine(finding.path, finding.line!)}
                >
                  {finding.path}:{finding.line}
                </button>
              {:else}
                <span
                  class="gp-chip font-mono"
                  data-tone="warn"
                  data-testid="pr-review-finding-unanchored"
                >
                  unanchored{finding.path ? `: ${finding.path}` : ""} — line not verified in diff
                </span>
              {/if}
            </div>
            {#if finding.title}
              <div class="font-medium text-textPrimary">{finding.title}</div>
            {/if}
            {#if finding.detail}
              <p class="text-textPrimary/85 font-sans whitespace-pre-wrap">{finding.detail}</p>
            {/if}
            {#if finding.evidence}
              <pre
                class="rounded bg-surface/80 border border-edge px-2 py-1 font-mono text-micro overflow-x-auto text-textMuted"
                data-testid="pr-review-finding-evidence"
              >{finding.evidence}</pre>
            {/if}
          </article>
        {/each}
      </div>
    {/if}
  {/if}
</section>
