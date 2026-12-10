<script lang="ts">
  import { ExternalLink, GitBranch, LoaderCircle, MessageSquarePlus } from "@lucide/svelte";
  import {
    gitlabMergeRequestDiffUrl,
    postForgeNote,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
  } from "../../forge/client";
  import type { PullRequestInfo } from "../../github/types";
  import { formatError } from "../../ui/formatError";

  let {
    forgeRef,
    pr,
    locked = false,
    checkingOut = false,
    onCheckout,
    onOpenExternal,
    onNotePosted,
  }: {
    forgeRef: ForgeRepoRef;
    pr: PullRequestInfo;
    locked?: boolean;
    checkingOut?: boolean;
    onCheckout: (mrIid: number) => void;
    onOpenExternal: (url: string) => void;
    onNotePosted: (message: string) => void;
  } = $props();

  let noteBody = $state("");
  let posting = $state(false);
  let noteError = $state<string | null>(null);
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  const diffUrl = $derived(gitlabMergeRequestDiffUrl(pr.url));

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = noteBody.trim();
    if (!trimmed || posting) return;
    posting = true;
    noteError = null;
    try {
      const receipt = await postForgeNote(forgeRef, pr.number, trimmed);
      lastReceipt = receipt;
      noteBody = "";
      onNotePosted(`Posted note #${receipt.id} on merge request !${pr.number}.`);
    } catch (err) {
      noteError = formatError(err);
    } finally {
      posting = false;
    }
  }
</script>

<div class="mt-3 rounded-xl bg-background/50 p-3 space-y-3" data-testid={`gitlab-mr-detail-${pr.number}`}>
  <div class="flex flex-wrap items-center gap-2">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={locked || checkingOut}
      onclick={() => onCheckout(pr.number)}
      data-testid={`gitlab-mr-checkout-${pr.number}`}
    >
      {#if checkingOut}
        <LoaderCircle size={12} class="animate-spin" />
      {:else}
        <GitBranch size={12} />
      {/if}
      <span>{checkingOut ? "Checking out…" : `Checkout !${pr.number}`}</span>
    </button>

    {#if diffUrl}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => onOpenExternal(diffUrl)}
        data-testid={`gitlab-mr-diff-${pr.number}`}
      >
        <ExternalLink size={12} />
        <span>View diff in GitLab</span>
      </button>
    {/if}

    {#if pr.url}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => onOpenExternal(pr.url)}
        data-testid={`gitlab-mr-approve-${pr.number}`}
      >
        <ExternalLink size={12} />
        <span>Approve in GitLab</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => onOpenExternal(pr.url)}
        data-testid={`gitlab-mr-merge-${pr.number}`}
      >
        <ExternalLink size={12} />
        <span>Merge in GitLab</span>
      </button>
    {/if}
  </div>

  <form class="space-y-2" onsubmit={handlePostNote} data-testid={`gitlab-mr-note-form-${pr.number}`}>
    <label class="block text-micro text-textMuted" for={`gitlab-note-${pr.number}`}>
      Post a review note on merge request !{pr.number}
    </label>
    <textarea
      id={`gitlab-note-${pr.number}`}
      class="gp-field-multi w-full min-h-20"
      placeholder="Write a review comment…"
      bind:value={noteBody}
      disabled={posting}
      data-testid={`gitlab-mr-note-input-${pr.number}`}
    ></textarea>

    {#if noteError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{noteError}</div>
    {/if}

    <div class="flex items-center justify-between gap-2">
      {#if lastReceipt}
        <span class="text-micro text-textMuted font-mono">Last note #{lastReceipt.id} posted.</span>
      {:else}
        <span class="text-micro text-textMuted">Diff review, approval, and merge hand off to GitLab.</span>
      {/if}
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={posting || !noteBody.trim()}
        data-testid={`gitlab-mr-note-submit-${pr.number}`}
      >
        {#if posting}
          <LoaderCircle size={12} class="animate-spin" />
        {:else}
          <MessageSquarePlus size={12} />
        {/if}
        <span>Post note</span>
      </button>
    </div>
  </form>
</div>
