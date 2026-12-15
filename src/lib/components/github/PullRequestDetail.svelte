<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * One pull request, read with `gh pr view`, and the things a reader does
   * to it from here: open it in a new worktree, check it out in place,
   * approve, comment / request changes, merge.
   *
   * Published actions go through `confirmAndRunPrAction`, which names what
   * will be published before sending it. A merge is pinned to the head commit
   * this view loaded (`--match-head-commit`), so a push made after the reader
   * looked makes gh refuse instead of merging what was never shown.
   */
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { verdictLabel } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestTimelineItem,
    PullRequestTimelinePage,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import MarkdownBody from "../MarkdownBody.svelte";
  import type { MarkdownCheckboxToggleEvent } from "../../files/markdownLinks";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** A list-row checkout or worktree open is already in flight. */
    locked?: boolean;
    /**
     * Called after an action succeeded, so the list can reload, with what the
     * action reported. The confirmation is the caller's to show: a merged pull
     * request leaves the list and takes this row with it, so a notice kept here
     * would vanish with the very thing it confirms.
     */
    onChanged: (message: string) => void;
    /** In-place checkout succeeded. The parent refreshes the open checkout. */
    onCheckedOut: (message: string) => void;
    /** A worktree was opened. The parent refreshes what lists worktrees; `onChanged` is used when absent. */
    onWorktreeOpened?: (message: string) => void;
    /** Tells the parent whether this row is mid-action, so the list rows lock too. */
    onBusyChange?: (busy: boolean) => void;
  } = $props();

  let detail = $state<PullRequestDetail | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  $effect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  });

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `#${number}`, error);
    }
  }

  $effect(() => {
    void number;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      if (action.kind === "review") reviewBody = "";
      if (action.kind === "comment") commentBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      if (action.kind === "comment") {
        await loadTimeline({ force: true });
      } else {
        await load();
      }
    } catch (error) {
      actionError = action.kind === "merge"
        ? failure("merge", `#${number}`, error)
        : action.kind === "comment"
          ? failure("post", "the comment", error)
          : action.kind === "toggle_checklist_item"
            ? failure("update", "the checklist", error)
            : failure("submit", "the review", error);
    } finally {
      busy = false;
    }
  }

  async function checkoutInPlace() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number);
      onCheckedOut(withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy));
    } catch (error) {
      actionError = failure("check out", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function openInWorktree() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await openPullRequestWorktree(repoPath, number);
      (onWorktreeOpened ?? onChanged)(withVerdict(describePrWorktree(result.output), result.policy));
    } catch (error) {
      actionError = failure("open", `#${number} in a worktree`, error);
    } finally {
      busy = false;
    }
  }

  function review(verdict: PrReviewVerdict) {
    void run({ kind: "review", number, verdict, body: reviewBody }, "Review submitted.");
  }

  function merge() {
    if (!detail) return;
    void run(
      { kind: "merge", number, method: mergeMethod, delete_branch: deleteBranch, head_oid: detail.head_oid },
      `Merged #${number}.`,
    );
  }

  function postComment() {
    if (!commentBody.trim()) return;
    void run({ kind: "comment", number, body: commentBody }, "Comment posted.");
  }

  function toggleChecklistItem(event: MarkdownCheckboxToggleEvent) {
    if (!detail || busy || locked || detail.body_truncated) return;
    void run(
      {
        kind: "toggle_checklist_item",
        number,
        item_index: event.index,
        expected_checked: event.checked,
        expected_updated_at: detail.updated_at,
        expected_body: detail.body,
        item_label: event.label,
      },
      "Checklist updated.",
    );
  }

  let activeTab = $state<"overview" | "conversation" | "files">("overview");
  let commentBody = $state("");
  let timelineItems = $state<PullRequestTimelineItem[]>([]);
  let timelineTotalCount = $state(0);
  let timelineHasNext = $state(false);
  let timelineCursor = $state<string | null>(null);
  let timelineLoaded = $state(false);
  let timelineLoading = $state(false);
  let timelineError = $state<string | null>(null);
  let timelineGuard: AsyncGuard | null = null;
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (prComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        prComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${prComments.length} review comment${prComments.length === 1 ? "" : "s"}.`
            : `Sent ${prComments.length} review comment${prComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  async function loadDiff(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && diff !== null) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
      if (guard.isLive()) {
        diff = next;
        loadedDiffKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function reviewStateTone(state: string): "ok" | "danger" | "neutral" {
    if (state === "APPROVED") return "ok";
    if (state === "CHANGES_REQUESTED") return "danger";
    return "neutral";
  }

  function reviewStateLabel(state: string): string {
    return state ? state.toLowerCase().replaceAll("_", " ") : "reviewed";
  }

  function formatTimelineTimestamp(iso: string): string {
    if (!iso) return "";
    const parsed = new Date(iso);
    if (Number.isNaN(parsed.getTime())) return iso;
    return parsed.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  }

  async function loadTimeline(options: { append?: boolean; force?: boolean } = {}) {
    const { append = false, force = false } = options;
    if (!append && !force && timelineLoaded) return;
    if (append && (!timelineHasNext || !timelineCursor || timelineLoading)) return;
    timelineGuard?.cancel();
    const guard = createAsyncGuard();
    timelineGuard = guard;
    timelineLoading = true;
    timelineError = null;
    try {
      const page = await invoke<PullRequestTimelinePage>("cmd_github_pr_timeline", {
        repoPath,
        number,
        after: append ? timelineCursor : null,
        pageSize: 25,
      });
      if (!guard.isLive()) return;
      if (append) {
        const seen = new Set(timelineItems.map((item) => item.id).filter(Boolean));
        const nextItems = page.items.filter((item) => !item.id || !seen.has(item.id));
        timelineItems = [...timelineItems, ...nextItems];
      } else {
        timelineItems = page.items;
      }
      timelineTotalCount = page.total_count;
      timelineHasNext = page.has_next_page;
      timelineCursor = page.end_cursor;
      timelineLoaded = true;
    } catch (error) {
      if (guard.isLive()) timelineError = failure("load", `#${number} conversation`, error);
    } finally {
      if (guard.isLive()) timelineLoading = false;
    }
  }

  function selectTab(tab: "overview" | "conversation" | "files") {
    activeTab = tab;
    if (tab === "conversation") void loadTimeline();
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    timelineGuard?.cancel();
    activeTab = "overview";
    commentBody = "";
    timelineItems = [];
    timelineTotalCount = 0;
    timelineHasNext = false;
    timelineCursor = null;
    timelineLoaded = false;
    timelineLoading = false;
    timelineError = null;
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    return () => {
      diffGuard?.cancel();
      timelineGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
      void loadDiff();
    }
  });
</script>

<div data-pr-detail={number} class="mt-2 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-3">
  {#if loadError}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
    </div>
  {:else if !detail}
    <Skeleton variant="text" count={2} />
  {:else}
    <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
      <span>by {detail.author || "unknown"}</span>
      <span>{detail.head_ref} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
      <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} files</span>
      <span>CI {detail.ci_status}</span>
      <span>{detail.mergeable.toLowerCase()} · {detail.merge_state.toLowerCase()}</span>
      {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{detail.state.toLowerCase()}</span>{/if}
    </div>
    <div class="gp-segmented my-2 inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "overview"}
        data-active={activeTab === "overview" ? "true" : "false"}
        onclick={() => selectTab("overview")}
      >
        {#if macos && activeTab === "overview"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Overview</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "conversation"}
        data-active={activeTab === "conversation" ? "true" : "false"}
        data-testid="pr-tab-conversation"
        onclick={() => selectTab("conversation")}
      >
        {#if macos && activeTab === "conversation"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Conversation{timelineLoaded ? ` (${timelineTotalCount})` : ""}</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "files"}
        data-active={activeTab === "files" ? "true" : "false"}
        onclick={() => selectTab("files")}
      >
        {#if macos && activeTab === "files"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Files ({detail.changed_files})</span>
      </button>
    </div>
    {#if activeTab === "conversation"}
      <div class="space-y-3" data-testid="pr-conversation-panel">
        <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
          <span>
            {#if timelineLoaded}
              Showing {timelineItems.length} of {timelineTotalCount} {timelineTotalCount === 1 ? "entry" : "entries"}
            {:else if timelineLoading}
              Loading conversation…
            {:else}
              Conversation
            {/if}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={timelineLoading}
            onclick={() => void loadTimeline({ force: true })}
          >Refresh</button>
        </div>

        {#if timelineLoading && !timelineLoaded}
          <Skeleton variant="text" count={3} />
        {:else if timelineError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{timelineError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadTimeline({ force: true })}>Try again</button>
          </div>
        {:else if timelineItems.length === 0}
          <div class="text-meta text-textMuted italic">No comments or reviews yet.</div>
        {:else}
          <div class="space-y-2.5 max-h-96 overflow-auto pr-1" data-testid="pr-timeline-list">
            {#each timelineItems as item (item.id || `${item.kind}:${item.created_at}:${item.author}`)}
              <article class="rounded-lg border border-edge bg-surface/50 p-2.5 space-y-1.5" data-timeline-kind={item.kind}>
                <header class="flex flex-wrap items-center gap-2 text-micro text-textMuted">
                  <span class="font-medium text-textPrimary">{item.author || "ghost"}</span>
                  {#if item.kind === "review"}
                    <span class="gp-chip" data-tone={reviewStateTone(item.state)}>{reviewStateLabel(item.state)}</span>
                  {:else}
                    <span>commented</span>
                  {/if}
                  {#if item.created_at}
                    <span class="font-mono">{formatTimelineTimestamp(item.created_at)}</span>
                  {/if}
                </header>
                {#if item.body.trim()}
                  <MarkdownBody source={item.body} class="text-meta text-textPrimary/90 select-text" />
                  {#if item.body_truncated}
                    <div class="text-micro text-warn">This comment is longer than shown here; open it on GitHub for the rest.</div>
                  {/if}
                {/if}
                {#if item.review_comments.length > 0}
                  <div class="mt-2 space-y-2 pl-2.5">
                    {#each item.review_comments as rc (rc.id || `${rc.path}:${rc.line}:${rc.created_at}`)}
                      <div class="space-y-1 rounded-md bg-background/40 p-2">
                        <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted font-mono">
                          <span class="text-textPrimary/90">{rc.path}{rc.line ? `:${rc.line}` : ""}</span>
                          <span>by {rc.author || "ghost"}</span>
                        </div>
                        {#if rc.body.trim()}
                          <MarkdownBody source={rc.body} class="text-meta text-textPrimary/90 select-text" />
                        {/if}
                      </div>
                    {/each}
                    {#if item.review_comments_truncated}
                      <div class="text-micro text-warn">Additional inline comments exist on GitHub.</div>
                    {/if}
                  </div>
                {/if}
              </article>
            {/each}
          </div>

          {#if timelineHasNext && timelineCursor}
            <div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={timelineLoading}
                data-testid="pr-timeline-load-more"
                onclick={() => void loadTimeline({ append: true })}
              >{timelineLoading ? "Loading…" : "Load more"}</button>
            </div>
          {/if}
        {/if}

        <div class="space-y-1.5 pt-2">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Write a comment (Markdown supported)"
            aria-label="Discussion comment for #{number}"
            bind:value={commentBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-post-comment-btn"
              disabled={busy || locked || !commentBody.trim()}
              onclick={postComment}
            >Comment…</button>
          </div>
        </div>
      </div>
    {:else if activeTab === "files"}
      {#if diffLoading && !diff}
        <Skeleton variant="text" count={4} />
      {:else if diffError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{diffError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
        </div>
      {:else if diff}
        {#if prComments.length > 0}
          <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
            <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
              {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
            </span>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={sendingComments}
              data-testid="pr-send-review-comments"
              onclick={() => void sendPrCommentsToAgent("terminal")}
            >
              Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingComments}
              data-testid="pr-send-review-comments-mavi"
              onclick={() => void sendPrCommentsToAgent("mavi")}
            >
              Send to Mavi
            </button>
            <button
              type="button"
              class="gp-btn ml-auto"
              data-variant="ghost"
              data-size="sm"
              onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
            >
              Clear
            </button>
          </div>
        {/if}
        <UnifiedPatchView
          patch={diff.patch}
          truncated={diff.truncated}
          totalBytes={diff.total_bytes}
          emptyMessage="No textual file changes in this pull request."
          comments={prComments}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
        />
      {/if}
    {:else}
      {#if detail.body.trim()}
      <div class="max-h-72 overflow-auto" data-testid="pr-description-body">
        <MarkdownBody
          source={detail.body}
          class="text-meta text-textPrimary/90 select-text"
          onToggleCheckbox={!detail.body_truncated ? toggleChecklistItem : undefined}
        />
      </div>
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
        onclick={() => void openInWorktree()}
      >Open in new worktree</button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy || locked}
        onclick={() => void checkoutInPlace()}
      >Checkout in place</button>
    </div>

    {#if open}
      <div class="space-y-1.5">
        <textarea
          class="gp-field-multi w-full min-h-16 font-sans"
          placeholder="Review comment (required to comment or request changes)"
          aria-label="Review comment for #{number}"
          bind:value={reviewBody}
          disabled={busy || locked}
        ></textarea>
        <div class="flex flex-wrap gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("comment")}>Comment…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("request_changes")}>Request changes…</button>
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-2 pt-3">
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          Merge as
          <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for #{number}">
            <option value="squash">squash</option>
            <option value="merge">merge commit</option>
            <option value="rebase">rebase</option>
          </select>
        </label>
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={(next) => (deleteBranch = next)} />
          delete branch
        </label>
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          disabled={busy || locked || detail.is_draft}
          title={detail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(detail.head_oid)}`}
          onclick={merge}
        >Merge…</button>
      </div>
    {/if}
    {/if}
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
