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
    reviewCommentsToInlinePayload,
    runPrThreadAction,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFilePatch,
    PullRequestFilesPage,
    PullRequestReviewThread,
    PullRequestReviewThreads,
  } from "../../github/types";
  import {
    forgeKindLabel,
    forgePrNoun,
    forgePrPrefix,
    type ForgeCapabilities,
    type ForgeKind,
  } from "../../forge/client";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    applyPatchToUnifiedFile,
    splitUnifiedPatch,
    unifiedPatchFileFromPrEntry,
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
    forgeKind = "git_hub",
    capabilities = null,
    remoteName = null,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    forgeKind?: ForgeKind | null;
    capabilities?: ForgeCapabilities | null;
    remoteName?: string | null;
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

  const resolvedKind = $derived<ForgeKind>(forgeKind ?? "git_hub");
  const prPrefix = $derived(forgePrPrefix(resolvedKind));
  const prNoun = $derived(forgePrNoun(resolvedKind));
  const forgeName = $derived(forgeKindLabel(resolvedKind));
  const caps = $derived<ForgeCapabilities>(
    capabilities ?? {
      diffs: true,
      approvals: true,
      merges: true,
      pipelines: true,
      releases: resolvedKind === "git_hub",
      comments: true,
      checkout: resolvedKind !== "bitbucket",
    },
  );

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
      const next = await invoke<PullRequestDetail>(
        "cmd_github_pr_view",
        remoteName ? { repoPath, number, remoteName } : { repoPath, number },
      );
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `${prPrefix}${number}`, error);
    }
  }

  $effect(() => {
    void number;
    void remoteName;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: detail,
        forgeKind: resolvedKind,
        remoteName,
      });
      if (!result) return;
      reviewBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError = action.kind === "merge"
        ? failure("merge", `${prPrefix}${number}`, error)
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
      const result = await checkoutPullRequestInPlace(repoPath, number, remoteName);
      onCheckedOut(withVerdict(result.output || `Checked out ${prNoun.toLowerCase()} ${prPrefix}${number} in place.`, result.policy));
    } catch (error) {
      actionError = failure("check out", `${prPrefix}${number}`, error);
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
  const PR_FILES_PER_PAGE = 100;
  const MAX_GITHUB_PR_FILES = 3_000;

  let activeTab = $state<"overview" | "files">("overview");
  let prFiles = $state<UnifiedPatchFile[]>([]);
  let filesPage = $state(0);
  let hasMoreFiles = $state(false);
  let filesLoaded = $state(false);
  /** Non-GitHub forges return one bounded diff; these carry its truncation state. */
  let diffTruncated = $state(false);
  let diffTotalBytes = $state<number | undefined>(undefined);
  let diffLoading = $state(false);
  let loadingMoreFiles = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let reviewThreads = $state<PullRequestReviewThread[]>([]);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";
  let threadBusyId = $state<string | null>(null);
  let inlineReviewVerdict = $state<PrReviewVerdict>("comment");
  let inlineReviewSummary = $state("");
  let sendingComments = $state(false);
  let loadingFilePaths = $state<Set<string>>(new Set());
  let filePatchErrors = $state<Record<string, string>>({});
  let filePatchNotices = $state<Record<string, string>>({});

  function formatByteSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  const maxFilesNotice = $derived(
    resolvedKind === "git_hub" && detail && detail.changed_files > MAX_GITHUB_PR_FILES
      ? `GitHub's REST API lists at most ${MAX_GITHUB_PR_FILES.toLocaleString()} files per pull request (this PR has ${detail.changed_files.toLocaleString()} changed files).`
      : null,
  );

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function publishInlineReview() {
    if (!detail || !open || prComments.length === 0 || busy || locked) return;
    if (!detail.head_oid) return;
    // Inline review publishing goes through gh; other forges have no inline path yet.
    if (resolvedKind !== "git_hub") return;
    busy = true;
    actionError = null;
    try {
      const action = {
        kind: "review" as const,
        number,
        verdict: inlineReviewVerdict,
        body: inlineReviewSummary,
        head_oid: detail.head_oid,
        comments: reviewCommentsToInlinePayload(prComments),
      };
      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: detail,
        forgeKind: resolvedKind,
        remoteName,
      });
      if (!result) return;
      const publishedCount = prComments.length;
      reviewCommentsStore.clearScope(reviewScopeKey);
      inlineReviewSummary = "";
      onChanged(
        withVerdict(
          `Published review with ${publishedCount} inline comment${publishedCount === 1 ? "" : "s"}.`,
          result.policy,
        ),
      );
      await Promise.all([load(), loadReviewThreads(true)]);
    } catch (error) {
      actionError = failure("publish", "the review", error);
    } finally {
      busy = false;
    }
  }

  async function handleReplyThread(threadId: string, body: string) {
    if (threadBusyId || busy || locked) return;
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await runPrThreadAction(repoPath, { kind: "reply", thread_id: threadId, body });
      toastStore.success(withVerdict("Posted reply to review thread.", result.policy));
      await loadReviewThreads(true);
    } catch (error) {
      actionError = failure("reply to", "the review thread", error);
    } finally {
      threadBusyId = null;
    }
  }

  async function handleToggleThreadResolved(threadId: string, resolve: boolean) {
    if (threadBusyId || busy || locked) return;
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await runPrThreadAction(repoPath, {
        kind: resolve ? "resolve" : "unresolve",
        thread_id: threadId,
      });
      toastStore.success(
        withVerdict(resolve ? "Resolved review thread." : "Reopened review thread.", result.policy),
      );
      await loadReviewThreads(true);
    } catch (error) {
      actionError = failure(resolve ? "resolve" : "reopen", "the review thread", error);
    } finally {
      threadBusyId = null;
    }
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

  async function loadFilePatch(filePath: string) {
    if (loadingFilePaths.has(filePath)) return;
    const guard = diffGuard;
    const nextLoading = new Set(loadingFilePaths);
    nextLoading.add(filePath);
    loadingFilePaths = nextLoading;

    if (filePath in filePatchErrors) {
      const { [filePath]: _removed, ...rest } = filePatchErrors;
      filePatchErrors = rest;
    }

    try {
      const res = await invoke<PullRequestFilePatch>("cmd_github_pr_file_patch", {
        repoPath,
        number,
        filePath,
      });
      if (guard && !guard.isLive()) return;
      prFiles = prFiles.map((file) =>
        file.path === filePath
          ? applyPatchToUnifiedFile(file, res.patch, {
              truncated: res.truncated,
              totalBytes: res.total_bytes,
            })
          : file,
      );
      if (res.truncated) {
        filePatchNotices = {
          ...filePatchNotices,
          [filePath]: `This file's patch exceeded the 4 MB per-file safety limit (${formatByteSize(res.total_bytes)} read) and was truncated. Open the PR on GitHub or check it out locally to inspect the full file.`,
        };
      }
    } catch (error) {
      if (guard && !guard.isLive()) return;
      filePatchErrors = {
        ...filePatchErrors,
        [filePath]: failure("load", `patch for ${filePath}`, error),
      };
    } finally {
      const after = new Set(loadingFilePaths);
      after.delete(filePath);
      loadingFilePaths = after;
    }
  }

  let contextNotice = $state<string | null>(null);

  async function loadPrFileLines(filePath: string): Promise<readonly string[] | null> {
    const headOid = detail?.head_oid;
    if (!repoPath || !headOid) return null;
    contextNotice = null;
    try {
      const raw = await invoke<string>("cmd_get_file_content", {
        repoPath,
        filePath,
        commitId: headOid,
      });
      const split = raw.split(/\r?\n/);
      if (split.length > 0 && split[split.length - 1] === "") split.pop();
      return split;
    } catch (error) {
      contextNotice = failure("load context for", filePath, error);
      return null;
    }
  }

  async function loadDiff(force = false) {
    const key = `${repoPath}:${remoteName ?? ""}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && filesLoaded) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    contextNotice = null;
    try {
      // GitHub pages files through its REST API; other forges have no paginated
      // files endpoint, so they read the whole diff through the forge registry.
      const page =
        resolvedKind === "git_hub"
          ? await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
              repoPath,
              number,
              page: 1,
              perPage: PR_FILES_PER_PAGE,
            })
          : null;
      const fullDiff =
        page === null
          ? await invoke<PullRequestDiff>(
              "cmd_github_pr_diff",
              remoteName ? { repoPath, number, remoteName } : { repoPath, number },
            )
          : null;
      if (guard.isLive()) {
        if (page) {
          prFiles = page.files.map(unifiedPatchFileFromPrEntry);
          filesPage = page.page;
          hasMoreFiles = page.has_next_page;
          diffTruncated = false;
          diffTotalBytes = undefined;
        } else if (fullDiff) {
          prFiles = splitUnifiedPatch(fullDiff.patch);
          filesPage = 1;
          hasMoreFiles = false;
          diffTruncated = fullDiff.truncated;
          diffTotalBytes = fullDiff.total_bytes;
        }
        filesLoaded = true;
        filePatchErrors = {};
        filePatchNotices = {};
        loadingFilePaths = new Set();
        loadedDiffKey = key;
        // Pre-fetch patches for the first 2 auto-expanded files if GitHub omitted them.
        const initialCount = prFiles.length <= 6 ? prFiles.length : Math.min(2, prFiles.length);
        for (let i = 0; i < initialCount; i += 1) {
          const entry = prFiles[i];
          if (entry.patchLoaded === false) {
            void loadFilePatch(entry.path);
          }
        }
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `${prPrefix}${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function loadReviewThreads(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key) return;
    // Review threads are read through `gh api graphql`, so only GitHub remotes have them.
    if (resolvedKind !== "git_hub") return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestReviewThreads>("cmd_github_pr_review_threads", {
        repoPath,
        number,
      });
      if (guard.isLive()) {
        reviewThreads = next.threads;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} review threads`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function loadMoreFiles() {
    if (loadingMoreFiles || !hasMoreFiles) return;
    const guard = diffGuard;
    loadingMoreFiles = true;
    try {
      const nextPage = filesPage + 1;
      const page = await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
        repoPath,
        number,
        page: nextPage,
        perPage: PR_FILES_PER_PAGE,
      });
      if (guard && !guard.isLive()) return;
      const seen = new Set(prFiles.map((f) => f.path));
      const appended = page.files
        .filter((f) => !seen.has(f.filename))
        .map(unifiedPatchFileFromPrEntry);
      prFiles = [...prFiles, ...appended];
      filesPage = page.page;
      hasMoreFiles = page.has_next_page;
    } catch (error) {
      if (guard && !guard.isLive()) return;
      diffError = failure("load", `page ${filesPage + 1} of #${number} files`, error);
    } finally {
      if (!guard || guard.isLive()) loadingMoreFiles = false;
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") {
      void loadDiff();
      void loadReviewThreads();
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    threadsGuard?.cancel();
    activeTab = "overview";
    prFiles = [];
    filesPage = 0;
    hasMoreFiles = false;
    filesLoaded = false;
    diffTruncated = false;
    diffTotalBytes = undefined;
    diffLoading = false;
    loadingMoreFiles = false;
    diffError = null;
    loadingFilePaths = new Set();
    filePatchErrors = {};
    filePatchNotices = {};
    contextNotice = null;
    loadedDiffKey = "";
    reviewThreads = [];
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    inlineReviewSummary = "";
    inlineReviewVerdict = "comment";
    return () => {
      diffGuard?.cancel();
      threadsGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    const diffKey = `${repoPath}:${remoteName ?? ""}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== diffKey && !diffLoading && !diffError) {
      void loadDiff();
    }
    if (activeTab === "files" && detail && loadedThreadsKey !== "" && loadedThreadsKey !== key && !threadsLoading && !threadsError) {
      void loadReviewThreads();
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
      {#if caps.diffs}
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
      {/if}
    </div>
    {#if activeTab === "files"}
      {#if diffLoading && !filesLoaded}
        <Skeleton variant="text" count={4} />
      {:else if diffError && !filesLoaded}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{diffError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
        </div>
      {:else if filesLoaded}
        {#if diffError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{diffError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadMoreFiles()}>Try again</button>
          </div>
        {/if}
        {#if threadsError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="warn" role="status" data-testid="pr-review-threads-degraded">
            <span class="min-w-0 flex-1">{threadsError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadReviewThreads(true)}>Try again</button>
          </div>
        {/if}
        {#if prComments.length > 0}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 text-micro" data-testid="pr-review-comments-bar">
            <div class="flex flex-wrap items-center gap-2 flex-1 min-w-0">
              <span class="gp-chip shrink-0" data-tone="accent" data-testid="pr-review-comments-count">
                {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
              </span>
              <input
                type="text"
                class="gp-field flex-1 min-w-[180px] max-w-md text-xs"
                placeholder="Review summary…"
                aria-label="Review summary for #{number}"
                bind:value={inlineReviewSummary}
                disabled={busy || locked}
                data-testid="pr-inline-review-summary"
              />
              <select
                class="gp-select text-xs shrink-0"
                aria-label="Review verdict"
                bind:value={inlineReviewVerdict}
                disabled={busy || locked}
                data-testid="pr-inline-review-verdict"
              >
                <option value="comment">Comment</option>
                <option value="approve">Approve</option>
                <option value="request_changes">Request changes</option>
              </select>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="primary"
                data-size="sm"
                disabled={busy || locked || !open || !detail.head_oid || resolvedKind !== "git_hub"}
                title={resolvedKind === "git_hub" ? undefined : `Inline reviews are not yet supported on ${forgeName}`}
                data-testid="pr-publish-review-github"
                onclick={() => void publishInlineReview()}
              >
                Publish to GitHub
              </button>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                class="gp-btn"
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
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
              >
                Clear
              </button>
            </div>
          </div>
        {/if}
        {#if contextNotice}
          <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="pr-context-notice">
            <span class="min-w-0 flex-1">{contextNotice}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" data-variant="ghost" onclick={() => (contextNotice = null)}>
              Dismiss
            </button>
          </div>
        {/if}
        <UnifiedPatchView
          files={prFiles}
          totalFileCount={detail.changed_files}
          hasMoreFiles={hasMoreFiles}
          loadingMoreFiles={loadingMoreFiles}
          onLoadMoreFiles={() => void loadMoreFiles()}
          onLoadFilePatch={loadFilePatch}
          loadingFilePaths={loadingFilePaths}
          filePatchErrors={filePatchErrors}
          filePatchNotices={filePatchNotices}
          maxFilesNotice={maxFilesNotice}
          truncated={diffTruncated}
          totalBytes={diffTotalBytes}
          emptyMessage="No textual file changes in this pull request."
          comments={prComments}
          reviewThreads={reviewThreads}
          threadBusyId={threadBusyId}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
          onReplyThread={handleReplyThread}
          onToggleThreadResolved={handleToggleThreadResolved}
          loadFileLines={loadPrFileLines}
        />
      {/if}
    {:else}
      {#if detail.body.trim()}
      <div class="max-h-48 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{detail.body}</div>
      {#if detail.body_truncated}
        <div class="text-meta text-warn">The description is longer than shown here; open it on {forgeName} for the rest.</div>
      {/if}
    {:else}
      <div class="text-textMuted italic">No description.</div>
    {/if}

    {#if caps.checkout || resolvedKind === "git_hub"}
      <div class="flex flex-wrap gap-1.5">
        {#if resolvedKind === "git_hub"}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            onclick={() => void openInWorktree()}
          >Open in new worktree</button>
        {/if}
        {#if caps.checkout}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            onclick={() => void checkoutInPlace()}
          >Checkout in place</button>
        {/if}
      </div>
    {/if}

    {#if open}
      {#if caps.approvals || caps.comments}
        <div class="space-y-1.5">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Review comment (required to comment or request changes)"
            aria-label="Review comment for {prPrefix}{number}"
            bind:value={reviewBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex flex-wrap gap-1.5">
            {#if caps.approvals}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
            {/if}
            {#if caps.comments}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("comment")}>Comment…</button>
            {/if}
            {#if caps.approvals}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("request_changes")}>Request changes…</button>
            {/if}
          </div>
        </div>
      {/if}
      {#if caps.merges}
        <div class="flex flex-wrap items-center gap-2 pt-3">
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            Merge as
            <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for {prPrefix}{number}">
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
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
