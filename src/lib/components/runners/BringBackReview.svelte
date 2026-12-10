<script lang="ts">
  import { truncationNotice, type SnapshotReview } from "../../runners/client";

  let { review }: { review: SnapshotReview } = $props();

  const partial = $derived(truncationNotice(review));
</script>

<div class="gp-card p-3 bg-background/60 flex flex-col gap-1.5" data-testid="runner-bringback-review">
  <div class="text-xs font-medium text-textPrimary">
    Quarantine review: <code class="font-mono">{review.quarantine_ref}</code> ({review.files_total} file(s))
  </div>
  {#if review.diverged && review.divergence_note}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-diverged">
      {review.divergence_note}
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
</div>
