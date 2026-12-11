<script lang="ts">
  /**
   * Full-pane three-region pull request review workspace:
   * - Left rail: complete GraphQL changed-files manifest + individual CI checks
   * - Center canvas: paginated per-file diff viewer backed by `prDiffCache` and
   *   `UnifiedPatchView.svelte` with anchored GitHub review threads and local drafts
   * - Collapsible right drawer: conversation, filterable review threads,
   *   pending inline review submission (pinned to `head_oid`), and merge controls
   */
  import { untrack } from "svelte";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";
  import {
    ArrowLeft,
    CheckCircle2,
    ChevronLeft,
    ChevronRight,
    CircleDot,
    Clock,
    ExternalLink,
    FileCode2,
    FolderGit2,
    GitBranch,
    GitPullRequest,
    LoaderCircle,
    MessageSquare,
    PanelRightClose,
    PanelRightOpen,
    RefreshCw,
    Search,
    Send,
    ShieldCheck,
    Sparkles,
    Terminal,
    Trash2,
    XCircle,
  } from "@lucide/svelte";
  import Checkbox from "../Checkbox.svelte";
  import Skeleton from "../Skeleton.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { shortHash } from "../../format";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { toastStore } from "../../stores/toastStore";
  import { verdictLabel } from "../../stores/harnessStore";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import {
    checkoutPullRequestInPlace,
    confirmAndReplyPrThread,
    confirmAndResolvePrThread,
    confirmAndRunPrAction,
    confirmAndSubmitPrReview,
    describePrWorktree,
    loadPrWorkspace,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import { prDiffCache, type PrDiffCacheKey } from "../../github/prDiffCache";
  import type {
    PrCheckContext,
    PrFileEntry,
    PrMergeMethod,
    PrReviewThread,
    PrReviewVerdict,
    PullRequestFileDiff,
    PullRequestWorkspaceData,
  } from "../../github/types";
  import {
    dispatchPrThreadsToAgent,
    dispatchReviewCommentsToAgent,
    prReviewSessionStore,
    reviewCommentsStore,
    toInlineReviewComments,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    initialData = null,
    initialFileDiffs = null,
    onClose,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** Optional pre-seeded workspace data (used by tests and browser harnesses). */
    initialData?: PullRequestWorkspaceData | null;
    /** Optional pre-seeded per-file diffs keyed by path (used by tests and harnesses). */
    initialFileDiffs?: Readonly<Record<string, PullRequestFileDiff>> | null;
    onClose: () => void;
    onChanged: (message: string) => void;
    onCheckedOut: (message: string) => void;
    onWorktreeOpened?: (message: string) => void;
  } = $props();

  let workspace = $state<PullRequestWorkspaceData | null>(untrack(() => initialData));
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let threadBusyId = $state<string | null>(null);
  let sendingToAgent = $state(false);

  let selectedFilePath = $state<string | null>(untrack(() => initialData?.files[0]?.path ?? null));
  let diffViewMode = $state<"single" | "multi">("single");
  let activeFileDiff = $state<PullRequestFileDiff | null>(
    untrack(() =>
      initialData?.files[0]?.path ? (initialFileDiffs?.[initialData.files[0].path] ?? null) : null,
    ),
  );
  let activeFileFromCache = $state(false);
  let loadedFileDiffs = $state<Record<string, PullRequestFileDiff>>(
    untrack(() => (initialFileDiffs ? { ...initialFileDiffs } : {})),
  );
  let fileDiffLoading = $state(false);
  let fileDiffError = $state<string | null>(null);

  let fileSearch = $state("");
  let drawerOpen = $state(true);
  let drawerTab = $state<"threads" | "review">("threads");
  let threadFilter = $state<"all" | "unresolved" | "resolved">("all");

  let reviewVerdict = $state<PrReviewVerdict>("comment");
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);

  let workspaceGuard: AsyncGuard | null = null;
  let fileDiffGuard: AsyncGuard | null = null;

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${workspace?.head_oid ?? ""}`);
  const draftComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const sessionState = $derived($prReviewSessionStore[reviewScopeKey]);
  const syncedThreads = $derived<readonly PrReviewThread[]>(
    sessionState?.threads ?? workspace?.threads ?? [],
  );
  const replyDrafts = $derived<Readonly<Record<string, string>>>(
    sessionState?.replyDrafts ?? {},
  );

  const open = $derived(workspace?.state === "OPEN");

  const filteredFiles = $derived.by(() => {
    const files = workspace?.files ?? [];
    const q = fileSearch.trim().toLowerCase();
    if (!q) return files;
    return files.filter(
      (f) =>
        f.path.toLowerCase().includes(q) ||
        (f.previous_path?.toLowerCase().includes(q) ?? false),
    );
  });

  const selectedFileIndex = $derived.by(() => {
    const files = workspace?.files ?? [];
    if (!selectedFilePath) return -1;
    return files.findIndex((f) => f.path === selectedFilePath);
  });

  const activeFileEntry = $derived<PrFileEntry | null>(
    selectedFileIndex >= 0 && workspace ? workspace.files[selectedFileIndex] : null,
  );

  const filteredThreads = $derived.by(() => {
    switch (threadFilter) {
      case "unresolved":
        return syncedThreads.filter((t) => !t.is_resolved);
      case "resolved":
        return syncedThreads.filter((t) => t.is_resolved);
      default:
        return syncedThreads;
    }
  });

  const unresolvedThreadCount = $derived(syncedThreads.filter((t) => !t.is_resolved).length);

  const checkSummary = $derived.by(() => {
    const checks = workspace?.checks ?? [];
    let failed = 0;
    let pending = 0;
    let passed = 0;
    for (const c of checks) {
      const k = classifyCheck(c);
      if (k === "failed") failed += 1;
      else if (k === "pending") pending += 1;
      else passed += 1;
    }
    return { total: checks.length, failed, pending, passed };
  });

  const multiFileCombinedPatch = $derived.by(() => {
    const files = workspace?.files ?? [];
    const patches: string[] = [];
    for (const f of files) {
      const d = loadedFileDiffs[f.path];
      if (d?.patch) patches.push(d.patch);
    }
    return patches.join("\n");
  });

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function classifyCheck(check: PrCheckContext): "passed" | "failed" | "pending" | "neutral" {
    const token = (check.conclusion || check.state || check.status || "").toUpperCase();
    if (
      token === "FAILURE" ||
      token === "ERROR" ||
      token === "TIMED_OUT" ||
      token === "STARTUP_FAILURE" ||
      token === "ACTION_REQUIRED" ||
      token === "CANCELLED"
    ) {
      return "failed";
    }
    if (
      token === "PENDING" ||
      token === "IN_PROGRESS" ||
      token === "QUEUED" ||
      token === "EXPECTED" ||
      token === "WAITING"
    ) {
      return "pending";
    }
    if (token === "SUCCESS" || token === "COMPLETED") {
      return "passed";
    }
    return "neutral";
  }

  function fileStatusTone(status: string): string {
    switch (status) {
      case "added":
        return "ok";
      case "deleted":
        return "danger";
      case "renamed":
        return "accent";
      default:
        return "neutral";
    }
  }

  function fileUnresolvedThreadCount(path: string): number {
    return syncedThreads.filter((t) => t.path === path && !t.is_resolved).length;
  }

  function fileDraftCount(path: string): number {
    return draftComments.filter((c) => c.filePath === path).length;
  }

  function cacheKeyFor(path: string): PrDiffCacheKey {
    return {
      repoPath,
      number,
      headOid: workspace?.head_oid ?? "",
      filePath: path,
    };
  }

  async function selectFile(path: string, force = false) {
    selectedFilePath = path;
    fileDiffError = null;
    if (!workspace) return;

    const key = cacheKeyFor(path);
    if (!force) {
      const seeded = initialFileDiffs?.[path];
      if (seeded) {
        prDiffCache.set(key, seeded);
      }
      const cached = prDiffCache.get(key);
      if (cached) {
        activeFileDiff = cached;
        activeFileFromCache = true;
        loadedFileDiffs = { ...loadedFileDiffs, [path]: cached };
        fileDiffLoading = false;
        return;
      }
    }

    fileDiffGuard?.cancel();
    const guard = createAsyncGuard();
    fileDiffGuard = guard;
    fileDiffLoading = true;
    activeFileFromCache = false;
    const idx = workspace.files.findIndex((f) => f.path === path);
    const pageHint = idx >= 0 ? Math.floor(idx / 100) + 1 : 1;

    try {
      const diff = await prDiffCache.load(key, pageHint);
      if (!guard.isLive()) return;
      activeFileDiff = diff;
      loadedFileDiffs = { ...loadedFileDiffs, [path]: diff };
    } catch (error) {
      if (!guard.isLive()) return;
      activeFileDiff = null;
      fileDiffError = failure("load diff for", path, error);
    } finally {
      if (guard.isLive()) fileDiffLoading = false;
    }
  }

  function stepFile(delta: -1 | 1) {
    const files = workspace?.files ?? [];
    if (files.length === 0) return;
    const nextIdx = Math.max(0, Math.min(files.length - 1, selectedFileIndex + delta));
    const target = files[nextIdx];
    if (target) void selectFile(target.path);
  }

  async function loadWorkspaceData(force = false) {
    if (initialData && !force) {
      workspace = initialData;
      prReviewSessionStore.syncThreads(
        `pr:${repoPath}:${number}:${initialData.head_oid}`,
        initialData.threads,
      );
      if (initialFileDiffs) {
        const nextLoaded: Record<string, PullRequestFileDiff> = {};
        for (const [p, d] of Object.entries(initialFileDiffs)) {
          prDiffCache.set({ repoPath, number, headOid: initialData.head_oid, filePath: p }, d);
          nextLoaded[p] = d;
        }
        loadedFileDiffs = nextLoaded;
      }
      const firstPath = selectedFilePath && initialData.files.some((f) => f.path === selectedFilePath)
        ? selectedFilePath
        : initialData.files[0]?.path ?? null;
      if (firstPath) {
        void selectFile(firstPath);
      }
      return;
    }

    workspaceGuard?.cancel();
    const guard = createAsyncGuard();
    workspaceGuard = guard;
    loading = true;
    loadError = null;
    if (force) {
      prDiffCache.invalidatePr(repoPath, number);
    }
    try {
      const next = await loadPrWorkspace(repoPath, number);
      if (!guard.isLive()) return;
      workspace = next;
      prReviewSessionStore.syncThreads(`pr:${repoPath}:${number}:${next.head_oid}`, next.threads);
      const firstPath =
        selectedFilePath && next.files.some((f) => f.path === selectedFilePath)
          ? selectedFilePath
          : next.files[0]?.path ?? null;
      if (firstPath) {
        void selectFile(firstPath);
      } else {
        selectedFilePath = null;
        activeFileDiff = null;
      }
    } catch (error) {
      if (!guard.isLive()) return;
      loadError = failure("load review workspace for", `#${number}`, error);
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    untrack(() => {
      void loadWorkspaceData(false);
    });
    return () => {
      workspaceGuard?.cancel();
      fileDiffGuard?.cancel();
    };
  });

  function addDraftComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removeDraftComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function handleSubmitReview() {
    if (!workspace || busy) return;
    const inlineComments = toInlineReviewComments(draftComments);
    if (reviewVerdict !== "approve" && !reviewBody.trim() && inlineComments.length === 0) {
      actionError = "Add a review summary or at least one inline comment before submitting.";
      return;
    }
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndSubmitPrReview(
        repoPath,
        {
          number,
          pull_request_id: workspace.id,
          head_oid: workspace.head_oid,
          verdict: reviewVerdict,
          body: reviewBody,
          comments: inlineComments,
        },
        slug,
        workspace.title,
      );
      if (!result) return;
      reviewBody = "";
      reviewCommentsStore.clearScope(reviewScopeKey);
      const msg = withVerdict(
        `Submitted ${reviewVerdict.replace("_", " ")} review on #${number} (${inlineComments.length} inline comment${inlineComments.length === 1 ? "" : "s"}).`,
        result.policy,
      );
      toastStore.success(msg);
      onChanged(msg);
      await loadWorkspaceData(true);
    } catch (error) {
      actionError = failure("submit review on", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function handleReplyThread(threadId: string, body: string) {
    if (!workspace || threadBusyId) return;
    const thread = syncedThreads.find((t) => t.id === threadId);
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await confirmAndReplyPrThread(
        repoPath,
        number,
        threadId,
        thread?.path ?? "",
        body,
        slug,
      );
      if (!result) return;
      prReviewSessionStore.applyThreadReply(reviewScopeKey, threadId, result.output);
      toastStore.success(withVerdict(`Posted reply on #${number}.`, result.policy));
    } catch (error) {
      actionError = failure("reply to thread on", `#${number}`, error);
    } finally {
      threadBusyId = null;
    }
  }

  async function handleToggleResolveThread(threadId: string, resolve: boolean) {
    if (!workspace || threadBusyId) return;
    const thread = syncedThreads.find((t) => t.id === threadId);
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await confirmAndResolvePrThread(
        repoPath,
        number,
        threadId,
        thread?.path ?? "",
        resolve,
        slug,
      );
      if (!result) return;
      prReviewSessionStore.applyThreadResolution(
        reviewScopeKey,
        threadId,
        result.output.is_resolved,
      );
      toastStore.success(
        withVerdict(
          result.output.is_resolved ? `Resolved thread on #${number}.` : `Reopened thread on #${number}.`,
          result.policy,
        ),
      );
    } catch (error) {
      actionError = failure(resolve ? "resolve thread on" : "reopen thread on", `#${number}`, error);
    } finally {
      threadBusyId = null;
    }
  }

  async function handleSendDraftsToAgent(target: "terminal" | "mavi") {
    if (draftComments.length === 0 || sendingToAgent) return;
    sendingToAgent = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        draftComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${draftComments.length} draft comment${draftComments.length === 1 ? "" : "s"}.`
            : `Sent ${draftComments.length} draft comment${draftComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingToAgent = false;
    }
  }

  async function handleSendThreadsToAgent(
    threadsToSend: readonly PrReviewThread[],
    target: "terminal" | "mavi",
  ) {
    if (threadsToSend.length === 0 || sendingToAgent) return;
    sendingToAgent = true;
    try {
      const res = await dispatchPrThreadsToAgent(
        threadsToSend,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${threadsToSend.length} review thread${threadsToSend.length === 1 ? "" : "s"}.`
            : `Sent ${threadsToSend.length} review thread${threadsToSend.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingToAgent = false;
    }
  }

  async function handleOpenWorktree() {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await openPullRequestWorktree(repoPath, number);
      (onWorktreeOpened ?? onChanged)(
        withVerdict(describePrWorktree(result.output), result.policy),
      );
    } catch (error) {
      actionError = failure("open", `#${number} in a worktree`, error);
    } finally {
      busy = false;
    }
  }

  async function handleCheckoutInPlace() {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number);
      onCheckedOut(
        withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy),
      );
    } catch (error) {
      actionError = failure("check out", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function handleMerge() {
    if (!workspace || busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "merge",
          number,
          method: mergeMethod,
          delete_branch: deleteBranch,
          head_oid: workspace.head_oid,
        },
        slug,
        { pr: workspace },
      );
      if (!result) return;
      onChanged(
        `${result.output || `Merged #${number}.`}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
      await loadWorkspaceData(true);
    } catch (error) {
      actionError = failure("merge", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  function openExternal(url: string) {
    if (!url) return;
    void openExternalUrl(url);
  }
</script>

<div
  class="flex-1 flex flex-col bg-background h-full min-h-0 text-xs font-sans"
  data-testid="pr-review-workspace"
  data-pr-workspace={number}
>
  <!-- Top workspace header -->
  <header class="shrink-0 flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 bg-surface">
    <div class="flex items-center gap-2.5 min-w-0 flex-1">
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        data-testid="pr-workspace-back"
        onclick={onClose}
      >
        <span class="inline-flex items-center gap-1">
          <ArrowLeft size={13} />
          Remote
        </span>
      </button>
      <GitPullRequest size={15} class="text-accent shrink-0" />
      <div class="min-w-0 flex-1">
        <div class="flex items-center gap-2 flex-wrap">
          <h2 class="text-xs font-medium text-textPrimary truncate">
            #{number} {workspace?.title ?? "Loading pull request…"}
          </h2>
          {#if workspace?.is_draft}
            <span class="gp-chip" data-tone="neutral">draft</span>
          {/if}
          {#if workspace && !open}
            <span class="gp-chip" data-tone="neutral">{workspace.state.toLowerCase()}</span>
          {/if}
          {#if workspace?.review_decision}
            <span
              class="gp-chip"
              data-tone={workspace.review_decision === "APPROVED"
                ? "ok"
                : workspace.review_decision === "CHANGES_REQUESTED"
                  ? "danger"
                  : "warn"}
            >
              {workspace.review_decision.toLowerCase().replaceAll("_", " ")}
            </span>
          {/if}
        </div>
        {#if workspace}
          <div class="mt-0.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-micro text-textMuted font-mono">
            <span>by @{workspace.author || "unknown"}</span>
            <span>{workspace.head_ref} → {workspace.base_ref} @ {shortHash(workspace.head_oid)}</span>
            <span>
              <span class="text-ok">+{workspace.additions}</span>
              <span class="text-danger ml-1">−{workspace.deletions}</span>
              <span class="ml-1">in {workspace.changed_files} files</span>
            </span>
            <span>{unresolvedThreadCount} unresolved thread{unresolvedThreadCount === 1 ? "" : "s"}</span>
          </div>
        {/if}
      </div>
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy}
        onclick={() => void handleOpenWorktree()}
        title="Open pull request in a new worktree"
      >
        <span class="inline-flex items-center gap-1">
          <FolderGit2 size={12} />
          Worktree
        </span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy}
        onclick={() => void handleCheckoutInPlace()}
        title="Checkout pull request in place"
      >
        <span class="inline-flex items-center gap-1">
          <GitBranch size={12} />
          Checkout
        </span>
      </button>
      {#if workspace?.url}
        <button
          type="button"
          class="gp-icon-btn"
          title="Open on GitHub"
          aria-label={`Open PR #${number} on GitHub`}
          onclick={() => workspace && openExternal(workspace.url)}
        >
          <ExternalLink size={14} />
        </button>
      {/if}
      <button
        type="button"
        class="gp-icon-btn"
        disabled={loading}
        title="Refresh pull request workspace"
        aria-label="Refresh pull request workspace"
        onclick={() => void loadWorkspaceData(true)}
      >
        <RefreshCw size={14} class={loading ? "animate-spin" : ""} />
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        title={drawerOpen ? "Hide review drawer" : "Show review drawer"}
        aria-label={drawerOpen ? "Hide review drawer" : "Show review drawer"}
        data-testid="pr-workspace-toggle-drawer"
        onclick={() => (drawerOpen = !drawerOpen)}
      >
        {#if drawerOpen}
          <PanelRightClose size={14} />
        {:else}
          <PanelRightOpen size={14} />
        {/if}
      </button>
    </div>
  </header>

  {#if actionError}
    <div class="mx-4 mt-2 gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{actionError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => (actionError = null)}>Dismiss</button>
    </div>
  {/if}

  {#if loadError}
    <div class="p-4">
      <div class="gp-notice" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1">{loadError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadWorkspaceData(true)}>
          Try again
        </button>
      </div>
    </div>
  {:else if !workspace}
    <div class="p-4 space-y-3">
      <Skeleton variant="text" count={4} />
    </div>
  {:else}
    <!-- Three-region split workspace -->
    <div class="flex-1 flex gap-2 p-2 min-h-0 overflow-hidden">
      <!-- Left rail: changed files + CI checks -->
      <aside
        class="w-72 shrink-0 rounded-xl border border-edge bg-surface/40 flex flex-col gap-2 min-h-0 overflow-hidden"
        aria-label="Changed files and CI checks"
        data-testid="pr-workspace-left-rail"
      >
        <!-- Changed files section -->
        <div class="flex-1 flex flex-col min-h-0">
          <div class="px-3 pt-2.5 pb-1.5 flex items-center justify-between gap-2">
            <span class="gp-label">Files ({workspace.files.length})</span>
            {#if workspace.files_truncated}
              <span class="gp-chip" data-tone="warn" title="GitHub pagination cap reached">capped</span>
            {/if}
          </div>
          <div class="px-2.5 pb-2">
            <label class="relative block">
              <Search size={12} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
              <input
                type="search"
                class="gp-field w-full pl-7!"
                data-size="sm"
                placeholder="Filter files…"
                aria-label="Filter pull request files"
                bind:value={fileSearch}
              />
            </label>
          </div>
          <div class="flex-1 overflow-y-auto p-1.5 space-y-0.5" data-testid="pr-workspace-file-list">
            {#each filteredFiles as file (file.path)}
              {@const active = selectedFilePath === file.path}
              {@const tCount = fileUnresolvedThreadCount(file.path)}
              {@const dCount = fileDraftCount(file.path)}
              {@const cached = Boolean(loadedFileDiffs[file.path])}
              <button
                type="button"
                class="w-full text-left px-2 py-1.5 rounded-lg border transition-colors {active
                  ? 'border-accent/35 bg-accent/10 text-textPrimary'
                  : 'border-transparent hover:bg-surfaceHover/60 text-textMuted'}"
                data-testid="pr-workspace-file-item"
                data-file-path={file.path}
                onclick={() => void selectFile(file.path)}
              >
                <div class="flex items-center justify-between gap-1.5">
                  <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro">
                    <FileCode2 size={12} class="shrink-0 opacity-75" />
                    <span class="truncate" title={file.path}>{file.path}</span>
                  </span>
                  <span class="gp-chip shrink-0" data-tone={fileStatusTone(file.status)}>
                    {file.status.slice(0, 1).toUpperCase()}
                  </span>
                </div>
                <div class="mt-0.5 flex items-center justify-between gap-2 font-mono text-micro text-textMuted">
                  <span>
                    <span class="text-ok">+{file.additions}</span>
                    <span class="text-danger ml-1">−{file.deletions}</span>
                  </span>
                  <span class="flex items-center gap-1">
                    {#if tCount > 0}
                      <span class="gp-chip" data-tone="warn" title={`${tCount} unresolved thread(s)`}>
                        {tCount}t
                      </span>
                    {/if}
                    {#if dCount > 0}
                      <span class="gp-chip" data-tone="accent" title={`${dCount} local draft comment(s)`}>
                        {dCount}d
                      </span>
                    {/if}
                    {#if cached}
                      <span class="text-ok" title="Cached in memory">●</span>
                    {/if}
                  </span>
                </div>
              </button>
            {/each}
            {#if filteredFiles.length === 0}
              <div class="px-2 py-4 text-center text-micro text-textMuted">No files match this filter.</div>
            {/if}
          </div>
        </div>

        <!-- CI checks rail -->
        <div class="h-56 shrink-0 flex flex-col min-h-0 bg-background/50" data-testid="pr-workspace-checks-rail">
          <div class="px-3 pt-2.5 pb-1.5 flex items-center justify-between gap-2">
            <span class="gp-label inline-flex items-center gap-1.5">
              <ShieldCheck size={12} />
              CI Checks ({checkSummary.total})
            </span>
            <span class="flex items-center gap-1 font-mono text-micro">
              {#if checkSummary.failed > 0}
                <span class="text-danger">{checkSummary.failed} failed</span>
              {:else if checkSummary.pending > 0}
                <span class="text-warn">{checkSummary.pending} running</span>
              {:else if checkSummary.total > 0}
                <span class="text-ok">all green</span>
              {/if}
            </span>
          </div>
          <div class="flex-1 overflow-y-auto p-1.5 space-y-1">
            {#if workspace.checks.length === 0}
              <div class="px-2 py-3 text-micro text-textMuted">No CI checks reported for this head commit.</div>
            {:else}
              {#each workspace.checks as check, idx (`${check.name}:${idx}`)}
                {@const kind = classifyCheck(check)}
                <div
                  class="flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg border border-edge/65 bg-background/70"
                  data-testid="pr-workspace-check-item"
                >
                  <div class="flex items-center gap-1.5 min-w-0">
                    {#if kind === "failed"}
                      <XCircle size={13} class="text-danger shrink-0" />
                    {:else if kind === "pending"}
                      <Clock size={13} class="text-warn shrink-0" />
                    {:else if kind === "passed"}
                      <CheckCircle2 size={13} class="text-ok shrink-0" />
                    {:else}
                      <CircleDot size={13} class="text-textMuted shrink-0" />
                    {/if}
                    <div class="min-w-0">
                      <div class="truncate text-micro text-textPrimary" title={check.name}>{check.name}</div>
                      <div class="truncate text-micro text-textMuted font-mono">
                        {check.workflow_name ? `${check.workflow_name} · ` : ""}{(check.conclusion || check.state || check.status || "unknown").toLowerCase()}
                      </div>
                    </div>
                  </div>
                  {#if check.details_url}
                    <button
                      type="button"
                      class="gp-icon-btn shrink-0"
                      title={`Open logs for ${check.name}`}
                      aria-label={`Open logs for ${check.name}`}
                      data-testid="pr-workspace-check-log-btn"
                      onclick={() => openExternal(check.details_url)}
                    >
                      <ExternalLink size={12} />
                    </button>
                  {/if}
                </div>
              {/each}
            {/if}
            {#if workspace.checks_truncated}
              <div class="px-2 py-1 text-micro text-warn">Additional CI checks exist beyond the page cap.</div>
            {/if}
          </div>
        </div>
      </aside>

      <!-- Center canvas: diff viewer -->
      <main class="flex-1 flex flex-col min-w-0 min-h-0 rounded-xl border border-edge bg-background overflow-hidden" data-testid="pr-workspace-diff-canvas">
        <!-- File toolbar -->
        <div class="shrink-0 flex flex-wrap items-center justify-between gap-2 px-4 py-2 bg-surface/50">
          <div class="flex items-center gap-2 min-w-0">
            <button
              type="button"
              class="gp-icon-btn"
              disabled={selectedFileIndex <= 0}
              title="Previous file"
              aria-label="Previous file"
              onclick={() => stepFile(-1)}
            >
              <ChevronLeft size={14} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              disabled={selectedFileIndex < 0 || selectedFileIndex >= workspace.files.length - 1}
              title="Next file"
              aria-label="Next file"
              onclick={() => stepFile(1)}
            >
              <ChevronRight size={14} />
            </button>
            <span class="font-mono text-meta text-textPrimary truncate">
              {selectedFilePath ?? "Select a changed file"}
            </span>
            {#if activeFileEntry}
              <span class="font-mono text-micro text-textMuted shrink-0">
                <span class="text-ok">+{activeFileEntry.additions}</span>
                <span class="text-danger ml-1">−{activeFileEntry.deletions}</span>
              </span>
            {/if}
            {#if activeFileFromCache}
              <span class="gp-chip shrink-0" data-tone="ok" data-testid="pr-workspace-cache-hit">cached</span>
            {/if}
          </div>

          <div class="flex items-center gap-2 shrink-0">
            <div class="gp-segmented inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Diff layout mode">
              <button
                type="button"
                role="tab"
                class="gp-seg-btn px-2! text-micro"
                aria-selected={diffViewMode === "single"}
                data-active={diffViewMode === "single" ? "true" : "false"}
                onclick={() => (diffViewMode = "single")}
              >
                {#if macos && diffViewMode === "single"}
                  <span
                    class="gp-liquid-selection gp-gpu"
                    aria-hidden="true"
                    in:receiveSelection={{ key: "pr-workspace-diff-mode" }}
                    out:sendSelection={{ key: "pr-workspace-diff-mode" }}
                  ></span>
                {/if}
                <span>Single file</span>
              </button>
              <button
                type="button"
                role="tab"
                class="gp-seg-btn px-2! text-micro"
                aria-selected={diffViewMode === "multi"}
                data-active={diffViewMode === "multi" ? "true" : "false"}
                onclick={() => (diffViewMode = "multi")}
              >
                {#if macos && diffViewMode === "multi"}
                  <span
                    class="gp-liquid-selection gp-gpu"
                    aria-hidden="true"
                    in:receiveSelection={{ key: "pr-workspace-diff-mode" }}
                    out:sendSelection={{ key: "pr-workspace-diff-mode" }}
                  ></span>
                {/if}
                <span>Loaded ({Object.keys(loadedFileDiffs).length})</span>
              </button>
            </div>
          </div>
        </div>

        <!-- Diff body -->
        <div class="flex-1 overflow-y-auto p-4 space-y-3">
          {#if draftComments.length > 0}
            <div
              class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-3 py-2 text-micro"
              data-testid="pr-workspace-draft-bar"
            >
              <span class="gp-chip" data-tone="accent">
                {draftComments.length} pending inline comment{draftComments.length === 1 ? "" : "s"}
              </span>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                onclick={() => {
                  drawerOpen = true;
                  drawerTab = "review";
                }}
              >
                Review &amp; publish…
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={sendingToAgent}
                onclick={() => void handleSendDraftsToAgent("terminal")}
              >
                Send to agent
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={sendingToAgent}
                onclick={() => void handleSendDraftsToAgent("mavi")}
              >
                Send to Mavi
              </button>
            </div>
          {/if}

          {#if diffViewMode === "multi"}
            <UnifiedPatchView
              patch={multiFileCombinedPatch}
              emptyMessage="Select files from the left rail to load them into the multi-file view."
              comments={draftComments}
              onAddComment={addDraftComment}
              onRemoveComment={removeDraftComment}
              threads={syncedThreads}
              {replyDrafts}
              {threadBusyId}
              onReplyDraftChange={(tid, body) => prReviewSessionStore.setReplyDraft(reviewScopeKey, tid, body)}
              onReplyThread={(tid, body) => void handleReplyThread(tid, body)}
              onToggleResolveThread={(tid, res) => void handleToggleResolveThread(tid, res)}
              onSendThreadToAgent={(t, target) => void handleSendThreadsToAgent([t], target)}
            />
          {:else if fileDiffLoading}
            <div class="flex items-center gap-2 text-textMuted py-4">
              <LoaderCircle size={14} class="animate-spin" />
              <span>Loading diff for {selectedFilePath}…</span>
            </div>
          {:else if fileDiffError}
            <div class="gp-notice" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{fileDiffError}</span>
              {#if selectedFilePath}
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => selectedFilePath && void selectFile(selectedFilePath, true)}
                >
                  Try again
                </button>
              {/if}
            </div>
          {:else if activeFileDiff}
            {#if activeFileDiff.binary}
              <div class="rounded-lg border border-edge bg-surface/40 p-4 text-textMuted font-mono text-micro">
                Binary file changed ({activeFileDiff.path}).
              </div>
            {:else if activeFileDiff.patch_unavailable}
              <div class="rounded-lg border border-warn/35 bg-warn/10 p-4 text-textPrimary text-micro space-y-2">
                <div>GitHub did not include an inline text patch for {activeFileDiff.path} (large generated or mode-only change).</div>
                {#if workspace.url}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => workspace && openExternal(`${workspace.url}/files`)}>
                    Open file on GitHub
                  </button>
                {/if}
              </div>
            {:else}
              <UnifiedPatchView
                patch={activeFileDiff.patch}
                truncated={activeFileDiff.truncated}
                totalBytes={activeFileDiff.total_bytes}
                emptyMessage="No textual line changes in this file."
                comments={draftComments}
                onAddComment={addDraftComment}
                onRemoveComment={removeDraftComment}
                threads={syncedThreads}
                {replyDrafts}
                {threadBusyId}
                onReplyDraftChange={(tid, body) => prReviewSessionStore.setReplyDraft(reviewScopeKey, tid, body)}
                onReplyThread={(tid, body) => void handleReplyThread(tid, body)}
                onToggleResolveThread={(tid, res) => void handleToggleResolveThread(tid, res)}
                onSendThreadToAgent={(t, target) => void handleSendThreadsToAgent([t], target)}
              />
            {/if}
          {:else}
            <div class="rounded-lg border border-edge p-4 text-textMuted">
              Select a changed file from the left rail to inspect its diff and inline threads.
            </div>
          {/if}
        </div>
      </main>

      <!-- Collapsible right drawer: conversation, threads, review submission & merge -->
      {#if drawerOpen}
        <aside
          class="w-96 shrink-0 rounded-xl border border-edge bg-surface/40 flex flex-col min-h-0 overflow-hidden"
          aria-label="Pull request conversation and review"
          data-testid="pr-workspace-right-drawer"
        >
          <div class="px-3 pt-2.5 pb-1.5 flex items-center justify-between gap-2">
            <div class="gp-segmented inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Review drawer tabs">
              <button
                type="button"
                role="tab"
                class="gp-seg-btn px-2! text-micro"
                aria-selected={drawerTab === "threads"}
                data-active={drawerTab === "threads" ? "true" : "false"}
                onclick={() => (drawerTab = "threads")}
              >
                {#if macos && drawerTab === "threads"}
                  <span
                    class="gp-liquid-selection gp-gpu"
                    aria-hidden="true"
                    in:receiveSelection={{ key: "pr-workspace-drawer-tab" }}
                    out:sendSelection={{ key: "pr-workspace-drawer-tab" }}
                  ></span>
                {/if}
                <span>Threads ({syncedThreads.length})</span>
              </button>
              <button
                type="button"
                role="tab"
                class="gp-seg-btn px-2! text-micro"
                aria-selected={drawerTab === "review"}
                data-active={drawerTab === "review" ? "true" : "false"}
                onclick={() => (drawerTab = "review")}
              >
                {#if macos && drawerTab === "review"}
                  <span
                    class="gp-liquid-selection gp-gpu"
                    aria-hidden="true"
                    in:receiveSelection={{ key: "pr-workspace-drawer-tab" }}
                    out:sendSelection={{ key: "pr-workspace-drawer-tab" }}
                  ></span>
                {/if}
                <span>Review ({draftComments.length})</span>
              </button>
            </div>
          </div>

          <div class="flex-1 overflow-y-auto p-3 space-y-3">
            {#if drawerTab === "threads"}
              <!-- PR description summary -->
              <section class="rounded-lg border border-edge bg-background/70 p-2.5 space-y-1.5">
                <div class="gp-label">Description</div>
                {#if workspace.body.trim()}
                  <div class="max-h-36 overflow-y-auto whitespace-pre-wrap text-textPrimary/90 leading-relaxed">
                    {workspace.body}
                  </div>
                  {#if workspace.body_truncated}
                    <div class="text-micro text-warn">Description truncated; open on GitHub for the rest.</div>
                  {/if}
                {:else}
                  <div class="text-micro text-textMuted italic">No description.</div>
                {/if}
              </section>

              <!-- Review threads filter & bulk dispatch -->
              <section class="space-y-2">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="gp-segmented inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Filter review threads">
                    {#each ["all", "unresolved", "resolved"] as mode (mode)}
                      <button
                        type="button"
                        role="tab"
                        class="gp-seg-btn px-2! text-micro"
                        aria-selected={threadFilter === mode}
                        data-active={threadFilter === mode ? "true" : "false"}
                        onclick={() => (threadFilter = mode as "all" | "unresolved" | "resolved")}
                      >
                        {#if macos && threadFilter === mode}
                          <span
                            class="gp-liquid-selection gp-gpu"
                            aria-hidden="true"
                            in:receiveSelection={{ key: "pr-workspace-thread-filter" }}
                            out:sendSelection={{ key: "pr-workspace-thread-filter" }}
                          ></span>
                        {/if}
                        <span>{mode}</span>
                      </button>
                    {/each}
                  </div>
                  {#if unresolvedThreadCount > 0}
                    <div class="flex items-center gap-1">
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={sendingToAgent}
                        data-testid="pr-workspace-send-unresolved-agent"
                        onclick={() =>
                          void handleSendThreadsToAgent(
                            syncedThreads.filter((t) => !t.is_resolved),
                            "terminal",
                          )}
                      >
                        <span class="inline-flex items-center gap-1">
                          <Terminal size={11} />
                          Agent
                        </span>
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={sendingToAgent}
                        data-testid="pr-workspace-send-unresolved-mavi"
                        onclick={() =>
                          void handleSendThreadsToAgent(
                            syncedThreads.filter((t) => !t.is_resolved),
                            "mavi",
                          )}
                      >
                        <span class="inline-flex items-center gap-1">
                          <Sparkles size={11} />
                          Mavi
                        </span>
                      </button>
                    </div>
                  {/if}
                </div>

                {#if filteredThreads.length === 0}
                  <div class="rounded-lg border border-edge p-3 text-micro text-textMuted">
                    No {threadFilter === "all" ? "" : `${threadFilter} `}review threads on this pull request.
                  </div>
                {:else}
                  {#each filteredThreads as thread (thread.id)}
                    {@const draftReply = replyDrafts[thread.id] ?? ""}
                    {@const isBusy = threadBusyId === thread.id}
                    <div
                      class="rounded-lg border {thread.is_resolved ? 'border-edge bg-background/50' : 'border-accent/35 bg-background'} p-2.5 space-y-2"
                      data-testid="pr-drawer-thread"
                    >
                      <div class="flex items-center justify-between gap-2">
                        <button
                          type="button"
                          class="text-left font-mono text-micro text-accent hover:underline truncate"
                          onclick={() => void selectFile(thread.path)}
                          title={`Jump to ${thread.path}`}
                        >
                          {thread.path}:{thread.line ?? thread.original_line ?? 1}
                        </button>
                        <span class="gp-chip shrink-0" data-tone={thread.is_resolved ? "ok" : "warn"}>
                          {thread.is_resolved ? "resolved" : "open"}
                        </span>
                      </div>
                      <div class="space-y-1.5">
                        {#each thread.comments as tc (tc.id)}
                          <div class="text-micro">
                            <span class="font-medium text-textPrimary">@{tc.author || "reviewer"}</span>
                            <p class="mt-0.5 whitespace-pre-wrap break-words text-textPrimary/90">{tc.body}</p>
                          </div>
                        {/each}
                      </div>
                      <div class="flex flex-wrap items-center gap-1">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={isBusy}
                          onclick={() => void handleToggleResolveThread(thread.id, !thread.is_resolved)}
                        >
                          {thread.is_resolved ? "Reopen" : "Resolve"}
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-variant="ghost"
                          disabled={sendingToAgent}
                          onclick={() => void handleSendThreadsToAgent([thread], "terminal")}
                        >
                          Send to agent
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-variant="ghost"
                          disabled={sendingToAgent}
                          onclick={() => void handleSendThreadsToAgent([thread], "mavi")}
                        >
                          Mavi
                        </button>
                      </div>
                      <div class="flex items-center gap-1">
                        <input
                          type="text"
                          class="gp-field flex-1 min-w-0"
                          data-size="sm"
                          placeholder="Reply…"
                          aria-label={`Reply to thread on ${thread.path}`}
                          value={draftReply}
                          disabled={isBusy}
                          oninput={(e) =>
                            prReviewSessionStore.setReplyDraft(
                              reviewScopeKey,
                              thread.id,
                              (e.currentTarget as HTMLInputElement).value,
                            )}
                          onkeydown={(e) => {
                            if (e.key === "Enter" && !e.shiftKey && draftReply.trim()) {
                              e.preventDefault();
                              void handleReplyThread(thread.id, draftReply.trim());
                            }
                          }}
                        />
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          disabled={isBusy || !draftReply.trim()}
                          onclick={() => draftReply.trim() && void handleReplyThread(thread.id, draftReply.trim())}
                        >
                          <Send size={11} />
                        </button>
                      </div>
                    </div>
                  {/each}
                {/if}
              </section>

              <!-- Issue comments & submitted reviews -->
              {#if workspace.comments.length > 0 || workspace.reviews.length > 0}
                <section class="space-y-2 pt-3">
                  <div class="gp-label inline-flex items-center gap-1.5">
                    <MessageSquare size={12} />
                    Conversation ({workspace.comments.length + workspace.reviews.length})
                  </div>
                  {#each workspace.reviews as rev (rev.id)}
                    <div class="rounded-lg border border-edge bg-background/70 p-2 text-micro space-y-1">
                      <div class="flex items-center justify-between gap-2">
                        <span class="font-medium text-textPrimary">@{rev.author || "reviewer"}</span>
                        <span class="gp-chip" data-tone={rev.state === "APPROVED" ? "ok" : rev.state === "CHANGES_REQUESTED" ? "danger" : "neutral"}>
                          {rev.state.toLowerCase().replaceAll("_", " ")}
                        </span>
                      </div>
                      {#if rev.body.trim()}
                        <p class="whitespace-pre-wrap break-words text-textPrimary/90">{rev.body}</p>
                      {/if}
                    </div>
                  {/each}
                  {#each workspace.comments as comment (comment.id)}
                    <div class="rounded-lg border border-edge bg-background/70 p-2 text-micro space-y-1">
                      <div class="flex items-center justify-between gap-2 text-textMuted">
                        <span class="font-medium text-textPrimary">@{comment.author || "user"}</span>
                        {#if comment.created_at}
                          <span class="font-mono">{comment.created_at.slice(0, 10)}</span>
                        {/if}
                      </div>
                      <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
                    </div>
                  {/each}
                </section>
              {/if}
            {:else}
              <!-- Pending inline draft comments -->
              <section class="space-y-2">
                <div class="flex items-center justify-between gap-2">
                  <span class="gp-label">Pending inline comments ({draftComments.length})</span>
                  {#if draftComments.length > 0}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
                    >
                      Clear all
                    </button>
                  {/if}
                </div>
                {#if draftComments.length === 0}
                  <div class="rounded-lg border border-edge p-3 text-micro text-textMuted">
                    Hover any diff line in the center canvas and click the comment icon to anchor an inline draft comment.
                  </div>
                {:else}
                  <div class="space-y-1.5">
                    {#each draftComments as c (c.id)}
                      <div class="rounded-lg border border-accent/35 bg-accent/10 p-2 text-micro space-y-1">
                        <div class="flex items-center justify-between gap-2">
                          <button
                            type="button"
                            class="font-mono text-accent hover:underline truncate"
                            onclick={() => void selectFile(c.filePath)}
                          >
                            {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}
                          </button>
                          <button
                            type="button"
                            class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                            aria-label="Remove draft comment"
                            onclick={() => removeDraftComment(c.id)}
                          >
                            <Trash2 size={11} />
                          </button>
                        </div>
                        <p class="whitespace-pre-wrap break-words text-textPrimary">{c.note}</p>
                      </div>
                    {/each}
                  </div>
                  <div class="flex flex-wrap gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={sendingToAgent}
                      onclick={() => void handleSendDraftsToAgent("terminal")}
                    >
                      Send drafts to agent
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={sendingToAgent}
                      onclick={() => void handleSendDraftsToAgent("mavi")}
                    >
                      Send drafts to Mavi
                    </button>
                  </div>
                {/if}
              </section>

              <!-- Submit review form -->
              {#if open}
                <section class="space-y-2 pt-3" data-testid="pr-workspace-submit-review-section">
                  <div class="gp-label">Submit review (pinned to {shortHash(workspace.head_oid)})</div>
                  <textarea
                    class="gp-field-multi w-full min-h-20 font-sans"
                    placeholder="Write your review summary…"
                    aria-label={`Review summary for #${number}`}
                    bind:value={reviewBody}
                    disabled={busy}
                  ></textarea>
                  <label class="flex items-center justify-between gap-2 text-micro text-textMuted">
                    <span>Verdict</span>
                    <select class="gp-select" bind:value={reviewVerdict} disabled={busy} aria-label="Review verdict">
                      <option value="comment">Comment</option>
                      <option value="approve">Approve</option>
                      <option value="request_changes">Request changes</option>
                    </select>
                  </label>
                  <button
                    type="button"
                    class="gp-btn w-full"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || (reviewVerdict !== "approve" && !reviewBody.trim() && draftComments.length === 0)}
                    data-testid="pr-workspace-submit-review-btn"
                    onclick={() => void handleSubmitReview()}
                  >
                    Submit review ({draftComments.length} inline)…
                  </button>
                </section>

                <!-- Merge controls -->
                <section class="space-y-2 pt-3">
                  <div class="gp-label">Merge pull request</div>
                  <div class="flex flex-wrap items-center gap-2">
                    <label class="flex items-center gap-1.5 text-micro text-textMuted">
                      Method
                      <select class="gp-select" bind:value={mergeMethod} disabled={busy} aria-label="Merge method">
                        <option value="squash">squash</option>
                        <option value="merge">merge commit</option>
                        <option value="rebase">rebase</option>
                      </select>
                    </label>
                    <label class="flex items-center gap-1.5 text-micro text-textMuted">
                      <Checkbox
                        ariaLabel="Delete branch after merge"
                        checked={deleteBranch}
                        disabled={busy}
                        onchange={(next) => (deleteBranch = next)}
                      />
                      delete branch
                    </label>
                  </div>
                  <button
                    type="button"
                    class="gp-btn w-full"
                    data-variant="danger"
                    data-size="sm"
                    disabled={busy || workspace.is_draft}
                    title={workspace.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(workspace.head_oid)}`}
                    onclick={() => void handleMerge()}
                  >
                    Merge…
                  </button>
                </section>
              {/if}
            {/if}
          </div>
        </aside>
      {/if}
    </div>
  {/if}
</div>
