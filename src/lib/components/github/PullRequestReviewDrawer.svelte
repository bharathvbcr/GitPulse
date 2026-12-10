<script lang="ts">
  /**
   * Dedicated full-height pull request review drawer.
   *
   * Reuses `DiffFileRail`, `viewedFilesStore` / `stepUnviewedFile`,
   * `reviewCommentsStore`, and `UnifiedPatchView` (fed only the file selected in
   * the rail) so multi-file and commit-by-commit PR review stays inside GitPulse.
   */
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    FileDiff,
    GitCommitHorizontal,
    GitPullRequest,
    PanelLeftOpen,
    X,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { shortHash } from "../../format";
  import { LAYERS } from "../../ui/layers";
  import { splitUnifiedPatch } from "../../diff/unifiedPatch";
  import { buildUnifiedPatchRail, type RailEntry } from "../../diff/fileRail";
  import {
    prViewedScopeKey,
    stepUnviewedFile,
    viewedFilesStore,
  } from "../../diff/viewedFiles";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import type { PullRequestDetail, PullRequestDiff } from "../../github/types";
  import DiffFileRail from "../DiffFileRail.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import Skeleton from "../Skeleton.svelte";

  let {
    repoPath,
    number,
    slug,
    initialTitle = "",
    remoteName = null,
    initialDetail = null,
    initialDiff = null,
    onClose,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    initialTitle?: string;
    /** Remote the PR list was loaded from; forwarded to `gh pr view` / `gh pr diff`. */
    remoteName?: string | null;
    initialDetail?: PullRequestDetail | null;
    initialDiff?: PullRequestDiff | null;
    onClose: () => void;
  } = $props();

  let fetchedDetail = $state<PullRequestDetail | null>(null);
  let detailLoading = $state(false);
  let detailError = $state<string | null>(null);
  let detailGuard: AsyncGuard | null = null;

  let fetchedDiff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;

  let selectedCommit = $state("");
  let chosenFilePath = $state<string | null>(null);
  let railOpen = $state(true);
  let railWidth = $state(272);
  let collapseViewed = $state(false);
  let sendingComments = $state(false);

  const detail = $derived(fetchedDetail ?? initialDetail);
  const diff = $derived(fetchedDiff ?? initialDiff);

  /** Two-key chord prefix (`]` or `[`) for `]f` / `[f` unviewed stepping. */
  let pendingBracket: "]" | "[" | null = null;
  let pendingBracketTimer: ReturnType<typeof setTimeout> | null = null;

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  const parsedFiles = $derived(splitUnifiedPatch(diff?.patch ?? ""));

  const rail = $derived(
    buildUnifiedPatchRail(parsedFiles, {
      source: selectedCommit ? "commit" : "pr",
      truncated: diff?.truncated ?? false,
      totalCount: selectedCommit ? 0 : (detail?.changed_files ?? 0),
    }),
  );

  const viewedScopeKey = $derived(
    prViewedScopeKey(repoPath, number, detail?.head_oid ?? "", selectedCommit),
  );
  const viewedFiles = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));
  const viewedCount = $derived(
    rail.entries.filter((entry) => viewedFiles.has(entry.path)).length,
  );

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  const fileCommentCounts = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const c of prComments) {
      counts.set(c.filePath, (counts.get(c.filePath) ?? 0) + 1);
    }
    return counts;
  });

  const selectedFilePath = $derived.by(() => {
    const files = parsedFiles;
    if (files.length === 0) return null;
    if (chosenFilePath && files.some((f) => f.path === chosenFilePath)) {
      return chosenFilePath;
    }
    const firstUnviewed = files.find((f) => !viewedFiles.has(f.path));
    return firstUnviewed?.path ?? files[0].path;
  });

  const selectedFile = $derived(
    selectedFilePath ? (parsedFiles.find((f) => f.path === selectedFilePath) ?? null) : null,
  );

  const isSelectedViewed = $derived(
    selectedFilePath !== null && viewedFiles.has(selectedFilePath),
  );

  const activeCommit = $derived(
    selectedCommit
      ? (detail?.commits.find((c) => c.oid === selectedCommit) ?? null)
      : null,
  );

  const changeLabel = $derived(
    activeCommit
      ? `${shortHash(activeCommit.oid)} ${activeCommit.message_headline || "(no message)"}`
      : detail
        ? `${detail.head_ref} → ${detail.base_ref}`
        : `Pull request #${number}`,
  );

  async function loadDetail() {
    detailGuard?.cancel();
    const guard = createAsyncGuard();
    detailGuard = guard;
    detailLoading = true;
    detailError = null;
    try {
      const next = await invoke<PullRequestDetail>(
        "cmd_github_pr_view",
        remoteName ? { repoPath, number, remoteName } : { repoPath, number },
      );
      if (guard.isLive()) {
        fetchedDetail = next;
      }
    } catch (error) {
      if (guard.isLive()) {
        detailError = failure("load", `pull request #${number}`, error);
      }
    } finally {
      if (guard.isLive()) detailLoading = false;
    }
  }

  async function loadDiffForSelection(commitSha: string) {
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = commitSha
        ? await invoke<PullRequestDiff>("cmd_github_pr_commit_diff", {
            repoPath,
            number,
            commitSha,
          })
        : await invoke<PullRequestDiff>(
            "cmd_github_pr_diff",
            remoteName ? { repoPath, number, remoteName } : { repoPath, number },
          );
      if (guard.isLive()) {
        fetchedDiff = next;
      }
    } catch (error) {
      if (guard.isLive()) {
        const target = commitSha ? `commit ${shortHash(commitSha)}` : `#${number} files`;
        diffError = failure("load", target, error);
      }
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectCommit(sha: string) {
    if (selectedCommit === sha && diff !== null && !diffError) return;
    selectedCommit = sha;
    void loadDiffForSelection(sha);
  }

  function openRailEntry(entry: RailEntry) {
    chosenFilePath = entry.path;
  }

  function toggleSelectedViewed() {
    if (!selectedFilePath) return;
    viewedFilesStore.setViewed(viewedScopeKey, selectedFilePath, !isSelectedViewed);
  }

  function stepUnviewed(delta: 1 | -1) {
    const entry = stepUnviewedFile(rail, selectedFilePath, false, viewedFiles, delta);
    if (!entry) {
      toastStore.info("All files in this diff are marked viewed.");
      return;
    }
    chosenFilePath = entry.path;
  }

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

  function isEditableTarget(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    const tag = target.tagName;
    return (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      target.isContentEditable
    );
  }

  function clearPendingBracket() {
    pendingBracket = null;
    if (pendingBracketTimer !== null) {
      clearTimeout(pendingBracketTimer);
      pendingBracketTimer = null;
    }
  }

  function handleWindowKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && !event.defaultPrevented) {
      if (isEditableTarget(event.target)) return;
      event.preventDefault();
      onClose();
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey || isEditableTarget(event.target)) {
      return;
    }
    if (event.key === "]" || event.key === "[") {
      clearPendingBracket();
      pendingBracket = event.key;
      pendingBracketTimer = setTimeout(() => {
        pendingBracket = null;
        pendingBracketTimer = null;
      }, 800);
      return;
    }
    if ((event.key === "f" || event.key === "F") && pendingBracket !== null) {
      const dir: 1 | -1 = pendingBracket === "]" ? 1 : -1;
      clearPendingBracket();
      event.preventDefault();
      stepUnviewed(dir);
      return;
    }
    if (pendingBracket !== null) {
      clearPendingBracket();
    }
  }

  // Initial load and teardown cancellation on PR change or drawer close.
  $effect(() => {
    void `${repoPath}:${number}`;
    selectedCommit = "";
    chosenFilePath = null;
    fetchedDetail = null;
    fetchedDiff = null;
    detailError = null;
    diffError = null;
    if (!initialDetail) {
      void loadDetail();
    }
    if (!initialDiff) {
      void loadDiffForSelection("");
    }
    return () => {
      detailGuard?.cancel();
      diffGuard?.cancel();
      clearPendingBracket();
    };
  });
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div
  class="fixed inset-0 flex justify-end bg-black/50 backdrop-blur-[1px]"
  style="z-index: {LAYERS.MODAL}"
  data-testid="pr-review-drawer-backdrop"
  role="presentation"
  onclick={(e) => {
    if (e.target === e.currentTarget) onClose();
  }}
