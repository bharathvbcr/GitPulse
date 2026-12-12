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
    PullRequestFilesPage,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    applyPrFilePatchEntry,
    unifiedPatchFileFromSummary,
    type UnifiedPatchFile,
  } from "../../diff/unifiedPatch";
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
  const GITHUB_PR_FILES_REST_CEILING = 3000;
  const PR_FILES_PER_PAGE = 30;

  let activeTab = $state<"overview" | "files">("overview");
  let loadedFilePatches = $state<Record<string, UnifiedPatchFile>>({});
  let extraFilePaths = $state<string[]>([]);
  let loadingFilePaths = $state<Record<string, boolean>>({});
  let filePatchErrors = $state<Record<string, string>>({});
  let loadedPages = $state<number[]>([]);
  let nextPageToFetch = $state(1);
  let hasNextPage = $state(false);
  let pageLoading = $state(false);
  let pageError = $state<string | null>(null);
  let pageGuard: AsyncGuard | null = null;
  let activeFileGuards = new Set<AsyncGuard>();
  let loadedFilesKey = "";
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  const prFiles = $derived.by<UnifiedPatchFile[]>(() => {
    const prUrl = detail?.url;
    const summaries = detail?.files ?? [];
    const seen = new Set<string>();
    const out: UnifiedPatchFile[] = [];

    for (const summary of summaries) {
      seen.add(summary.path);
      const loaded = loadedFilePatches[summary.path];
      if (loaded) {
        out.push(loaded);
        continue;
      }
      const base = unifiedPatchFileFromSummary(summary, prUrl);
      if (loadingFilePaths[summary.path]) {
        out.push({ ...base, patchState: "loading" });
      } else if (filePatchErrors[summary.path]) {
        out.push({ ...base, patchState: "error", patchError: filePatchErrors[summary.path] });
      } else {
        out.push(base);
      }
    }

    for (const path of extraFilePaths) {
      if (seen.has(path)) continue;
      seen.add(path);
      const loaded = loadedFilePatches[path];
      if (loaded) out.push(loaded);
    }

    return out;
  });

  const loadedPatchCount = $derived(Object.keys(loadedFilePatches).length);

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

  function resetFilesState() {
    pageGuard?.cancel();
    for (const guard of activeFileGuards) guard.cancel();
    activeFileGuards.clear();
    loadedFilePatches = {};
    extraFilePaths = [];
    loadingFilePaths = {};
    filePatchErrors = {};
    loadedPages = [];
    nextPageToFetch = 1;
    hasNextPage = false;
    pageLoading = false;
    pageError = null;
    loadedFilesKey = "";
  }

  function mergePageResponse(pageData: PullRequestFilesPage) {
    const prUrl = detail?.url;
    const summaryPaths = new Set((detail?.files ?? []).map((f) => f.path));
    const nextMap = { ...loadedFilePatches };
    const nextExtra = [...extraFilePaths];
    const nextLoading = { ...loadingFilePaths };
    const nextErrors = { ...filePatchErrors };

    for (const entry of pageData.files) {
      nextMap[entry.filename] = applyPrFilePatchEntry(nextMap[entry.filename] ?? null, entry, prUrl);
      if (!summaryPaths.has(entry.filename) && !nextExtra.includes(entry.filename)) {
        nextExtra.push(entry.filename);
      }
      delete nextLoading[entry.filename];
      delete nextErrors[entry.filename];
    }

    loadedFilePatches = nextMap;
    extraFilePaths = nextExtra;
    loadingFilePaths = nextLoading;
    filePatchErrors = nextErrors;
    if (!loadedPages.includes(pageData.page)) {
      loadedPages = [...loadedPages, pageData.page].sort((a, b) => a - b);
    }
    hasNextPage = pageData.has_next_page;
    nextPageToFetch = Math.max(nextPageToFetch, pageData.page + 1);
  }

  async function loadFilesPage(page: number, force = false): Promise<PullRequestFilesPage | null> {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedFilesKey === key && loadedPages.includes(page)) return null;
    if (loadedFilesKey !== "" && loadedFilesKey !== key) {
      resetFilesState();
    }
    const guard = createAsyncGuard();
    pageGuard = guard;
    pageLoading = true;
    pageError = null;
    try {
      const pageData = await invoke<PullRequestFilesPage>("cmd_github_pr_files_page", {
        repoPath,
        number,
        page,
      });
      if (!guard.isLive()) return null;
      loadedFilesKey = key;
      mergePageResponse(pageData);
      return pageData;
    } catch (error) {
      if (guard.isLive()) pageError = failure("load", `#${number} files (page ${page})`, error);
      return null;
    } finally {
      if (guard.isLive()) pageLoading = false;
    }
  }

  async function requestFilePatch(filePath: string) {
    if (loadedFilePatches[filePath]) return;
    loadingFilePaths = { ...loadingFilePaths, [filePath]: true };
    const clearedErrors = { ...filePatchErrors };
    delete clearedErrors[filePath];
    filePatchErrors = clearedErrors;

    const guard = createAsyncGuard();
    activeFileGuards.add(guard);
    const index = prFiles.findIndex((f) => f.path === filePath);
    const estimatedPage = index >= 0 ? Math.floor(index / PR_FILES_PER_PAGE) + 1 : nextPageToFetch;

    try {
      const candidatePages: number[] = [];
      if (!loadedPages.includes(estimatedPage)) {
        candidatePages.push(estimatedPage);
      }
      const maxPages = Math.min(
        Math.ceil(GITHUB_PR_FILES_REST_CEILING / PR_FILES_PER_PAGE),
        Math.max(1, Math.ceil((detail?.changed_files ?? prFiles.length) / PR_FILES_PER_PAGE)),
      );
      for (let p = 1; p <= maxPages; p += 1) {
        if (!loadedPages.includes(p) && !candidatePages.includes(p)) {
          candidatePages.push(p);
        }
      }

      for (const page of candidatePages) {
        const res = await invoke<PullRequestFilesPage>("cmd_github_pr_files_page", {
          repoPath,
          number,
          page,
        });
        if (!guard.isLive()) return;
        loadedFilesKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
        mergePageResponse(res);
        if (loadedFilePatches[filePath]) return;
        if (!res.has_next_page && page >= estimatedPage) break;
      }

      if (!loadedFilePatches[filePath] && guard.isLive()) {
        filePatchErrors = {
          ...filePatchErrors,
          [filePath]: "This file was not returned by GitHub's paginated files API.",
        };
      }
    } catch (error) {
      if (guard.isLive()) {
        filePatchErrors = {
          ...filePatchErrors,
          [filePath]: failure("load", filePath, error),
        };
      }
    } finally {
      activeFileGuards.delete(guard);
      if (guard.isLive()) {
        const nextLoading = { ...loadingFilePaths };
        delete nextLoading[filePath];
        loadingFilePaths = nextLoading;
      }
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files" && loadedPages.length === 0 && !pageLoading) {
      void loadFilesPage(1);
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    activeTab = "overview";
    resetFilesState();
    return () => {
      pageGuard?.cancel();
      for (const guard of activeFileGuards) guard.cancel();
      activeFileGuards.clear();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedFilesKey !== "" && loadedFilesKey !== key && !pageLoading && !pageError) {
      resetFilesState();
      void loadFilesPage(1, true);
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
    {#if activeTab === "files"}
      {#if detail.changed_files > GITHUB_PR_FILES_REST_CEILING}
        <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="warn" data-testid="pr-files-api-ceiling-notice">
          <span>
            This pull request changes {detail.changed_files} files. GitHub's REST API lists up to {GITHUB_PR_FILES_REST_CEILING} files per pull request.
          </span>
          <a
            href={`${detail.url}/files`}
            target="_blank"
            rel="noopener noreferrer"
            class="font-mono text-accent hover:underline shrink-0"
          >
            View all on GitHub
          </a>
        </div>
      {/if}
      {#if pageError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{pageError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadFilesPage(nextPageToFetch, true)}>Try again</button>
        </div>
      {/if}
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
      {#if prFiles.length === 0 && pageLoading}
        <Skeleton variant="text" count={4} />
      {:else}
        <UnifiedPatchView
          files={prFiles}
          resetKey={reviewScopeKey}
          emptyMessage="No textual file changes in this pull request."
          comments={prComments}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
          onRequestFilePatch={(filePath) => void requestFilePatch(filePath)}
        />
        {#if hasNextPage || pageLoading}
          <div class="flex flex-wrap items-center justify-between gap-2 pt-1 text-micro font-mono text-textMuted" data-testid="pr-files-pagination-bar">
            <span>
              Loaded patches for {loadedPatchCount} of {detail.changed_files} files
              {#if loadedPages.length > 0}
                ({loadedPages.length} {loadedPages.length === 1 ? "page" : "pages"})
              {/if}
            </span>
            {#if hasNextPage}
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={pageLoading}
                data-testid="pr-load-next-files-page"
                onclick={() => void loadFilesPage(nextPageToFetch)}
              >
                {pageLoading ? "Loading page…" : `Load page ${nextPageToFetch}`}
              </button>
            {:else if pageLoading}
              <span>Loading patches…</span>
            {/if}
          </div>
        {/if}
      {/if}
    {:else}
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
