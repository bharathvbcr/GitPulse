<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** Title, base branch and description of an open pull request. Only what the person changed is sent. */
  import { untrack } from "svelte";
  import { pullRequestEdit } from "../../github/prActions";
  import type { PrAction, PullRequestDetail } from "../../github/types";

  let {
    detail,
    disabled = false,
    onSave,
    onCancel,
  }: {
    detail: PullRequestDetail;
    disabled?: boolean;
    onSave: (action: Extract<PrAction, { kind: "edit" }>) => void;
    onCancel: () => void;
  } = $props();

  // What the edit started from. The row can reload under an open form, and the
  // description is only replaced while GitHub still has this one.
  const before = untrack(() => detail);
  let title = $state(before.title);
  let base = $state(before.base_ref);
  let body = $state(before.body);

  const action = $derived(pullRequestEdit(before, { title, base, body }));
</script>

<form
  class="space-y-2"
  data-testid="pr-edit-form"
  onsubmit={(event) => {
    event.preventDefault();
    if (action && !disabled) onSave(action);
  }}
>
  <label class="block space-y-1">
    <span class="gp-label">Title</span>
    <input class="gp-field w-full" data-size="sm" aria-label="Title of #{before.number}" bind:value={title} {disabled} />
  </label>
  <label class="block space-y-1">
    <span class="gp-label">Base branch</span>
    <input class="gp-field w-full font-mono" data-size="sm" aria-label="Base branch of #{before.number}" bind:value={base} {disabled} />
  </label>
  {#if before.body_truncated}
    <p class="text-meta text-textMuted">The description is longer than shown here, so it can only be edited on GitHub.</p>
  {:else}
    <label class="block space-y-1">
      <span class="gp-label">Description</span>
      <textarea class="gp-field-multi w-full min-h-32 font-sans" aria-label="Description of #{before.number}" bind:value={body} {disabled}></textarea>
    </label>
  {/if}
  <div class="flex flex-wrap gap-1.5">
    <button type="submit" class="gp-btn" data-size="sm" disabled={disabled || !action}>Save changes…</button>
    <button type="button" class="gp-btn" data-size="sm" {disabled} onclick={onCancel}>Cancel</button>
  </div>
</form>
