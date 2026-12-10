<script lang="ts">
  import { ExternalLink, ShieldAlert, ShieldCheck, Trash2 } from "@lucide/svelte";
  import { truncationNotice, type SnapshotReview } from "../../runners/client";
  import { secretsHeadline, shortOid } from "../../snapshot/groups";

  let {
    review,
    onOpenQuarantine,
    onReject,
    busy = false,
  }: {
    review: SnapshotReview;
    onOpenQuarantine?: (review: SnapshotReview) => void;
    onReject?: (review: SnapshotReview) => void;
    busy?: boolean;
  } = $props();

  const partial = $derived(truncationNotice(review));
  const secrets = $derived(secretsHeadline(review.secrets));
  const riskCount = $derived(review.risks.length);
  const riskTone = $derived(
    review.highest_severity === "critical" || review.highest_severity === "high"
      ? "danger"
      : review.highest_severity === "medium"
        ? "warn"
        : "neutral",
  );
  const secretTone = $derived(
    secrets.tone === "clean" ? "ok" : secrets.tone === "found" ? "danger" : "warn",
  );
</script>

<div class="gp-card p-3 bg-background/60 flex flex-col gap-2" data-testid="runner-bringback-review">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="text-xs font-medium text-textPrimary min-w-0">
      Quarantine review: <code class="font-mono">{review.quarantine_ref}</code> ({review.files_total} file(s))
    </div>
    <div class="flex flex-wrap items-center gap-1.5 shrink-0">
      <span
        class="gp-chip text-micro inline-flex items-center gap-1"
        data-tone={secretTone}
        data-testid="runner-bringback-secrets"
      >
        {#if secrets.tone === "clean"}
          <ShieldCheck size={11} />
        {:else}
          <ShieldAlert size={11} />
        {/if}
        <span>{secrets.text}</span>
      </span>
      <span
        class="gp-chip text-micro"
        data-tone={riskTone}
        data-testid="runner-bringback-risks"
      >
        {riskCount} {riskCount === 1 ? "risk" : "risks"}{review.highest_severity ? ` (${review.highest_severity})` : ""}
      </span>
    </div>
  </div>

  {#if review.manifest.diverged_from_head}
    <div
      class="gp-notice text-meta"
      data-tone="warn"
      role="status"
      data-testid="runner-bringback-diverged"
    >
      Remote history diverged from <code class="font-mono">{shortOid(review.manifest.diverged_from_head)}</code>
      and was recovered against common ancestor <code class="font-mono">{shortOid(review.manifest.base_oid)}</code>.
      Accept onto a new local branch in Quarantine Review.
    </div>
  {/if}

  {#if partial}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-partial">{partial}</div>
  {/if}

  <ul class="text-micro font-mono text-textMuted max-h-28 overflow-y-auto space-y-0.5">
    {#each review.files as f (f.path)}
      <li>[{f.status}] {f.path}</li>
    {/each}
  </ul>

  <div class="flex flex-wrap items-center gap-2 pt-1">
    {#if onOpenQuarantine}
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={busy}
        onclick={() => onOpenQuarantine(review)}
        data-testid="runner-bringback-open-quarantine"
      >
        <ExternalLink size={11} />
        <span>Open Quarantine Review</span>
      </button>
    {/if}
    {#if onReject}
      <button
        type="button"
        class="gp-btn"
        data-variant="danger"
        data-size="sm"
        disabled={busy}
        onclick={() => onReject(review)}
        data-testid="runner-bringback-reject"
      >
        <Trash2 size={11} />
        <span>Discard</span>
      </button>
    {/if}
  </div>
</div>
