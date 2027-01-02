<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** Title, base branch and description of an open pull request. Only what the person changed is sent. */
  import { onDestroy, untrack } from "svelte";
  import { pullRequestEdit } from "../../github/prActions";
  import { afterPrEditSaved, isPrEditSaving, onPrEditSaved, prEditStatus, prEditText, replaceLive, resumePrEdit, type PrEditField } from "../../github/prEditDraft";
  import type { PrAction, PullRequestDetail } from "../../github/types";
  import { composerDraftStore, confirmDiscardDraft, type PullRequestEditDraft } from "../../stores/composerDraftStore";

  let {
    detail,
    draftKey,
    disabled = false,
    onSave,
    onCancel,
  }: {
    detail: PullRequestDetail;
    /** Where unsaved text is kept while this form is off screen. */
    draftKey: string;
    disabled?: boolean;
    onSave: (action: Extract<PrAction, { kind: "edit" }>) => void;
    onCancel: () => void;
  } = $props();

  const FIELD_NAMES: Record<PrEditField, string> = { title: "title", base: "base branch", body: "description" };

  const key = untrack(() => draftKey);
  const kept = composerDraftStore.get<PullRequestEditDraft>(key);
  const opened = untrack(() => {
    const live = prEditText(detail);
    if (!kept) return { start: live, form: live };
    const edit = { start: kept.before, form: { title: kept.title, base: kept.base, body: kept.body } };
    // Text as it was before a save that is still on its way was typed again, to undo it.
    return isPrEditSaving(key) ? edit : resumePrEdit(edit, live);
  });
  // What the edit started from. The row can reload under an open form, and
  // text is only replaced while GitHub still has this.
  let start = $state.raw(opened.start);
  let title = $state(opened.form.title);
  let base = $state(opened.form.base);
  let body = $state(opened.form.body);

  // What the fields last showed that nobody typed. Text that was kept was typed.
  let shown = kept ? undefined : opened.form;

  const live = $derived.by(() => {
    const read = prEditText(detail);
    // Only the first part of a long description is read. It is the one this edit started from.
    return detail.body_truncated && start.body.startsWith(read.body) ? { ...read, body: start.body } : read;
  });
  const status = $derived(prEditStatus({ start, form: { title, base, body } }, live));
  const bodyCut = $derived(detail.body_truncated && !status.changed.includes("body"));
  /** The whole description GitHub has now is not here, so nothing can say it is safe to replace. */
  const bodyOutOfReach = $derived(detail.body_truncated && status.clashes.includes("body"));
  const action = $derived(
    status.clashes.length > 0
      ? null
      : pullRequestEdit(
          {
            number: detail.number,
            title: status.before.title,
            base_ref: status.before.base,
            body: status.before.body,
            body_truncated: bodyCut,
          },
          { title, base, body },
        ),
  );

  // The row can close at any time: another one opens, a filter, a refresh, Escape.
  $effect(() => {
    if (status.changed.length > 0 || isPrEditSaving(key)) {
      composerDraftStore.set(key, { kind: "pr-edit", title, base, body, before: start });
    } else {
      composerDraftStore.delete(key);
    }
  });

  // An edit sent from this row before it closed and was opened again.
  onDestroy(
    onPrEditSaved((event) => {
      if (event.key !== key) return;
      const next = afterPrEditSaved({ start, form: { title, base, body } }, event.saved, shown);
      start = next.start;
      shown = next.form;
      ({ title, base, body } = next.form);
    }),
  );

  function replace() {
    const next = replaceLive({ start, form: { title, base, body } }, live);
    start = next.start;
    shown = next.form;
    ({ title, base, body } = next.form);
  }

  async function cancel() {
    const discard = await confirmDiscardDraft({
      dirty: status.changed.length > 0,
      title: "Discard your changes?",
      message: `What you typed for #${detail.number} has not been saved on GitHub.`,
      confirmLabel: "Discard changes",
    });
    if (!discard) return;
    composerDraftStore.delete(key);
    onCancel();
  }
</script>

<form
  class="space-y-2"
  data-testid="pr-edit-form"
  onsubmit={(event) => {
    event.preventDefault();
    if (action && !disabled) onSave(action);
  }}
>
  {#if status.clashes.length > 0}
    <div class="gp-notice" data-tone="warn" role="status" data-testid="pr-edit-clash">
      <span class="min-w-0 flex-1">
        The {status.clashes.map((field) => FIELD_NAMES[field]).join(" and ")} changed on GitHub after you started this edit. Your text is kept here and is not saved.
        {#if bodyOutOfReach}The description there is longer than shown here, so it can only be edited on GitHub.{/if}
      </span>
      {#if !bodyOutOfReach}
        <button type="button" class="gp-btn shrink-0" data-size="sm" {disabled} onclick={replace}>Use my text instead</button>
      {/if}
    </div>
  {/if}
  <label class="block space-y-1">
    <span class="gp-label">Title</span>
    <input class="gp-field w-full" data-size="sm" aria-label="Title of #{detail.number}" bind:value={title} {disabled} />
  </label>
  <label class="block space-y-1">
    <span class="gp-label">Base branch</span>
    <input class="gp-field w-full font-mono" data-size="sm" aria-label="Base branch of #{detail.number}" bind:value={base} {disabled} />
  </label>
  {#if bodyCut}
    <p class="text-meta text-textMuted">The description is longer than shown here, so it can only be edited on GitHub.</p>
  {:else}
    <label class="block space-y-1">
      <span class="gp-label">Description</span>
      <textarea class="gp-field-multi w-full min-h-32 font-sans" aria-label="Description of #{detail.number}" bind:value={body} {disabled}></textarea>
    </label>
  {/if}
  <div class="flex flex-wrap gap-1.5">
    <button type="submit" class="gp-btn" data-size="sm" disabled={disabled || !action}>Save changes…</button>
    <button type="button" class="gp-btn" data-size="sm" {disabled} onclick={() => void cancel()}>Cancel</button>
  </div>
</form>
