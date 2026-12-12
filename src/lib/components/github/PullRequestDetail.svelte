<script lang="ts">
  /**
   * One pull request, read with `gh pr view`, and the things a reader does
   * to it from here: open it in a new worktree, check it out in place,
   * inspect conversation timeline & inline review threads, inspect CI check
   * logs, browse paginated virtualized file diffs, review inline, or merge.
   *
   * Published actions go through `confirmAndRunPrAction`, which names what
   * will be published before sending it. A merge or inline review is pinned to
   * the head commit this view loaded (`--match-head-commit` / `commit_id`), so
   * a push made after the reader looked makes gh refuse instead of acting on
   * stale lines.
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
    toInlineReviewComments,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestCheck,
    PullRequestDetail,
    PullRequestFilePatch,
    PullRequestFilesPage,
    PullRequestThreads,
    PullRequestTimelinePage,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import {
    applyPatchToUnifiedFile,
    unifiedPatchFileFromPrEntry,
    type UnifiedPatchFile,
  } from "../../diff/unifiedPatch";
  import {
    mergeTimelinePages,
    prTimelineCache,
    prTimelineCacheKey,
    type TimelineFilter,
  } from "../../github/runInspector";
  import PullRequestChecksTab from "./PullRequestChecksTab.svelte";
  import PullRequestDiscussionTab from "./PullRequestDiscussionTab.svelte";
  import PullRequestFilesTab from "./PullRequestFilesTab.svelte";
  import PullRequestOverviewTab from "./PullRequestOverviewTab.svelte";
  import RunInspectorDrawer from "./RunInspectorDrawer.svelte";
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
  const PR_FILES_PER_PAGE = 100;
  const MAX_GITHUB_PR_FILES = 3_000;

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
    onChanged: (message: string) => void;
    onCheckedOut: (message: string) => void;
    onWorktreeOpened?: (message: string) => void;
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

  function formatByteSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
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

  let activeTab = $state<"overview" | "discussion" | "checks" | "files">("overview");

  // Paginated PR files state
  let prFiles = $state<UnifiedPatchFile[]>([]);
  let filesPage = $state(0);
  let hasMoreFiles = $state(false);
  let filesLoaded = $state(false);
  let diffLoading = $state(false);
  let loadingMoreFiles = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);
  let loadingFilePaths = $state<Set<string>>(new Set());
  let filePatchErrors = $state<Record<string, string>>({});
  let filePatchNotices = $state<Record<string, string>>({});

  // Conversation timeline + inline threads state
  let timeline = $state<PullRequestTimelinePage | null>(null);
  let timelineLoading = $state(false);
  let timelineLoadingMore = $state(false);
  let timelineError = $state<string | null>(null);
  let timelineFilter = $state<TimelineFilter>("all");
  let timelineGuard: AsyncGuard | null = null;
  let loadedTimelineKey = "";

  let threads = $state<PullRequestThreads | null>(null);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";

  // CI check run inspector drawer state
  let inspectedCheck = $state<PullRequestCheck | null>(null);

  // Inline review publishing state
  let publishOpen = $state(false);
  let inlineVerdict = $state<PrReviewVerdict>("comment");
  let inlineSummary = $state("");

  const maxFilesNotice = $derived(
    detail && detail.changed_files > MAX_GITHUB_PR_FILES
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

  async function publishInlineReview() {
    if (!detail || busy || locked || prComments.length === 0) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "submit_review",
          input: {
            number,
            verdict: inlineVerdict,
            body: inlineSummary,
            head_oid: detail.head_oid,
            comments: toInlineReviewComments(prComments),
          },
        },
        slug,
        { pr: detail },
      );
      if (!result) return;
      reviewCommentsStore.clearScope(reviewScopeKey);
      inlineSummary = "";
      publishOpen = false;
      onChanged(
        `${result.output || "Review published."}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
      await load();
      void loadTimeline({ force: true });
      void loadThreads(true);
    } catch (error) {
      actionError = failure("publish", "the inline review", error);
    } finally {
      busy = false;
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

  async function loadDiff(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && filesLoaded) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const page = await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
        repoPath,
        number,
        page: 1,
        perPage: PR_FILES_PER_PAGE,
      });
      if (guard.isLive()) {
        prFiles = page.files.map(unifiedPatchFileFromPrEntry);
        filesPage = page.page;
        hasMoreFiles = page.has_next_page;
        filesLoaded = true;
        loadedDiffKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
        loadingFilePaths = new Set();
        filePatchErrors = {};
        filePatchNotices = {};
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function loadMoreFiles() {
    if (!hasMoreFiles || loadingMoreFiles || diffLoading) return;
    const guard = diffGuard;
    loadingMoreFiles = true;
    try {
      const nextPageNum = filesPage + 1;
      const page = await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
        repoPath,
        number,
        page: nextPageNum,
        perPage: PR_FILES_PER_PAGE,
      });
      if (guard && !guard.isLive()) return;
      const seen = new Set(prFiles.map((f) => f.path));
      const appended = page.files
        .map(unifiedPatchFileFromPrEntry)
        .filter((f) => !seen.has(f.path));
      prFiles = [...prFiles, ...appended];
      filesPage = page.page;
      hasMoreFiles = page.has_next_page;
    } catch (error) {
      if (guard && !guard.isLive()) return;
      diffError = failure("load", `more files for #${number}`, error);
    } finally {
      if (!guard || guard.isLive()) loadingMoreFiles = false;
    }
  }

  async function loadTimeline(options: { force?: boolean; append?: boolean } = {}) {
    const { force = false, append = false } = options;
    const headOid = detail?.head_oid ?? "";
    const key = prTimelineCacheKey(repoPath, number, headOid);
    if (!append) {
      if (!force) {
        const cached = prTimelineCache.get(key);
        if (cached) {
          timeline = cached;
          loadedTimelineKey = key;
          timelineError = null;
          return;
        }
      } else {
        prTimelineCache.delete(key);
      }
    }
    const cursor = append ? timeline?.end_cursor ?? null : null;
    if (append && !cursor) return;

    timelineGuard?.cancel();
    const guard = createAsyncGuard();
    timelineGuard = guard;
    if (append) {
      timelineLoadingMore = true;
    } else {
      timelineLoading = true;
    }
    timelineError = null;
    try {
      const next = await invoke<PullRequestTimelinePage>("cmd_github_pr_timeline", {
        repoPath,
        number,
        cursor,
        perPage: 30,
      });
      if (guard.isLive()) {
        const merged = append && timeline ? mergeTimelinePages(timeline, next) : next;
        timeline = merged;
        loadedTimelineKey = key;
        prTimelineCache.set(key, merged);
      }
    } catch (error) {
      if (guard.isLive()) timelineError = failure("load", `#${number} timeline`, error);
    } finally {
      if (guard.isLive()) {
        timelineLoading = false;
        timelineLoadingMore = false;
      }
    }
  }

  async function loadThreads(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key && threads !== null) return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestThreads>("cmd_github_pr_threads", { repoPath, number });
      if (guard.isLive()) {
        threads = next;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} discussion`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  function selectTab(tab: "overview" | "discussion" | "checks" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
    if (tab === "discussion") {
      void loadTimeline();
      void loadThreads();
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    threadsGuard?.cancel();
    timelineGuard?.cancel();
    activeTab = "overview";
    prFiles = [];
    filesPage = 0;
    hasMoreFiles = false;
    filesLoaded = false;
    diffLoading = false;
    loadingMoreFiles = false;
    diffError = null;
    loadedDiffKey = "";
    loadingFilePaths = new Set();
    filePatchErrors = {};
    filePatchNotices = {};
    threads = null;
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    timeline = null;
    timelineLoading = false;
    timelineLoadingMore = false;
    timelineError = null;
    loadedTimelineKey = "";
    inspectedCheck = null;
    publishOpen = false;
    inlineSummary = "";
    return () => {
      diffGuard?.cancel();
      threadsGuard?.cancel();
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
        aria-selected={activeTab === "discussion"}
        data-active={activeTab === "discussion" ? "true" : "false"}
        data-testid="pr-tab-timeline"
        onclick={() => selectTab("discussion")}
      >
        {#if macos && activeTab === "discussion"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Conversation</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "checks"}
        data-active={activeTab === "checks" ? "true" : "false"}
        data-testid="pr-tab-checks"
        onclick={() => selectTab("checks")}
      >
        {#if macos && activeTab === "checks"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Checks ({(detail.checks ?? []).length})</span>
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
    {#if activeTab === "discussion"}
      <PullRequestDiscussionTab
        {timeline}
        {timelineLoading}
        {timelineLoadingMore}
        {timelineError}
        bind:timelineFilter
        {threads}
        {threadsLoading}
        {threadsError}
        onRefresh={() => {
          void loadTimeline({ force: true });
          void loadThreads(true);
        }}
        onLoadMoreTimeline={() => void loadTimeline({ append: true })}
        onRetryThreads={() => void loadThreads(true)}
      />
    {:else if activeTab === "checks"}
      <PullRequestChecksTab
        checks={detail.checks ?? []}
        onInspectCheck={(check) => (inspectedCheck = check)}
      />
    {:else if activeTab === "files"}
      <PullRequestFilesTab
        {prFiles}
        {filesLoaded}
        {hasMoreFiles}
        {diffLoading}
        {loadingMoreFiles}
        {diffError}
        {maxFilesNotice}
        {loadingFilePaths}
        {filePatchErrors}
        {filePatchNotices}
        {prComments}
        {sendingComments}
        {open}
        {busy}
        {locked}
        bind:publishOpen
        bind:inlineVerdict
        bind:inlineSummary
        onRetry={() => void loadDiff(true)}
        onLoadMoreFiles={() => void loadMoreFiles()}
        onLoadFilePatch={(filePath) => void loadFilePatch(filePath)}
        onAddComment={addPrComment}
        onRemoveComment={removePrComment}
        onSendCommentsToAgent={(target) => void sendPrCommentsToAgent(target)}
        onClearComments={() => reviewCommentsStore.clearScope(reviewScopeKey)}
        onPublishInlineReview={() => void publishInlineReview()}
      />
    {:else}
      <PullRequestOverviewTab
        {detail}
        {number}
        {open}
        {busy}
        {locked}
        bind:reviewBody
        bind:mergeMethod
        bind:deleteBranch
        onOpenInWorktree={() => void openInWorktree()}
        onCheckoutInPlace={() => void checkoutInPlace()}
        onReview={review}
        onMerge={merge}
      />
    {/if}
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
  <RunInspectorDrawer
    open={inspectedCheck !== null && inspectedCheck.run_id !== null}
    {repoPath}
    runId={inspectedCheck?.run_id ?? null}
    initialJobId={inspectedCheck?.job_id ?? null}
    title={inspectedCheck?.name ?? ""}
    subtitle={inspectedCheck ? [inspectedCheck.workflow_name, `#${number}`].filter(Boolean).join(" · ") : ""}
    runUrl={inspectedCheck?.url ?? ""}
    cacheKey={detail?.head_oid ?? ""}
    onClose={() => (inspectedCheck = null)}
  />
</div>
