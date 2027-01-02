<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The Git tab's open pull requests, one line each. A row names its pull
   * request with `data-tip-pr`, so the app's Tooltip opens the shared hover card
   * beside the column; choosing a row opens it in Work → Remote.
   *
   * The list is whatever the last pull-request read returned. This section asks
   * GitHub only when the person presses Refresh, never on its own.
   */
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import GitPullRequestDraft from "@lucide/svelte/icons/git-pull-request-draft";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { openPullRequest } from "../github/openPullRequest";
  import { ciFact, pullRequestLine, reviewFact, type PrTone } from "../github/prPresentation";
  import type { GitHubContext } from "../github/types";
  import { readGitHubContext } from "../ipc/githubContext";
  import { formatError } from "../ui/formatError";

  let {
    collapsed,
    onToggle,
    currentNumber = null,
  }: {
    collapsed: boolean;
    onToggle: () => void;
    /** The checked-out branch's pull request, as the sidebar already matched it. */
    currentNumber?: number | null;
  } = $props();

  const TONES: Partial<Record<PrTone, string>> = { ok: "text-ok", danger: "text-danger", warn: "text-warn" };
  const toneClass = (tone: PrTone | undefined) => (tone && TONES[tone]) || "text-textMuted";

  const repo = $derived($currentPullRequests.repoPath);
  const read = $derived($currentPullRequests.read);
  const prs = $derived(read?.prs ?? []);

  /** Per repository: a read that is out, and why the last one failed. */
  let reading = $state<Record<string, boolean>>({});
  let failures = $state<Record<string, { why: string; at: number }>>({});
  const loading = $derived(repo ? reading[repo] === true : false);
  const failed = $derived(repo ? failures[repo] : undefined);
  // A list read after the failure, by this section or anything else, answers it.
  const failure = $derived(failed && !(read && read.at > failed.at) ? failed.why : "");

  function whyUnread(context: GitHubContext): string {
    const error = context.error || context.prs_error;
    if (error) return error;
    if (context.available) return "";
    return context.cli_present ? "GitHub is not available for this repository." : "The GitHub CLI (gh) is not installed.";
  }

  async function refresh(path: string) {
    if (reading[path]) return;
    reading[path] = true;
    try {
      // A read that succeeds records itself in `pullRequestReads`.
      const why = whyUnread(await readGitHubContext<GitHubContext>(path, { force: true }));
      failures[path] = { why, at: Date.now() };
    } catch (error) {
      failures[path] = { why: formatError(error), at: Date.now() };
    } finally {
      reading[path] = false;
    }
  }
</script>

{#if repo}
  <div data-testid="sidebar-pull-requests">
    <div class="flex items-center justify-between px-2 mb-1">
      <button
        type="button"
        onclick={onToggle}
        aria-expanded={!collapsed}
        title={collapsed ? "Expand pull requests" : "Collapse pull requests"}
        class="flex items-center gap-1 gp-label hover:text-textPrimary transition-colors"
      >
        {#if collapsed}<ChevronRight size={12} />{:else}<ChevronDown size={12} />{/if}
        <span>Pull Requests{read ? ` (${prs.length}${read.truncated ? "+" : ""})` : ""}</span>
      </button>
      {#if !collapsed}
        <button
          type="button"
          onclick={() => repo && void refresh(repo)}
          disabled={loading}
          title={read ? "Refresh pull requests" : "Read pull requests from GitHub"}
          aria-label="Refresh pull requests"
          class="min-w-6 min-h-6 inline-flex items-center justify-center rounded-full hover:bg-surfaceHover hover:text-accent disabled:opacity-40 transition-colors"
        >
          <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        </button>
      {/if}
    </div>

    {#if !collapsed}
      {#if failure}
        <div class="text-meta text-warn px-2 py-1 break-words" role="status">Couldn't read pull requests. {failure}</div>
      {/if}
      {#if prs.length > 0}
        <ul class="max-h-48 overflow-y-auto" aria-label="Open pull requests" data-tip-place="beside">
          {#each prs as pr (pr.number)}
            {@const current = pr.number === currentNumber}
            {@const review = reviewFact(pr)}
            {@const Icon = pr.is_draft ? GitPullRequestDraft : GitPullRequest}
            <li>
              <button
                type="button"
                class="w-full min-w-0 px-2 py-1.5 rounded-full flex items-center gap-1.5 text-left text-meta hover:bg-surfaceHover transition-colors"
                data-sidebar-pr={pr.number}
                data-tip-pr={pr.number}
                data-tip-pr-repo={repo}
                aria-label="{pullRequestLine(pr)}: {pr.title}. Open"
                aria-current={current ? "true" : undefined}
                onclick={() => repo && void openPullRequest(pr.number, { repoPath: repo, url: pr.url })}
              >
                <Icon size={12} class="shrink-0 {toneClass(ciFact(pr.ci_status).tone)}" aria-hidden="true" />
                <span class="shrink-0 font-mono text-textMuted">#{pr.number}</span>
                <span class="min-w-0 flex-1 truncate {current ? 'font-semibold text-accent' : 'text-textPrimary'}">{pr.title}</span>
                {#if review}
                  <span class="shrink-0 text-micro {toneClass(review.tone)}" aria-hidden="true">●</span>
                {/if}
              </button>
            </li>
          {/each}
        </ul>
        {#if read?.truncated}
          <div class="text-micro text-textMuted px-2 pt-1">Showing the first {prs.length}; more are open.</div>
        {/if}
      {:else if read}
        <div class="text-meta text-faint px-2 py-1.5 italic">No open pull requests</div>
      {:else if loading}
        <div class="text-meta text-faint px-2 py-1.5 italic">Reading pull requests…</div>
      {:else if !failure}
        <div class="text-meta text-faint px-2 py-1.5 italic">Not read yet. Refresh asks GitHub.</div>
      {/if}
    {/if}
  </div>
{/if}
