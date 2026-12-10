<script lang="ts">
  import { ExternalLink, FileDiff, LoaderCircle, MessageSquarePlus } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { reportPanelError } from "../../diagnostics/report";
  import {
    fetchForgeDiffstat,
    forgeKindLabel,
    forgePrNoun,
    forgePrPrefix,
    postForgeNote,
    type ForgeDiffStatEntry,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
  } from "../../forge/client";
  import type { PullRequestInfo } from "../../github/types";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";

  let {
    repo,
    pr,
    onNotePosted,
  }: {
    repo: ForgeRepoRef;
    pr: PullRequestInfo;
    onNotePosted?: (message: string) => void;
  } = $props();

  let diffstat = $state<ForgeDiffStatEntry[] | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;

  let noteBody = $state("");
  let posting = $state(false);
  let postError = $state<string | null>(null);
  let receipt = $state<ForgeNoteReceipt | null>(null);

  const forgeLabel = $derived(forgeKindLabel(repo.kind));
  const prNoun = $derived(forgePrNoun(repo.kind));
  const prPrefix = $derived(forgePrPrefix(repo.kind));
  const totalAdded = $derived((diffstat ?? []).reduce((sum, f) => sum + f.lines_added, 0));
  const totalRemoved = $derived((diffstat ?? []).reduce((sum, f) => sum + f.lines_removed, 0));

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function statusTone(status: string): "ok" | "danger" | "warn" | "neutral" {
    const s = status.toLowerCase();
    if (s === "added" || s === "new") return "ok";
    if (s === "removed" || s === "deleted") return "danger";
    if (s === "renamed") return "warn";
    return "neutral";
  }

  async function loadDiffstat() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    loadError = null;
    try {
      const entries = await fetchForgeDiffstat(repo, pr.number);
      if (guard.isLive()) diffstat = entries;
    } catch (err) {
      if (guard.isLive()) loadError = failure("load", `diffstat for ${prPrefix}${pr.number}`, err);
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  $effect(() => {
    void repo.full_path;
    void pr.number;
    receipt = null;
    postError = null;
    void loadDiffstat();
    return () => inflight?.cancel();
  });

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = noteBody.trim();
    if (!trimmed || posting) return;
    posting = true;
    postError = null;
    try {
      const posted = await postForgeNote(repo, pr.number, trimmed);
      receipt = posted;
      noteBody = "";
      onNotePosted?.(`Posted note #${posted.id} on ${forgeLabel} ${prNoun} ${prPrefix}${pr.number}.`);
    } catch (err) {
      postError = failure("post", "the review note", err);
    } finally {
      posting = false;
    }
  }

  async function openExternal(url: string) {
    try {
      await openExternalUrl(url);
    } catch (err) {
      postError = reportPanelError("github", err);
    }
  }
</script>

<div
  class="mt-3 pt-1 space-y-3"
  data-testid="forge-request-detail"
>
  <section class="space-y-2">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 gp-label">
        <FileDiff size={13} class="text-accent shrink-0" />
        <span>Changed files</span>
        {#if diffstat}
          <span class="gp-chip" data-kind="count" data-tone="neutral">{diffstat.length}</span>
        {/if}
      </div>
      {#if diffstat && diffstat.length > 0}
        <div class="text-micro font-mono flex items-center gap-2">
          <span class="text-ok">+{totalAdded}</span>
          <span class="text-danger">-{totalRemoved}</span>
        </div>
      {/if}
    </div>

    {#if loading && !diffstat}
      <Skeleton variant="text" count={3} height="1.5rem" />
    {:else if loadError}
      <div class="gp-notice justify-between gap-2" data-tone="unknown" role="status">
        <span class="min-w-0">{loadError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiffstat()}>
          Try again
        </button>
      </div>
    {:else if diffstat && diffstat.length === 0}
      <div class="text-meta text-textMuted">No changed files reported for {prPrefix}{pr.number}.</div>
    {:else if diffstat}
      <ul class="space-y-1 max-h-56 overflow-y-auto pr-1" data-testid="forge-diffstat-list">
        {#each diffstat as file (file.path)}
          <li class="flex items-center justify-between gap-2 rounded-lg bg-background/60 px-2.5 py-1.5 border border-edge">
            <div class="min-w-0 flex items-center gap-2">
              <span class="gp-chip shrink-0" data-tone={statusTone(file.status)}>{file.status}</span>
              <span class="font-mono text-meta text-textPrimary truncate" title={file.path}>{file.path}</span>
            </div>
            <div class="shrink-0 font-mono text-micro flex items-center gap-1.5">
              <span class="text-ok">+{file.lines_added}</span>
              <span class="text-danger">-{file.lines_removed}</span>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </section>

  <form class="space-y-2" onsubmit={handlePostNote} data-testid="forge-note-form">
    <div class="gp-label">Post review note on {forgeLabel} {prPrefix}{pr.number}</div>
    {#if postError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{postError}</div>
    {/if}
    {#if receipt}
      <div class="gp-notice text-meta justify-between gap-2" data-tone="ok" role="status" data-testid="forge-note-receipt">
        <span>Posted note #{receipt.id}.</span>
        {#if receipt.url}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            onclick={() => receipt?.url && void openExternal(receipt.url)}
          >
            <ExternalLink size={12} />
            <span>Open note</span>
          </button>
        {/if}
      </div>
    {/if}
    <textarea
      class="gp-field-multi min-h-18 w-full"
      placeholder={`Write a review note for ${prPrefix}${pr.number}…`}
      aria-label={`Review note for ${prPrefix}${pr.number}`}
      bind:value={noteBody}
      disabled={posting}
    ></textarea>
    <div class="flex justify-end">
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={posting || !noteBody.trim()}
        data-testid="forge-inline-post-note-btn"
      >
        {#if posting}
          <LoaderCircle size={12} class="animate-spin" />
        {:else}
          <MessageSquarePlus size={12} />
        {/if}
        <span>{posting ? "Posting…" : "Post note"}</span>
      </button>
    </div>
  </form>
</div>
