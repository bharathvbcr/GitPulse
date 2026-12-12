<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  import { shortHash } from "../../format";
  import type { PrMergeMethod, PrReviewVerdict, PullRequestDetail } from "../../github/types";

  let {
    number,
    detail,
    open,
    busy,
    locked,
    reviewBody,
    mergeMethod,
    deleteBranch,
    onReviewBodyChange,
    onMergeMethodChange,
    onDeleteBranchChange,
    onOpenInWorktree,
    onCheckoutInPlace,
    onReview,
    onMerge,
  }: {
    number: number;
    detail: PullRequestDetail;
    open: boolean;
    busy: boolean;
    locked: boolean;
    reviewBody: string;
    mergeMethod: PrMergeMethod;
    deleteBranch: boolean;
    onReviewBodyChange: (next: string) => void;
    onMergeMethodChange: (next: PrMergeMethod) => void;
    onDeleteBranchChange: (next: boolean) => void;
    onOpenInWorktree: () => void;
    onCheckoutInPlace: () => void;
    onReview: (verdict: PrReviewVerdict) => void;
    onMerge: () => void;
  } = $props();
</script>

{#if detail.body.trim()}
  <div class="max-h-48 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{detail.body}</div>
  {#if detail.body_truncated}
    <div class="text-meta text-warn">The description is longer than shown here; open it on GitHub for the rest.</div>
  {/if}
{:else}
  <div class="text-textMuted italic">No description.</div>
{/if}

<div class="flex flex-wrap gap-1.5">
  <button
    type="button"
    class="gp-btn"
    data-size="sm"
    disabled={busy || locked}
    onclick={onOpenInWorktree}
  >Open in new worktree</button>
  <button
    type="button"
    class="gp-btn"
    data-size="sm"
    disabled={busy || locked}
    onclick={onCheckoutInPlace}
  >Checkout in place</button>
</div>

{#if open}
  <div class="space-y-1.5">
    <textarea
      class="gp-field-multi w-full min-h-16 font-sans"
      placeholder="Review comment (required to comment or request changes)"
      aria-label="Review comment for #{number}"
      value={reviewBody}
      oninput={(event) => onReviewBodyChange(event.currentTarget.value)}
      disabled={busy || locked}
    ></textarea>
    <div class="flex flex-wrap gap-1.5">
      <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => onReview("approve")}>Approve…</button>
      <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => onReview("comment")}>Comment…</button>
      <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => onReview("request_changes")}>Request changes…</button>
    </div>
  </div>
  <div class="flex flex-wrap items-center gap-2 pt-3">
    <label class="flex items-center gap-1.5 text-meta text-textMuted">
      Merge as
      <select
        class="gp-select"
        value={mergeMethod}
        onchange={(event) => onMergeMethodChange(event.currentTarget.value as PrMergeMethod)}
        disabled={busy || locked}
        aria-label="Merge method for #{number}"
      >
        <option value="squash">squash</option>
        <option value="merge">merge commit</option>
        <option value="rebase">rebase</option>
      </select>
    </label>
    <label class="flex items-center gap-1.5 text-meta text-textMuted">
      <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={onDeleteBranchChange} />
      delete branch
    </label>
    <button
      type="button"
      class="gp-btn"
      data-variant="danger"
      data-size="sm"
      disabled={busy || locked || detail.is_draft}
      title={detail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(detail.head_oid)}`}
      onclick={onMerge}
    >Merge…</button>
  </div>
{/if}