>
  <div
    class="flex h-full w-[min(96vw,1360px)] flex-col border-l border-edge bg-background shadow-float"
    role="dialog"
    aria-modal="true"
    aria-label={`Review pull request #${number}`}
    data-testid="pr-review-drawer"
  >
    <!-- Header -->
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-edge bg-surface px-4 py-2.5 shrink-0">
      <div class="flex min-w-0 items-center gap-2">
        {#if !railOpen}
          <button
            type="button"
            class="gp-icon-btn shrink-0"
            data-size="sm"
            title="Show file list"
            aria-label="Show file list"
            onclick={() => (railOpen = true)}
          >
            <PanelLeftOpen size={13} />
          </button>
        {/if}
        <GitPullRequest size={15} class="shrink-0 text-accent" />
        <div class="min-w-0">
          <div class="flex items-center gap-2 min-w-0">
            <span class="font-mono text-xs text-textMuted shrink-0">#{number}</span>
            <h2 class="truncate text-sm font-semibold text-textPrimary">
              {detail?.title || initialTitle || `Pull request #${number}`}
            </h2>
            {#if detail?.is_draft}
              <span class="gp-chip shrink-0" data-tone="neutral">draft</span>
            {/if}
          </div>
          <div class="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-micro font-mono text-textMuted">
            <span>{slug}</span>
            {#if detail}
              <span>{detail.head_ref} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
              <span>
                <span class="text-ok">+{detail.additions}</span>
                <span class="text-danger ml-1">−{detail.deletions}</span>
                <span class="ml-1">in {detail.changed_files} files</span>
              </span>
            {/if}
          </div>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <!-- Commit selector -->
        <label class="flex items-center gap-1.5 text-micro text-textMuted">
          <GitCommitHorizontal size={12} class="shrink-0 text-accent" />
          <span class="sr-only">Select commit</span>
          <select
            class="gp-select max-w-64 font-mono text-micro"
            aria-label="Select commit to inspect"
            data-testid="pr-commit-selector"
            value={selectedCommit}
            disabled={detailLoading && !detail}
            onchange={(e) => selectCommit((e.currentTarget as HTMLSelectElement).value)}
          >
            <option value="">
              All changes{detail ? ` (${detail.commits.length} commit${detail.commits.length === 1 ? "" : "s"})` : ""}
            </option>
            {#if detail}
              {#each detail.commits as commit (commit.oid)}
                <option value={commit.oid}>
                  {shortHash(commit.oid)} — {commit.message_headline || "(no message)"}
                </option>
              {/each}
            {/if}
          </select>
        </label>

        <!-- Viewed progress & [f / ]f stepper -->
        {#if rail.entries.length > 0}
          <div class="flex items-center gap-1 rounded border border-edge bg-background px-1.5 py-0.5 text-micro font-mono text-textMuted">
            <span data-testid="pr-viewed-progress" class="tabular-nums">
              {viewedCount}/{rail.entries.length} viewed
            </span>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              title="Previous unviewed file ([f)"
              aria-label="Previous unviewed file"
              data-testid="pr-prev-unviewed"
              onclick={() => stepUnviewed(-1)}
            >
              <ChevronLeft size={12} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              title="Next unviewed file (]f)"
              aria-label="Next unviewed file"
              data-testid="pr-next-unviewed"
              onclick={() => stepUnviewed(1)}
            >
              <ChevronRight size={12} />
            </button>
          </div>
        {/if}

        <button
          type="button"
          class="gp-icon-btn"
          title="Close review drawer (Esc)"
          aria-label="Close review drawer"
          data-testid="pr-review-drawer-close"
          onclick={onClose}
        >
          <X size={15} />
        </button>
      </div>
    </header>

    {#if detailError}
      <div class="gp-notice mx-4 mt-2 flex items-center justify-between gap-2 shrink-0" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1">{detailError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDetail()}>Try again</button>
      </div>
    {/if}

    {#if prComments.length > 0}
      <div
        class="mx-4 mt-2 flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro shrink-0"
        data-testid="pr-drawer-comments-bar"
      >
        <span class="gp-chip" data-tone="accent">
          {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={sendingComments}
          onclick={() => void sendPrCommentsToAgent("terminal")}
        >
          Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingComments}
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

    <!-- Body: DiffFileRail + Diff Pane -->
    <div class="flex min-h-0 flex-1 overflow-hidden">
      {#if railOpen}
        <div class="flex h-full shrink-0 border-r border-edge">
          <DiffFileRail
            {rail}
            currentPath={selectedFilePath}
            currentIsStaged={false}
            {changeLabel}
            onOpen={openRailEntry}
            onCollapse={() => (railOpen = false)}
            width={railWidth}
            onResize={(next) => (railWidth = next)}
            viewedPaths={viewedFiles}
            bind:collapseViewed
            commentCounts={fileCommentCounts}
          />
        </div>
      {/if}

      <div class="flex min-w-0 flex-1 flex-col overflow-hidden">
        {#if diffLoading && !diff}
          <div class="p-4">
            <Skeleton variant="text" count={6} />
          </div>
        {:else if diffError}
          <div class="p-4">
            <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
              <span>{diffError}</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => void loadDiffForSelection(selectedCommit)}
              >
                Try again
              </button>
            </div>
          </div>
        {:else if diff}
          {#if selectedFile}
            <div class="flex flex-wrap items-center justify-between gap-2 border-b border-edge bg-surface/60 px-4 py-2 shrink-0">
              <div class="flex min-w-0 items-center gap-2 font-mono text-xs text-textPrimary">
                <FileDiff size={13} class="shrink-0 text-accent" />
                <span class="truncate">
                  {#if selectedFile.oldPath && selectedFile.status === "renamed"}
                    {selectedFile.oldPath} → {selectedFile.path}
                  {:else}
                    {selectedFile.path}
                  {/if}
                </span>
                {#if selectedFile.status !== "modified"}
                  <span class="gp-chip shrink-0" data-tone="neutral">{selectedFile.status}</span>
                {/if}
              </div>
              <div class="flex items-center gap-2 shrink-0">
                {#if diffLoading}
                  <span class="text-micro text-textMuted">Refreshing…</span>
                {/if}
                <button
                  type="button"
                  class="gp-btn flex items-center gap-1.5 {isSelectedViewed ? 'border-ok/40 bg-ok/10 text-ok' : ''}"
                  data-size="sm"
                  aria-pressed={isSelectedViewed}
                  data-testid="pr-file-viewed-toggle"
                  onclick={toggleSelectedViewed}
                >
                  <Check size={12} />
                  <span>{isSelectedViewed ? "Viewed" : "Mark viewed"}</span>
                </button>
              </div>
            </div>
          {/if}

          <div class="min-h-0 flex-1 overflow-y-auto gp-scroll p-4">
            <UnifiedPatchView
              files={selectedFile ? [selectedFile] : []}
              {repoPath}
              truncated={diff.truncated}
              totalBytes={diff.total_bytes}
              emptyMessage={selectedCommit
                ? "No textual file changes in this commit."
                : "No textual file changes in this pull request."}
              comments={prComments}
              onAddComment={addPrComment}
              onRemoveComment={removePrComment}
            />
          </div>
        {/if}
      </div>
    </div>
  </div>
</div>
