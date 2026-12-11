<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * One pull request or merge request, read with `cmd_forge_pr_view`, and its
   * full forge-aware lifecycle: mark ready for review, edit metadata / retarget
   * base branch, update branch, open in worktree, checkout in place, review,
   * merge, close/decline, or reopen.
   *
   * Published actions go through `confirmAndRunPrAction`, which names what
   * will be published before sending it. A merge is pinned to the head commit
   * this view loaded, so a push made after the reader looked makes the forge
   * refuse instead of merging what was never shown.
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
  import {
    capabilitiesForForge,
    type ForgeCapabilities,
    type PrMergeMethod,
    type PrReviewVerdict,
    type PullRequestDetail,
    type PullRequestDiff,
  } from "../../github/types";
  import {
    forgeKindLabel,
    forgePrNoun,
    forgePrPrefix,
    type ForgeKind,
    type ForgeRepoRef,
  } from "../../forge/client";
  import { shortHash } from "../../format";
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
  import { Pencil } from "@lucide/svelte";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    forgeKind = "git_hub",
    forgeOverride = null,
    capabilities,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    forgeKind?: ForgeKind;
    forgeOverride?: ForgeRepoRef | null;
    capabilities?: ForgeCapabilities;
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

  const caps = $derived(capabilities ?? capabilitiesForForge(forgeKind));
  const forgeName = $derived(forgeKindLabel(forgeKind));
  const noun = $derived(forgePrNoun(forgeKind));
  const nounLower = $derived(noun.toLowerCase());
  const prefix = $derived(forgePrPrefix(forgeKind));
  const closeVerb = $derived(forgeKind === "bitbucket" ? "Decline" : "Close");

  let detail = $state<PullRequestDetail | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;

  // Inline metadata & target-branch editing state
  let editingBase = $state(false);
  let baseDraft = $state("");
  let editingMeta = $state(false);
  let titleDraft = $state("");
  let bodyDraft = $state("");
  let metaBaseDraft = $state("");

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
      const next = await invoke<PullRequestDetail>("cmd_forge_pr_view", {
        repoPath,
        number,
        forgeOverride: forgeOverride ?? null,
      });
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `${prefix}${number}`, error);
    }
  }

  $effect(() => {
    void number;
    void forgeKind;
    editingBase = false;
    editingMeta = false;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  function startBaseEdit() {
    if (!detail || busy || locked) return;
    baseDraft = detail.base_ref;
    editingBase = true;
  }

  function startMetaEdit() {
    if (!detail || busy || locked) return;
    titleDraft = detail.title;
    bodyDraft = detail.body;
    metaBaseDraft = detail.base_ref;
    editingMeta = true;
    editingBase = false;
  }

  function actionFailure(
    action: Parameters<typeof confirmAndRunPrAction>[1],
    error: unknown,
  ): string {
    const ref = `${prefix}${number}`;
    switch (action.kind) {
      case "merge":
        return failure("merge", ref, error);
      case "ready":
        return failure("mark ready", ref, error);
      case "edit":
        return failure("update", ref, error);
      case "close":
        return failure(closeVerb.toLowerCase(), ref, error);
      case "reopen":
        return failure("reopen", ref, error);
      case "update_branch":
        return failure("update branch for", ref, error);
      default:
        return failure("submit", "the review", error);
    }
  }

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: detail,
        forgeKind,
        forgeOverride,
      });
      if (!result) return;
      reviewBody = "";
      editingBase = false;
      editingMeta = false;
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError = actionFailure(action, error);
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
      onCheckedOut(withVerdict(result.output || `Checked out ${nounLower} ${prefix}${number} in place.`, result.policy));
    } catch (error) {
      actionError = failure("check out", `${prefix}${number}`, error);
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
      actionError = failure("open", `${prefix}${number} in a worktree`, error);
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
      `Merged ${prefix}${number}.`,
    );
  }

  function markReady() {
    void run({ kind: "ready", number }, `Marked ${prefix}${number} ready for review.`);
  }

  function updateBranch() {
    void run({ kind: "update_branch", number }, `Updated branch for ${prefix}${number}.`);
  }

  function closePr() {
    void run({ kind: "close", number }, `${closeVerb === "Decline" ? "Declined" : "Closed"} ${prefix}${number}.`);
  }

  function reopenPr() {
    void run({ kind: "reopen", number }, `Reopened ${prefix}${number}.`);
  }

  function saveBaseRetarget() {
    if (!detail) return;
    const nextBase = baseDraft.trim();
    if (!nextBase || nextBase === detail.base_ref) {
      editingBase = false;
      return;
    }
    void run({ kind: "edit", number, base: nextBase }, `Retargeted ${prefix}${number} to ${nextBase}.`);
  }

  function saveMetadataEdit() {
    if (!detail) return;
    const nextTitle = titleDraft.trim();
    const nextBase = metaBaseDraft.trim();
    const action: {
      kind: "edit";
      number: number;
      title?: string;
      body?: string;
      base?: string;
    } = { kind: "edit", number };
    if (nextTitle && nextTitle !== detail.title) action.title = nextTitle;
    if (bodyDraft !== detail.body) action.body = bodyDraft;
    if (caps.supports_retarget && nextBase && nextBase !== detail.base_ref) action.base = nextBase;
    if (action.title === undefined && action.body === undefined && action.base === undefined) {
      editingMeta = false;
      return;
    }
    void run(action, `Updated ${prefix}${number}.`);
  }

  let activeTab = $state<"overview" | "files">("overview");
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
      if (guard.isLive()) diffError = failure("load", `${prefix}${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    return () => {
      diffGuard?.cancel();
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
    <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
      <span>by {detail.author || "unknown"}</span>
      <span class="inline-flex items-center gap-1 flex-wrap">
        <span>{detail.head_ref} →</span>
        {#if editingBase}
          <input
            class="gp-field inline-block w-36 text-meta!"
            data-size="sm"
            aria-label="Target branch for {prefix}{number}"
            bind:value={baseDraft}
            disabled={busy || locked}
            onkeydown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                saveBaseRetarget();
              } else if (e.key === "Escape") {
                editingBase = false;
              }
            }}
          />
          <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busy || locked} onclick={saveBaseRetarget}>Save</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => (editingBase = false)}>Cancel</button>
        {:else if open && caps.supports_retarget}
          <button
            type="button"
            class="gp-chip cursor-pointer inline-flex items-center gap-1 hover:border-accent/35"
            data-tone="neutral"
            title="Retarget base branch"
            disabled={busy || locked}
            onclick={startBaseEdit}
          >
            <span>{detail.base_ref}</span>
            <Pencil size={10} />
          </button>
        {:else}
          <span>{detail.base_ref}</span>
        {/if}
        {#if detail.head_oid}
          <span>@ {shortHash(detail.head_oid)}</span>
        {/if}
      </span>
      {#if detail.additions > 0 || detail.deletions > 0 || detail.changed_files > 0}
        <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} files</span>
      {/if}
      <span>CI {detail.ci_status}</span>
      <span>{detail.mergeable.toLowerCase()} · {detail.merge_state.toLowerCase()}</span>
      {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{detail.state.toLowerCase()}</span>{/if}
      {#if open && caps.supports_edit && !editingMeta}
        <button
          type="button"
          class="gp-btn ml-auto"
          data-size="sm"
          disabled={busy || locked}
          onclick={startMetaEdit}
        >
          <Pencil size={11} />
          <span>Edit metadata</span>
        </button>
      {/if}
    </div>
    {#if forgeKind === "git_hub"}
      <div class="gp-segmented my-2 inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="{noun} view">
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
    {/if}
    {#if activeTab === "files" && forgeKind === "git_hub"}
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
      {#if editingMeta}
        <div class="space-y-2 rounded-lg border border-edge bg-surface/60 p-2.5">
          <input
            class="gp-field w-full"
            aria-label="Edit {nounLower} title"
            placeholder="Title"
            bind:value={titleDraft}
            disabled={busy || locked}
          />
          {#if caps.supports_retarget}
            <div class="flex items-center gap-2 text-meta text-textMuted font-mono">
              <span>Target branch:</span>
              <input
                class="gp-field w-44 text-meta!"
                data-size="sm"
                aria-label="Edit target branch"
                bind:value={metaBaseDraft}
                disabled={busy || locked}
              />
            </div>
          {/if}
          <textarea
            class="gp-field-multi w-full min-h-20 font-sans"
            aria-label="Edit {nounLower} description"
            placeholder="Description"
            bind:value={bodyDraft}
            disabled={busy || locked}
          ></textarea>
          <div class="flex items-center justify-end gap-1.5">
            <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => (editingMeta = false)}>Cancel</button>
            <button type="button" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || locked || !titleDraft.trim()} onclick={saveMetadataEdit}>Save changes…</button>
          </div>
        </div>
      {:else if detail.body.trim()}
        <div class="max-h-48 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{detail.body}</div>
        {#if detail.body_truncated}
          <div class="text-meta text-warn">The description is longer than shown here; open it on {forgeName} for the rest.</div>
        {/if}
      {:else}
        <div class="text-textMuted italic">No description.</div>
      {/if}

      <div class="flex flex-wrap items-center gap-1.5" data-pr-lifecycle-bar>
        {#if open && detail.is_draft && caps.supports_ready}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={busy || locked}
            onclick={markReady}
          >Mark ready for review</button>
        {/if}
        {#if open && caps.supports_update_branch}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            onclick={updateBranch}
          >Update branch</button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || locked || forgeKind !== "git_hub"}
          title={forgeKind === "git_hub" ? "Open in a dedicated worktree" : "Worktree checkout is currently supported for GitHub remotes"}
          onclick={() => void openInWorktree()}
        >Open in new worktree</button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || locked || forgeKind !== "git_hub"}
          title={forgeKind === "git_hub" ? "Check out in the current workspace" : "In-place checkout is currently supported for GitHub remotes"}
          onclick={() => void checkoutInPlace()}
        >Checkout in place</button>
        {#if open && caps.supports_close}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-tone="danger"
            disabled={busy || locked}
            onclick={closePr}
          >{closeVerb} {nounLower}</button>
        {:else if !open && caps.supports_reopen}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            onclick={reopenPr}
          >Reopen {nounLower}</button>
        {/if}
      </div>

      {#if open}
        <div class="space-y-1.5">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Review comment (required to comment or request changes)"
            aria-label="Review comment for {prefix}{number}"
            bind:value={reviewBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex flex-wrap gap-1.5">
            {#if caps.supports_review_approve}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
            {/if}
            {#if caps.supports_review_comment}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("comment")}>Comment…</button>
            {/if}
            {#if caps.supports_review_request_changes}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("request_changes")}>Request changes…</button>
            {/if}
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-2 pt-3">
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            Merge as
            <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for {prefix}{number}">
              {#if caps.supports_merge_squash}<option value="squash">squash</option>{/if}
              {#if caps.supports_merge}<option value="merge">merge commit</option>{/if}
              {#if caps.supports_merge_rebase}<option value="rebase">rebase</option>{/if}
            </select>
          </label>
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={(next) => (deleteBranch = next)} />
            delete branch
          </label>
          <span class="flex-1"></span>
          {#if detail.is_draft}
            <span class="text-micro text-textMuted">Mark ready to merge</span>
          {/if}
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
