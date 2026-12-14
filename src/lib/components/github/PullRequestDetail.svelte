<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Unified pull/merge request detail view across GitHub, GitLab, and Bitbucket:
   * Overview (with 64 KiB in-app body pagination), Checks (with on-demand bounded
   * failure logs or web URL fallback), Conversation, and Files (per-file diffstat
   * for all forges, plus inline patch & review comments on GitHub).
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
    ForgeCheckLog,
    ForgeCheckRun,
    ForgePrDetail,
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import {
    forgeKindLabel,
    getForgeCheckLog,
    getForgePrBodyPage,
    getForgePrDetail,
    postForgeNote,
    type ForgeRepoRef,
  } from "../../forge/client";
  import { openExternal } from "../../desktop/openExternal";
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

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    forgeRepo = null,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** Active forge repository identity (GitHub, GitLab, or Bitbucket). */
    forgeRepo?: ForgeRepoRef | null;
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

  type DetailTab = "overview" | "checks" | "conversation" | "files";

  let detail = $state<ForgePrDetail | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;

  let bodyLoadingMore = $state(false);
  let bodyPageError = $state<string | null>(null);

  let checkLogs = $state<Record<string, ForgeCheckLog>>({});
  let checkLogLoading = $state<Record<string, boolean>>({});
  let checkLogErrors = $state<Record<string, string>>({});

  const isGitHub = $derived(!forgeRepo || forgeRepo.kind === "git_hub");
  const forgeLabel = $derived(forgeRepo ? forgeKindLabel(forgeRepo.kind) : "GitHub");

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function adaptLegacyDetail(legacy: PullRequestDetail): ForgePrDetail {
    return {
      ...legacy,
      body_total_bytes: legacy.body.length,
      body_next_offset: legacy.body_truncated ? legacy.body.length : null,
      labels: [],
      check_summary: { total: 0, passed: 0, failed: 0, pending: 0 },
      checks: [],
      conversation: [],
      files: [],
    };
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
    bodyPageError = null;
    try {
      const next = forgeRepo
        ? await getForgePrDetail(forgeRepo, number, repoPath)
        : adaptLegacyDetail(await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }));
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `#${number}`, error);
    }
  }

  $effect(() => {
    void number;
    void forgeRepo;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  async function loadMoreBody() {
    if (!detail || !forgeRepo || !detail.body_truncated || detail.body_next_offset === null || bodyLoadingMore) {
      return;
    }
    bodyLoadingMore = true;
    bodyPageError = null;
    try {
      const page = await getForgePrBodyPage(forgeRepo, number, detail.body_next_offset, repoPath);
      detail = {
        ...detail,
        body: `${detail.body}${page.body}`,
        body_truncated: page.has_more,
        body_total_bytes: page.total_bytes,
        body_next_offset: page.next_offset,
      };
    } catch (error) {
      bodyPageError = failure("load", `more of #${number} description`, error);
    } finally {
      bodyLoadingMore = false;
    }
  }

  function checkIsFailed(check: ForgeCheckRun): boolean {
    const conc = (check.conclusion || check.status).toLowerCase();
    return ["failure", "failed", "error", "cancelled", "canceled", "timed_out", "action_required", "startup_failure", "stale"].includes(conc);
  }

  function checkTone(check: ForgeCheckRun): "ok" | "danger" | "warn" | "neutral" {
    if (checkIsFailed(check)) return "danger";
    const s = (check.conclusion || check.status).toLowerCase();
    if (["success", "successful", "passed"].includes(s)) return "ok";
    if (["pending", "in_progress", "inprogress", "queued", "running", "waiting", "created"].includes(s)) return "warn";
    return "neutral";
  }

  async function loadCheckLog(check: ForgeCheckRun) {
    if (!forgeRepo || checkLogLoading[check.id]) return;
    checkLogLoading = { ...checkLogLoading, [check.id]: true };
    const nextErrors = { ...checkLogErrors };
    delete nextErrors[check.id];
    checkLogErrors = nextErrors;
    try {
      const result = await getForgeCheckLog(forgeRepo, number, check.id, repoPath);
      checkLogs = { ...checkLogs, [check.id]: result };
    } catch (error) {
      checkLogErrors = {
        ...checkLogErrors,
        [check.id]: failure("load", `logs for ${check.name}`, error),
      };
    } finally {
      checkLogLoading = { ...checkLogLoading, [check.id]: false };
    }
  }

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      reviewBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError = action.kind === "merge"
        ? failure("merge", `#${number}`, error)
        : failure("submit", "the review", error);
    } finally {
      busy = false;
    }
  }

  async function submitForgeNote() {
    if (busy || !forgeRepo || !reviewBody.trim()) return;
    busy = true;
    actionError = null;
    try {
      await postForgeNote(forgeRepo, number, reviewBody.trim());
      reviewBody = "";
      onChanged(`Posted comment on #${number}.`);
      await load();
    } catch (error) {
      actionError = failure("post", `comment on #${number}`, error);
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

  let activeTab = $state<DetailTab>("overview");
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
    if (!isGitHub) return;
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

  function selectTab(tab: DetailTab) {
    activeTab = tab;
    if (tab === "files" && isGitHub) void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    checkLogs = {};
    checkLogLoading = {};
    checkLogErrors = {};
    return () => {
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (isGitHub && activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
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
    <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono items-center">
      <span>by {detail.author || "unknown"}</span>
      <span>{detail.head_ref} → {detail.base_ref}{#if detail.head_oid} @ {shortHash(detail.head_oid)}{/if}</span>
      <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} files</span>
      <span>
        CI {detail.ci_status}
        {#if detail.check_summary.total > 0}
          ({detail.check_summary.passed}/{detail.check_summary.total})
        {/if}
      </span>
      {#if detail.mergeable || detail.merge_state}
        <span>{detail.mergeable.toLowerCase()}{#if detail.merge_state} · {detail.merge_state.toLowerCase()}{/if}</span>
      {/if}
      {#if detail.review_decision}
        <span class="gp-chip" data-tone={detail.review_decision === "APPROVED" ? "ok" : detail.review_decision === "CHANGES_REQUESTED" ? "danger" : "warn"}>
          {detail.review_decision.toLowerCase().replaceAll("_", " ")}
        </span>
      {/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{detail.state.toLowerCase()}</span>{/if}
      {#each detail.labels as label (label)}
        <span class="gp-chip" data-tone="neutral">{label}</span>
      {/each}
    </div>

    <div class="gp-segmented my-2 inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
      {#each ([
        ["overview", "Overview"],
        ["checks", `Checks (${detail.checks.length})`],
        ["conversation", `Conversation (${detail.conversation.length})`],
        ["files", `Files (${detail.files.length || detail.changed_files})`],
      ] as const) as [tabId, tabLabel] (tabId)}
        <button
          type="button"
          role="tab"
          class="gp-seg-btn px-2! text-micro"
          aria-selected={activeTab === tabId}
          data-active={activeTab === tabId ? "true" : "false"}
          data-testid={`pr-tab-${tabId}`}
          onclick={() => selectTab(tabId)}
        >
          {#if macos && activeTab === tabId}
            <span
              class="gp-liquid-selection gp-gpu"
              aria-hidden="true"
              in:receiveSelection={{ key: "pr-detail-view" }}
              out:sendSelection={{ key: "pr-detail-view" }}
            ></span>
          {/if}
          <span>{tabLabel}</span>
        </button>
      {/each}
    </div>

    {#if activeTab === "checks"}
      <div class="space-y-2" data-testid="pr-checks-panel">
        {#if detail.checks.length === 0}
          <div class="text-textMuted italic">No checks or pipeline jobs reported for this pull request.</div>
        {:else}
          {#each detail.checks as check (check.id)}
            {@const logRes = checkLogs[check.id]}
            {@const logBusy = checkLogLoading[check.id] ?? false}
            {@const logErr = checkLogErrors[check.id]}
            <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2 min-w-0">
                  <span class="gp-chip" data-tone={checkTone(check)}>
                    {(check.conclusion || check.status || "unknown").replaceAll("_", " ")}
                  </span>
                  <span class="font-mono text-textPrimary truncate">{check.name}</span>
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  {#if checkIsFailed(check) || check.log_available}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={logBusy || !forgeRepo}
                      data-testid={`pr-check-log-btn-${check.id}`}
                      onclick={() => void loadCheckLog(check)}
                    >
                      {logBusy ? "Loading log…" : "View failure log"}
                    </button>
                  {/if}
                  {#if check.url}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => openExternal(check.url)}
                    >
                      Open
                    </button>
                  {/if}
                </div>
              </div>
              {#if logErr}
                <div class="gp-notice" data-tone="danger" role="alert">{logErr}</div>
              {:else if logRes}
                {#if logRes.available}
                  <div class="space-y-1">
                    {#if logRes.truncated}
                      <div class="text-micro text-warn">Showing last 256 KiB of job log.</div>
                    {/if}
                    <pre class="max-h-64 overflow-auto rounded-md border border-edge bg-background p-2 font-mono text-micro text-textPrimary/90 whitespace-pre-wrap">{logRes.log || "(empty log output)"}</pre>
                  </div>
                {:else}
                  <div class="gp-notice flex items-center justify-between gap-2" data-tone="neutral" role="status">
                    <span class="min-w-0 flex-1">{logRes.unavailable_reason ?? "Job log unavailable."}</span>
                    {#if logRes.web_url}
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        onclick={() => openExternal(logRes.web_url!)}
                      >
                        Open on {forgeLabel}
                      </button>
                    {/if}
                  </div>
                {/if}
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    {:else if activeTab === "conversation"}
      <div class="space-y-2" data-testid="pr-conversation-panel">
        {#if detail.conversation.length === 0}
          <div class="text-textMuted italic">No comments or reviews yet.</div>
        {:else}
          {#each detail.conversation as item (item.id)}
            <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-1">
              <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted font-mono">
                <span class="font-medium text-textPrimary">{item.author || "unknown"}</span>
                <span class="gp-chip" data-tone={item.state === "APPROVED" ? "ok" : item.state === "CHANGES_REQUESTED" ? "danger" : "neutral"}>
                  {item.state ? item.state.toLowerCase().replaceAll("_", " ") : item.kind}
                </span>
                {#if item.created_at}<span>{item.created_at}</span>{/if}
              </div>
              {#if item.body.trim()}
                <div class="whitespace-pre-wrap font-sans text-textPrimary/90 leading-relaxed">{item.body}</div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    {:else if activeTab === "files"}
      <div class="space-y-2.5" data-testid="pr-files-panel">
        {#if detail.files.length > 0}
          <div class="rounded-lg border border-edge bg-surface/60 space-y-1 p-1.5">
            {#each detail.files as file (file.path)}
              <div class="flex items-center justify-between gap-2 px-2 py-1 font-mono text-micro">
                <div class="flex items-center gap-2 min-w-0">
                  <span class="gp-chip shrink-0" data-tone={file.status === "added" ? "ok" : file.status === "removed" ? "danger" : "neutral"}>
                    {file.status}
                  </span>
                  <span class="truncate text-textPrimary">{file.path}</span>
                </div>
                <span class="shrink-0">
                  <span class="text-ok">+{file.additions}</span>
                  <span class="text-danger ml-1">−{file.deletions}</span>
                </span>
              </div>
            {/each}
          </div>
        {:else if !isGitHub}
          <div class="text-textMuted italic">No per-file diffstat available.</div>
        {/if}

        {#if isGitHub}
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
        {/if}
      </div>
    {:else}
      {#if detail.body.trim()}
        <div class="max-h-64 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{detail.body}</div>
        {#if detail.body_truncated}
          <div class="flex flex-wrap items-center gap-2 text-meta text-warn">
            {#if forgeRepo && detail.body_next_offset !== null}
              <span>The description is longer than shown here (showing {detail.body.length.toLocaleString()} of {detail.body_total_bytes.toLocaleString()} bytes).</span>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={bodyLoadingMore}
                data-testid="pr-load-more-body"
                onclick={() => void loadMoreBody()}
              >
                {bodyLoadingMore ? "Loading…" : "Load more description"}
              </button>
            {:else}
              <span>The description is longer than shown here; open it on {forgeLabel} for the rest.</span>
            {/if}
          </div>
        {/if}
        {#if bodyPageError}
          <div class="gp-notice" data-tone="danger" role="alert">{bodyPageError}</div>
        {/if}
      {:else}
        <div class="text-textMuted italic">No description.</div>
      {/if}

      {#if isGitHub}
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
      {:else if open && forgeRepo}
        <div class="space-y-1.5">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Post a comment on {forgeLabel} #{number}"
            aria-label="Comment for #{number}"
            bind:value={reviewBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex flex-wrap gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked || !reviewBody.trim()}
              onclick={() => void submitForgeNote()}
            >Post comment</button>
          </div>
        </div>
      {/if}
    {/if}
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
