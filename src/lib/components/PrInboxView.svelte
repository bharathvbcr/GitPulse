<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Open pull requests that ask for your review, in any repository.
   *
   * Read once when the list is opened and again only on Refresh: there is no
   * poll. A failed refresh keeps the rows already on screen and says why.
   */
  import { onMount } from "svelte";
  import { get } from "svelte/store";
  import CircleCheck from "@lucide/svelte/icons/circle-check";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Search from "@lucide/svelte/icons/search";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { openExternal } from "../desktop/openExternal";
  import { reportPanelError } from "../diagnostics/report";
  import {
    checkoutForReviewRequest,
    filterReviewRequests,
    groupReviewRequests,
    openCheckoutPaths,
    openReviewRequest,
  } from "../github/inboxModel";
  import { checkoutsByRepository } from "../github/localCheckout";
  import { openPullRequest } from "../github/openPullRequest";
  import { relativeAge } from "../github/remoteFilter";
  import type { ReviewRequest, ReviewRequestInbox } from "../github/types";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import { describeFailure } from "../ui/copy/describeFailure";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";

  let inbox = $state<ReviewRequestInbox | null>(null);
  /** The open repositories a review request can be opened in, by lowercase GitHub repository slug. */
  let checkouts = $state.raw<ReadonlyMap<string, string>>(new Map());
  let loading = $state(false);
  let error = $state<string | null>(null);
  let query = $state("");
  /** When the rows were read; the ages beside them are measured from it. */
  let readAt = $state(0);
  let inflight: AsyncGuard | null = null;

  const groups = $derived(groupReviewRequests(filterReviewRequests(inbox?.pull_requests ?? [], query)));

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    error = null;
    try {
      const next = await invoke<ReviewRequestInbox>("cmd_github_review_requests");
      if (!guard.isLive()) return;
      inbox = next;
      readAt = Date.now();
      const { currentPath, openTabs } = get(repoStore);
      const resolved = await checkoutsByRepository(openCheckoutPaths(currentPath, openTabs));
      if (guard.isLive()) checkouts = resolved;
    } catch (cause) {
      if (!guard.isLive()) return;
      const copy = describeFailure({ verb: "read", object: "your review requests" }, cause);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function open(row: ReviewRequest) {
    try {
      await openReviewRequest(row, checkouts, { openPullRequest, openExternal });
    } catch (cause) {
      error = reportPanelError("github", cause);
    }
  }

  async function openOnGitHub(row: ReviewRequest) {
    try {
      await openExternal(row.url);
    } catch (cause) {
      error = reportPanelError("github", cause);
    }
  }

  function ciClass(status: string): string {
    if (status === "success") return "text-ok";
    if (status === "failure") return "text-danger";
    if (status === "pending") return "text-warn";
    return "text-textMuted";
  }

  onMount(() => {
    void load();
    return () => inflight?.cancel();
  });
</script>

<section aria-label="Review requests" data-testid="pr-inbox">
  <div class="mb-2 flex flex-wrap items-center gap-2">
    <h3 class="gp-label">Waiting for your review</h3>
    {#if inbox}
      <span class="gp-chip" data-tone="neutral" data-kind="count">{inbox.total_count}</span>
    {/if}
    {#if inbox && inbox.pull_requests.length > 0}
      <label class="relative min-w-44 flex-1">
        <Search size={12} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
        <input
          class="gp-field w-full pl-7!"
          type="search"
          placeholder="Filter by repository, #number, title or author"
          aria-label="Filter review requests"
          bind:value={query}
        />
      </label>
    {/if}
    <button type="button" class="gp-btn ml-auto" data-size="sm" onclick={() => void load()} disabled={loading}>
      <RefreshCw size={12} class={loading ? "animate-spin" : ""} /> Refresh
    </button>
  </div>

  {#if error}
    <div class="gp-notice mb-2" data-tone="danger" role="status">
      {error}{inbox ? " The list below is from the last read." : ""}
    </div>
  {/if}
  {#if inbox?.warning}
    <div class="gp-notice mb-2" data-tone="warn" role="status">
      GitHub left something out, so this list may be incomplete. {inbox.warning}
    </div>
  {/if}

  {#if !inbox}
    {#if loading}
      <div class="space-y-2" aria-busy="true"><Skeleton class="h-10 w-full" /><Skeleton class="h-10 w-full" /></div>
    {/if}
  {:else if inbox.pull_requests.length === 0}
    <EmptyState
      icon={CircleCheck}
      title={inbox.warning ? "No review requests in what GitHub returned" : "No pull request is waiting for your review"}
      hint="Requests made to you, or to a team you are in, on any repository appear here."
      compact
    />
  {:else if groups.length === 0}
    <EmptyState
      icon={Search}
      title="No review request matches this filter"
      compact
      action={{ label: "Clear filter", onClick: () => (query = "") }}
    />
  {:else}
    <div class="space-y-3">
      {#each groups as group (group.repoSlug)}
        <div>
          <h4 class="mb-1 font-mono text-meta text-textMuted">{group.repoSlug}</h4>
          <ul class="space-y-1">
            {#each group.rows as row (row.number)}
              {@const localPath = checkoutForReviewRequest(row, checkouts)}
              <li class="gp-card flex items-center gap-2 px-3 py-2">
                <GitPullRequest size={14} class="shrink-0 text-accent" />
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-2 text-textPrimary">
                    <span class="truncate" title={row.title}>#{row.number} {row.title}</span>
                    {#if row.is_draft}<span class="gp-chip shrink-0" data-tone="neutral">draft</span>{/if}
                  </div>
                  <div class="mt-0.5 font-mono text-meta text-textMuted">
                    {row.author ? `@${row.author}` : "unknown author"}
                    <span class="{ciClass(row.ci_status)} ml-2">CI {row.ci_status}</span>
                    {#if relativeAge(row.created_at, readAt)}<span class="ml-2">opened {relativeAge(row.created_at, readAt)}</span>{/if}
                    {#if relativeAge(row.updated_at, readAt)}<span class="ml-2">updated {relativeAge(row.updated_at, readAt)}</span>{/if}
                  </div>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if localPath}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pr-inbox-open-local"
                      title={`Open ${row.repo_slug} #${row.number} in Waylode`}
                      onclick={() => void open(row)}
                    >
                      Open in repository
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    title="Open on GitHub"
                    aria-label={`Open ${row.repo_slug} #${row.number} on GitHub`}
                    onclick={() => void openOnGitHub(row)}
                  >
                    <ExternalLink size={14} />
                  </button>
                </div>
              </li>
            {/each}
          </ul>
        </div>
      {/each}
    </div>
    {#if inbox.total_count > inbox.pull_requests.length}
      <p class="mt-2 text-meta text-textMuted">
        Showing the {inbox.pull_requests.length} most recently updated of {inbox.total_count}.
      </p>
    {/if}
  {/if}
</section>
