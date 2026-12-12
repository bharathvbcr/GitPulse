<script lang="ts">
  /**
   * Full-width, lazy-loaded multi-file review overlay for Mavi.
   *
   * Mounted over `MaviView` through `LazyView` so shared diff row-model and
   * patch-building modules stay out of the startup entry chunk while the
   * underlying conversation panes keep their scroll position and drafts intact.
   */
  import { untrack } from "svelte";
  import {
    ArrowLeft,
    Check,
    FileCodeCorner,
    FileMinusCorner,
    FilePlusCorner,
    MessageSquare,
    MessageSquarePlus,
    PanelLeftClose,
    PanelLeftOpen,
    RotateCcw,
    Send,
    ShieldQuestionMark,
    Trash,
    TriangleAlert,
  } from "@lucide/svelte";
  import {
    changedTurns,
    collectChanges,
    describeCode,
    parsePatch,
    type ChangeScope,
    type FileChange,
  } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import { buildRevertHunkPatch, maviHunkToDiffLines, type MaviReviewHunk } from "../../mavi/reviewModel";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviHunk, MaviTarget, ThreadState } from "../../mavi/types";
  import { buildSplitRows } from "../../diff/rowModel";
  import type { AnnotatedDiffLine } from "../../diff/wordDiff";
  import {
    formatReviewCommentsForAgentBatch,
    reviewCommentsStore,
    type ReviewComment,
    type ReviewCommentSide,
  } from "../../diff/reviewComments";
  import {
    commentsForAnchoredLine,
    composerTargetFromLine,
    composerTargetFromSelection,
    countReviewCommentsByFile,
    formatAnchorRange,
    maviReviewScopeKey,
    type CommentComposerTarget,
    type LineAnchor,
  } from "../../diff/reviewCommentAnchor";
  import ReviewCommentComposer from "../diff/ReviewCommentComposer.svelte";
  import ReviewCommentsDrawer from "../ReviewCommentsDrawer.svelte";
  import { askConfirm, isPromptOpen } from "../../stores/modalStore";
  import { repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { failureLine } from "../../ui/copy/describeFailure";
  import { LAYERS } from "../../ui/layers";

  let {
    threadKey,
    thread,
    target,
    sessionId,
    initialTurn = null,
    initialWholeThread = false,
    initialFocusPath = null,
    onClose,
  }: {
    threadKey: string;
    thread: ThreadState;
    target: MaviTarget;
    sessionId: string | null;
    initialTurn?: number | null;
    initialWholeThread?: boolean;
    initialFocusPath?: string | null;
    onClose: () => void;
  } = $props();

  let wholeThread = $state(untrack(() => initialWholeThread));
  let selectedTurn = $state<number | null>(untrack(() => initialTurn));
  let diffMode = $state<"unified" | "split">("unified");
  let railOpen = $state(true);
  let activeFilePath = $state<string | null>(untrack(() => initialFocusPath));
  let commentsDrawerOpen = $state(false);
  let sendingComments = $state(false);
  let busyFile = $state<string | null>(null);
  let busyHunk = $state<string | null>(null);

  /** Version fingerprint of files reverted with `Revert file`, so later edits to the same path reappear. */
  let revertedFileVersions = $state<Map<string, string>>(new Map());
  /** Hunk IDs marked as kept/reviewed by the developer. */
  let keptHunks = $state<Set<string>>(new Set());
  /** Live patches fetched on demand (unattributed files or post-revert refreshes). */
  let fetchedPatches = $state<
    Record<string, { hunks: MaviHunk[]; binary: boolean; truncated: boolean } | { error: string } | "loading">
  >({});

  /** Line selection scoped to one hunk (`hunkId` + selected line indices). */
  let selectedHunkId = $state<string | null>(null);
  let selectedFilePath = $state<string | null>(null);
  let selectedIndices = $state<Set<number>>(new Set());
  let lastSelectedIndex = $state<number | null>(null);

  /** Inline anchored comment composer state. */
  let commentComposer = $state<(CommentComposerTarget & { hunkId: string; afterLineIndex: number }) | null>(null);
  let commentDraftNote = $state("");

  let canvasEl: HTMLDivElement | undefined = $state();

  let isSsh = $derived(target.kind === "ssh");
  let root = $derived(target.kind === "local" ? target.root : null);
  let turns = $derived(changedTurns(thread));
  let shownTurn = $derived(selectedTurn ?? turns[0] ?? thread.turn);
  let scope = $derived<ChangeScope>(wholeThread ? { kind: "thread" } : { kind: "turn", turn: shownTurn });
  function changeFingerprint(change: FileChange): string {
    const editIds = change.edits.map((e) => `${e.toolId}:${e.state}:${e.hunks.length}`).join(",");
    return `${change.added}:${change.removed}:${change.code ?? ""}:${editIds}`;
  }

  let allChanges = $derived(collectChanges(thread, root, scope));
  let visibleChanges = $derived(
    allChanges.filter((c) => revertedFileVersions.get(c.path) !== changeFingerprint(c)),
  );
  let totals = $derived({
    added: visibleChanges.reduce((n, c) => n + c.added, 0),
    removed: visibleChanges.reduce((n, c) => n + c.removed, 0),
  });

  let reviewScopeKey = $derived(maviReviewScopeKey(threadKey));
  let reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  let reviewCommentsByFile = $derived(countReviewCommentsByFile(reviewComments));

  // Fetch patches for unattributed files automatically when visible in the review workspace.
  $effect(() => {
    if (!sessionId) return;
    const sid = sessionId;
    for (const change of visibleChanges) {
      if (!change.attributed && fetchedPatches[change.path] === undefined) {
        untrack(() => void loadFileDiff(sid, change.path));
      }
    }
  });

  // Scroll to initial focus file once mounted if provided.
  let scrolledInitial = false;
  $effect(() => {
    if (scrolledInitial || !initialFocusPath || !canvasEl) return;
    scrolledInitial = true;
    scrollToFile(initialFocusPath);
  });

  async function loadFileDiff(sid: string, path: string, force = false): Promise<void> {
    if (!force && fetchedPatches[path] !== undefined) return;
    fetchedPatches = { ...fetchedPatches, [path]: "loading" };
    try {
      const diff = await maviClient.fileDiff(sid, path);
      const parsed = parsePatch(diff.patch);
      fetchedPatches = { ...fetchedPatches, [path]: { ...parsed, truncated: diff.truncated } };
    } catch (err) {
      fetchedPatches = {
        ...fetchedPatches,
        [path]: { error: err instanceof Error ? err.message : String(err) },
      };
    }
  }

  function splitPath(path: string): { dir: string; name: string } {
    const at = path.lastIndexOf("/");
    return at < 0 ? { dir: "", name: path } : { dir: path.slice(0, at + 1), name: path.slice(at + 1) };
  }

  function isProposedOnly(change: FileChange): boolean {
    return change.attributed && change.edits.length > 0 && change.edits.every((e) => e.fromInput);
  }

  function hunksForFile(change: FileChange): {
    hunks: MaviReviewHunk[];
    loading: boolean;
    error: string | null;
    binary: boolean;
    truncated: boolean;
  } {
    const livePatch = fetchedPatches[change.path];
    if (livePatch !== undefined) {
      if (livePatch === "loading") {
        return { hunks: [], loading: true, error: null, binary: false, truncated: false };
      }
      if ("error" in livePatch) {
        return { hunks: [], loading: false, error: livePatch.error, binary: false, truncated: false };
      }
      const mapped: MaviReviewHunk[] = livePatch.hunks.map((hunk, idx) => ({
        id: `${change.path}:live:${idx}:${hunk.oldStart}:${hunk.newStart}`,
        hunk,
        numbered: true,
        fromInput: false,
        toolName: change.attributed ? "Worktree" : "Other",
        turn: null,
        state: "applied",
        header: `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`,
        lines: maviHunkToDiffLines(hunk, true),
      }));
      return {
        hunks: mapped,
        loading: false,
        error: null,
        binary: livePatch.binary,
        truncated: livePatch.truncated,
      };
    }

    if (!change.attributed) {
      return { hunks: [], loading: Boolean(sessionId), error: null, binary: false, truncated: false };
    }

    const out: MaviReviewHunk[] = [];
    for (const edit of change.edits) {
      const numbered = !edit.fromInput;
      for (let idx = 0; idx < edit.hunks.length; idx++) {
        const hunk = edit.hunks[idx]!;
        out.push({
          id: `${change.path}:${edit.toolId}:${idx}`,
          hunk,
          numbered,
          fromInput: edit.fromInput,
          toolName: edit.toolName,
          turn: edit.turn,
          state: edit.state,
          header: numbered
            ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`
            : "Proposed: line numbers are known once applied",
          lines: maviHunkToDiffLines(hunk, numbered),
        });
      }
    }
    return { hunks: out, loading: false, error: null, binary: false, truncated: false };
  }

  function scrollToFile(path: string): void {
    activeFilePath = path;
    if (!canvasEl) return;
    const nodes = canvasEl.querySelectorAll<HTMLElement>("[data-review-file]");
    for (const node of nodes) {
      if (node.dataset.reviewFile === path) {
        node.scrollIntoView({ behavior: "smooth", block: "start" });
        return;
      }
    }
  }

  function lineAnchor(filePath: string, line: AnnotatedDiffLine): LineAnchor | null {
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    const prefix = line.type === "add" ? "+" : line.type === "del" ? "-" : " ";
    return { filePath, lineNumber, side, snippet: `${prefix}${line.content}` };
  }

  function selectLine(filePath: string, hunk: MaviReviewHunk, lineIndex: number, shiftKey: boolean): void {
    if (!hunk.numbered) return;
    if (selectedHunkId !== hunk.id) {
      selectedHunkId = hunk.id;
      selectedFilePath = filePath;
      selectedIndices = new Set([lineIndex]);
      lastSelectedIndex = lineIndex;
      return;
    }
    const next = new Set(selectedIndices);
    if (shiftKey && lastSelectedIndex !== null) {
      const start = Math.min(lastSelectedIndex, lineIndex);
      const end = Math.max(lastSelectedIndex, lineIndex);
      for (let i = start; i <= end; i++) next.add(i);
    } else if (next.has(lineIndex) && next.size === 1) {
      next.clear();
      selectedHunkId = null;
      selectedFilePath = null;
      lastSelectedIndex = null;
    } else {
      next.clear();
      next.add(lineIndex);
      lastSelectedIndex = lineIndex;
    }
    selectedIndices = next;
  }

  function clearSelection(): void {
    selectedHunkId = null;
    selectedFilePath = null;
    selectedIndices = new Set();
    lastSelectedIndex = null;
  }

  function openCommentForLine(filePath: string, hunk: MaviReviewHunk, lineIndex: number): void {
    const line = hunk.lines[lineIndex];
    if (!line) return;
    const anchor = lineAnchor(filePath, line);
    if (!anchor) return;
    commentComposer = {
      ...composerTargetFromLine(anchor),
      hunkId: hunk.id,
      afterLineIndex: lineIndex,
    };
    commentDraftNote = "";
  }

  function openCommentForSelection(): void {
    if (!selectedHunkId || !selectedFilePath || selectedIndices.size === 0) return;
    const change = visibleChanges.find((c) => c.path === selectedFilePath);
    if (!change) return;
    const hunk = hunksForFile(change).hunks.find((h) => h.id === selectedHunkId);
    if (!hunk) return;
    const sorted = [...selectedIndices].sort((a, b) => a - b);
    const anchors = sorted
      .map((idx) => {
        const line = hunk.lines[idx];
        return line ? lineAnchor(change.path, line) : null;
      })
      .filter((v): v is LineAnchor => v !== null);
    const targetAnchor = composerTargetFromSelection(anchors);
    if (!targetAnchor) return;
    commentComposer = {
      ...targetAnchor,
      hunkId: hunk.id,
      afterLineIndex: sorted[sorted.length - 1]!,
    };
    commentDraftNote = "";
  }

  function submitReviewComment(): void {
    if (!commentComposer || !commentDraftNote.trim()) return;
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      filePath: commentComposer.filePath,
      startLine: commentComposer.startLine,
      endLine: commentComposer.endLine,
      side: commentComposer.side,
      snippet: commentComposer.snippet,
      note: commentDraftNote.trim(),
    });
    commentComposer = null;
    commentDraftNote = "";
    clearSelection();
  }

  function inlineCommentsAfterLine(filePath: string, line: AnnotatedDiffLine): ReviewComment[] {
    const anchor = lineAnchor(filePath, line);
    if (!anchor) return [];
    return commentsForAnchoredLine(reviewComments, anchor.filePath, anchor.lineNumber, anchor.side).filter(
      (c) => c.endLine === anchor.lineNumber,
    );
  }

  function toggleKeepHunk(hunkId: string): void {
    const next = new Set(keptHunks);
    if (next.has(hunkId)) next.delete(hunkId);
    else next.add(hunkId);
    keptHunks = next;
  }

  async function revertHunk(filePath: string, reviewHunk: MaviReviewHunk): Promise<void> {
    if (isSsh || reviewHunk.fromInput || !sessionId || !root || busyHunk) return;
    const patch = buildRevertHunkPatch(filePath, reviewHunk.hunk);
    if (!patch) return;
    busyHunk = reviewHunk.id;
    try {
      await maviClient.revertHunk(sessionId, patch);
      toastStore.success(`Reverted hunk in ${filePath}.`);
      const nextKept = new Set(keptHunks);
      nextKept.delete(reviewHunk.id);
      keptHunks = nextKept;
      clearSelection();
      await loadFileDiff(sessionId, filePath, true);
    } catch (err) {
      toastStore.error(`Couldn't revert hunk: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      busyHunk = null;
    }
  }

  async function revertFile(change: FileChange): Promise<void> {
    if (isSsh || !root || isProposedOnly(change) || busyFile) return;
    const confirmed = await askConfirm({
      title: `Revert ${change.path}?`,
      message: "This discards all uncommitted working-tree changes in this file. This cannot be undone.",
      confirmLabel: "Revert file",
      cancelLabel: "Keep changes",
      destructive: true,
    });
    if (!confirmed) return;
    busyFile = change.path;
    try {
      const outcome = await repoStore.discardChangesAt(root, change.path);
      if (!outcome.ok) {
        toastStore.error(failureLine("Couldn't revert file", outcome.error));
        return;
      }
      const nextReverted = new Map(revertedFileVersions);
      nextReverted.set(change.path, changeFingerprint(change));
      revertedFileVersions = nextReverted;
      if (selectedFilePath === change.path) clearSelection();
      if (commentComposer?.filePath === change.path) commentComposer = null;
      toastStore.success(`Reverted ${change.path}.`);
    } catch (err) {
      toastStore.error(`Couldn't revert file: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      busyFile = null;
    }
  }

  let activeReviewBatchIndex = $state(0);
  let reviewBatchLabel = $derived(wholeThread ? "Mavi thread review" : `Mavi turn ${shownTurn} review`);

  async function sendCommentsToThread(batchIndex = 0): Promise<void> {
    if (reviewComments.length === 0 || sendingComments) return;
    const batch = formatReviewCommentsForAgentBatch(reviewComments, { label: reviewBatchLabel, batchIndex });
    if (!batch.text || batch.includedIds.length === 0) return;
    sendingComments = true;
    try {
      await maviStore.send(threadKey, batch.text);
      for (const id of batch.includedIds) {
        reviewCommentsStore.remove(reviewScopeKey, id);
      }
      const sentCount = batch.includedIds.length;
      if (batch.omittedCount > 0) {
        toastStore.info(
          `Sent ${sentCount} review comment${sentCount === 1 ? "" : "s"} to thread (${batch.omittedCount} remaining due to message size limit).`,
        );
      } else {
        toastStore.success(`Sent ${sentCount} review comment${sentCount === 1 ? "" : "s"} to thread.`);
        onClose();
      }
    } catch (err) {
      toastStore.error(`Couldn't send comments: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      sendingComments = false;
    }
  }

  function handleWindowKeydown(event: KeyboardEvent): void {
    if (event.key !== "Escape") return;
    if (isPromptOpen()) return;
    if (commentComposer) {
      event.preventDefault();
      commentComposer = null;
      return;
    }
    event.preventDefault();
    onClose();
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<section
  class="mavi-review-overlay flex flex-col min-h-0 min-w-0 h-full w-full bg-background text-textPrimary"
  aria-label="Multi-file review workspace"
  data-testid="mavi-review-workspace"
>
  <!-- Top review summary bar -->
  <header class="mavi-review-bar flex flex-wrap items-center gap-2 shrink-0">
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      data-testid="mavi-review-close"
      onclick={onClose}
    >
      <ArrowLeft size={13} aria-hidden="true" />
      <span>Back to thread</span>
    </button>

    <button
      type="button"
      class="gp-icon-btn"
      aria-label={railOpen ? "Hide file list" : "Show file list"}
      title={railOpen ? "Hide file list" : "Show file list"}
      data-testid="mavi-review-toggle-rail"
      onclick={() => (railOpen = !railOpen)}
    >
      {#if railOpen}
        <PanelLeftClose size={14} aria-hidden="true" />
      {:else}
        <PanelLeftOpen size={14} aria-hidden="true" />
      {/if}
    </button>

    <span class="text-xs font-medium text-textPrimary">Review changes</span>
    <span class="gp-chip" data-kind="count" data-tone="neutral">{visibleChanges.length}</span>
    {#if totals.added || totals.removed}
      <span class="text-meta tabular-nums">
        {#if totals.added}<span class="text-ok">+{totals.added}</span>{/if}
        {#if totals.removed}<span class="text-danger">−{totals.removed}</span>{/if}
      </span>
    {/if}

    <div class="gp-segmented" role="group" aria-label="Review scope">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={!wholeThread}
        onclick={() => (wholeThread = false)}
      >Turn</button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={wholeThread}
        onclick={() => (wholeThread = true)}
      >Thread</button>
    </div>

    {#if !wholeThread && turns.length > 1}
      <div class="flex items-center gap-1 overflow-x-auto" role="group" aria-label="Select turn">
        {#each [...turns].reverse() as t (t)}
          <button
            type="button"
            class="gp-chip shrink-0"
            data-tone={t === shownTurn ? "accent" : "neutral"}
            onclick={() => (selectedTurn = t)}
          >Turn {t}</button>
        {/each}
      </div>
    {/if}

    <span class="ml-auto"></span>

    {#if isSsh}
      <span class="gp-chip" data-tone="unknown" title="Local worktree revert actions are disabled on SSH sessions">
        SSH · read-only
      </span>
    {/if}

    <div class="gp-segmented" role="group" aria-label="Diff layout">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={diffMode === "unified"}
        data-testid="mavi-review-mode-unified"
        onclick={() => (diffMode = "unified")}
      >Unified</button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={diffMode === "split"}
        data-testid="mavi-review-mode-split"
        onclick={() => (diffMode = "split")}
      >Split</button>
    </div>

    <button
      type="button"
      class="gp-btn"
      data-variant={commentsDrawerOpen ? "primary" : "ghost"}
      data-size="sm"
      disabled={reviewComments.length === 0}
      data-testid="mavi-review-comments-toggle"
      onclick={() => (commentsDrawerOpen = !commentsDrawerOpen)}
    >
      <MessageSquare size={12} aria-hidden="true" />
      <span>Comments</span>
      {#if reviewComments.length > 0}
        <span class="gp-chip" data-kind="count" data-tone="accent">{reviewComments.length}</span>
      {/if}
    </button>

    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={reviewComments.length === 0 || sendingComments || !sessionId}
      data-testid="mavi-review-send-comments"
      title={!sessionId ? "Resume this thread to send review comments" : "Send all anchored comments to the active Mavi thread"}
      onclick={() => void sendCommentsToThread()}
    >
      <Send size={12} aria-hidden="true" />
      <span>Send comments to thread</span>
    </button>
  </header>

  <!-- Optional cross-file review comments drawer -->
  {#if commentsDrawerOpen && reviewComments.length > 0}
    <div class="mavi-review-drawer-wrap shrink-0">
      <ReviewCommentsDrawer
        comments={reviewComments}
        label={reviewBatchLabel}
        sending={sendingComments || !sessionId}
        sendingTarget={sendingComments ? "mavi" : null}
        activeBatchIndex={activeReviewBatchIndex}
        onSelectBatch={(idx) => (activeReviewBatchIndex = idx)}
        onSend={(_target, batchIndex) => void sendCommentsToThread(batchIndex)}
        onUpdate={(id, note) => reviewCommentsStore.update(reviewScopeKey, id, note)}
        onRemove={(id) => reviewCommentsStore.remove(reviewScopeKey, id)}
        onClear={() => {
          reviewCommentsStore.clearScope(reviewScopeKey);
          commentsDrawerOpen = false;
        }}
        onJump={(comment) => scrollToFile(comment.filePath)}
        drawerTestId="mavi-review-comments-drawer"
        maviTestId="mavi-review-drawer-send-thread"
        maviLabel="Send comments to thread"
        maviTitle={!sessionId ? "Resume this thread to send review comments" : "Send anchored comments to the active Mavi thread"}
        showTerminalSend={false}
      />
    </div>
  {/if}

  <!-- Main workspace: collapsible left file rail + continuous multi-file diff canvas -->
  <div class="flex-1 flex min-h-0 min-w-0">
    {#if railOpen}
      <nav class="mavi-review-rail shrink-0 flex flex-col min-h-0 overflow-y-auto" aria-label="Changed files">
        {#if visibleChanges.length === 0}
          <p class="text-xs text-textMuted px-3 py-6 text-center">No pending files to review.</p>
        {:else}
          <ul class="py-1.5">
            {#each visibleChanges as change (change.path)}
              {@const parts = splitPath(change.path)}
              {@const commentCount = reviewCommentsByFile.get(change.path) ?? 0}
              {@const active = activeFilePath === change.path}
              <li>
                <button
                  type="button"
                  class="mavi-rail-file flex items-center gap-2 w-full text-left"
                  class:mavi-rail-file-active={active}
                  data-testid="mavi-review-rail-file"
                  data-path={change.path}
                  onclick={() => scrollToFile(change.path)}
                >
                  {#if change.latestState === "proposed"}
                    <ShieldQuestionMark size={13} class="text-warn shrink-0" aria-hidden="true" />
                  {:else if change.latestState === "failed"}
                    <TriangleAlert size={13} class="text-danger shrink-0" aria-hidden="true" />
                  {:else if change.code?.includes("?") || change.edits.some((e) => e.toolName === "Write" && e.hunks[0]?.oldLines === 0)}
                    <FilePlusCorner size={13} class="text-ok shrink-0" aria-hidden="true" />
                  {:else if change.code?.includes("D")}
                    <FileMinusCorner size={13} class="text-danger shrink-0" aria-hidden="true" />
                  {:else}
                    <FileCodeCorner size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                  {/if}
                  <span class="min-w-0 flex-1 truncate text-xs">
                    <span class="text-textMuted">{parts.dir}</span><span class="text-textPrimary font-medium">{parts.name}</span>
                  </span>
                  {#if commentCount > 0}
                    <span
                      class="gp-chip shrink-0"
                      data-kind="count"
                      data-tone="accent"
                      title={`${commentCount} review comment${commentCount === 1 ? "" : "s"}`}
                    >{commentCount}</span>
                  {/if}
                  {#if change.added || change.removed}
                    <span class="text-micro tabular-nums shrink-0">
                      {#if change.added}<span class="text-ok">+{change.added}</span>{/if}
                      {#if change.removed}<span class="text-danger">−{change.removed}</span>{/if}
                    </span>
                  {/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </nav>
    {/if}

    <div class="flex-1 flex flex-col min-h-0 min-w-0">
      <div class="flex-1 min-h-0 overflow-y-auto px-4 py-4 space-y-5" bind:this={canvasEl} data-testid="mavi-review-canvas">
        {#if visibleChanges.length === 0}
          <div class="flex flex-col items-center justify-center py-16 text-center gap-2">
            <p class="text-sm text-textPrimary font-medium">All changes reviewed</p>
            <p class="text-xs text-textMuted">There are no remaining pending files in this scope.</p>
            <button type="button" class="gp-btn mt-2" data-size="sm" onclick={onClose}>
              Back to thread
            </button>
          </div>
        {:else}
          {#each visibleChanges as change (change.path)}
            {@const parts = splitPath(change.path)}
            {@const fileData = hunksForFile(change)}
            {@const fileComments = reviewCommentsByFile.get(change.path) ?? 0}
            {@const revertFileDisabled = isSsh || !root || isProposedOnly(change) || busyFile === change.path}
            <article class="mavi-review-file" data-review-file={change.path}>
              <header
                class="mavi-review-file-head flex flex-wrap items-center gap-2 sticky top-0"
                style:z-index={LAYERS.STICKY}
              >
                <span class="font-mono text-xs min-w-0 flex-1 truncate">
                  <span class="text-textMuted">{parts.dir}</span><span class="text-textPrimary font-medium">{parts.name}</span>
                </span>
                {#if !change.attributed}
                  <span class="gp-chip" data-tone="unknown">Other · {describeCode(change.code)}</span>
                {:else if isProposedOnly(change)}
                  <span class="gp-chip" data-tone="warn">Proposed</span>
                {/if}
                {#if fileComments > 0}
                  <span class="gp-chip" data-kind="count" data-tone="accent">
                    {fileComments} comment{fileComments === 1 ? "" : "s"}
                  </span>
                {/if}
                {#if change.added || change.removed}
                  <span class="text-meta tabular-nums">
                    {#if change.added}<span class="text-ok">+{change.added}</span>{/if}
                    {#if change.removed}<span class="text-danger">−{change.removed}</span>{/if}
                  </span>
                {/if}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={revertFileDisabled}
                  data-testid="mavi-review-revert-file"
                  title={isSsh
                    ? "Reverting files is unavailable on SSH sessions"
                    : isProposedOnly(change)
                      ? "Proposed edits have not been written to the worktree yet"
                      : "Discard all uncommitted changes in this file"}
                  onclick={() => void revertFile(change)}
                >
                  <RotateCcw size={12} aria-hidden="true" />
                  <span>{busyFile === change.path ? "Reverting…" : "Revert file"}</span>
                </button>
              </header>

              <div class="mavi-review-file-body">
                {#if fileData.loading}
                  <p class="text-meta text-textMuted px-3 py-4">Reading file diff…</p>
                {:else if fileData.error}
                  <p class="text-meta text-danger px-3 py-4" role="alert">{fileData.error}</p>
                {:else if fileData.binary}
                  <p class="text-meta text-textMuted px-3 py-4">Binary file changed.</p>
                {:else if fileData.hunks.length === 0}
                  <p class="text-meta text-textMuted px-3 py-4">No textual differences remaining for this file.</p>
                {:else}
                  {#each fileData.hunks as reviewHunk (reviewHunk.id)}
                    {@const kept = keptHunks.has(reviewHunk.id)}
                    {@const revertHunkDisabled = isSsh || reviewHunk.fromInput || !root || !sessionId || busyHunk === reviewHunk.id}
                    <div class="mavi-review-hunk" data-hunk-id={reviewHunk.id}>
                      <div class="mavi-review-hunk-head flex flex-wrap items-center gap-2 px-3 py-1.5">
                        <span class="font-mono text-micro text-textMuted flex-1 min-w-0 truncate">{reviewHunk.header}</span>
                        {#if reviewHunk.toolName}
                          <span class="text-micro text-faint">{reviewHunk.toolName}</span>
                        {/if}
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant={kept ? "primary" : "ghost"}
                          data-size="sm"
                          data-testid="mavi-review-keep-hunk"
                          onclick={() => toggleKeepHunk(reviewHunk.id)}
                        >
                          <Check size={11} aria-hidden="true" />
                          <span>{kept ? "Kept" : "Keep"}</span>
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="sm"
                          disabled={revertHunkDisabled}
                          data-testid="mavi-review-revert-hunk"
                          title={isSsh
                            ? "Reverting hunks is unavailable on SSH sessions"
                            : reviewHunk.fromInput
                              ? "Proposed edits cannot be reverted from the worktree"
                              : "Revert this hunk in the local worktree"}
                          onclick={() => void revertHunk(change.path, reviewHunk)}
                        >
                          <RotateCcw size={11} aria-hidden="true" />
                          <span>{busyHunk === reviewHunk.id ? "Reverting…" : "Revert hunk"}</span>
                        </button>
                      </div>

                      {#if diffMode === "unified"}
                        <div class="font-mono text-meta select-text" role="table" aria-label={`Diff for ${change.path}`}>
                          {#each reviewHunk.lines as line, lineIndex (lineIndex)}
                            {@const isSelected = selectedHunkId === reviewHunk.id && selectedIndices.has(lineIndex)}
                            {@const inlineComments = inlineCommentsAfterLine(change.path, line)}
                            <div
                              class="mavi-diff-row flex items-start group"
                              class:mavi-line-add={line.type === "add"}
                              class:mavi-line-del={line.type === "del"}
                              class:mavi-line-selected={isSelected}
                              role="row"
                              tabindex={reviewHunk.numbered ? 0 : undefined}
                              onclick={(e) => selectLine(change.path, reviewHunk, lineIndex, e.shiftKey)}
                              onkeydown={(e) => {
                                if (e.key === "Enter" || e.key === " ") {
                                  e.preventDefault();
                                  selectLine(change.path, reviewHunk, lineIndex, e.shiftKey);
                                }
                              }}
                            >
                              {#if reviewHunk.numbered}
                                <button
                                  type="button"
                                  class="mavi-comment-trigger text-textMuted hover:text-accent"
                                  aria-label={`Comment on ${change.path}:${line.newNo ?? line.oldNo ?? 1}`}
                                  title="Add review comment"
                                  data-testid="mavi-review-line-comment-btn"
                                  onclick={(e) => {
                                    e.stopPropagation();
                                    openCommentForLine(change.path, reviewHunk, lineIndex);
                                  }}
                                >
                                  <MessageSquarePlus size={12} aria-hidden="true" />
                                </button>
                                <span class="mavi-line-num text-faint tabular-nums">{line.oldNo ?? ""}</span>
                                <span class="mavi-line-num text-faint tabular-nums">{line.newNo ?? ""}</span>
                              {/if}
                              <span
                                class="mavi-line-sign"
                                class:text-ok={line.type === "add"}
                                class:text-danger={line.type === "del"}
                              >{line.type === "add" ? "+" : line.type === "del" ? "-" : " "}</span>
                              <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{line.content || " "}</span>
                            </div>

                            {#if inlineComments.length > 0}
                              <div class="mavi-inline-thread px-3 py-2 space-y-1.5 font-sans">
                                {#each inlineComments as comment (comment.id)}
                                  <div class="flex items-start justify-between gap-2 rounded-lg border border-edge bg-background px-2.5 py-1.5">
                                    <div class="min-w-0 flex-1">
                                      <div class="font-mono text-micro text-accent">{formatAnchorRange(comment)}</div>
                                      <p class="mt-0.5 text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
                                    </div>
                                    <button
                                      type="button"
                                      class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                                      data-size="sm"
                                      aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
                                      onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
                                    >
                                      <Trash size={11} />
                                    </button>
                                  </div>
                                {/each}
                              </div>
                            {/if}

                            {#if commentComposer && commentComposer.hunkId === reviewHunk.id && commentComposer.afterLineIndex === lineIndex}
                              <div class="mavi-inline-composer">
                                <ReviewCommentComposer
                                  target={commentComposer}
                                  bind:note={commentDraftNote}
                                  testId="mavi-review-comment-composer"
                                  submitTestId="mavi-review-comment-submit"
                                  onSubmit={submitReviewComment}
                                  onCancel={() => (commentComposer = null)}
                                />
                              </div>
                            {/if}
                          {/each}
                        </div>
                      {:else}
                        {@const splitModel = buildSplitRows(reviewHunk.lines)}
                        <div class="font-mono text-meta select-text" role="table" aria-label={`Split diff for ${change.path}`}>
                          {#each splitModel.rows as row, rowIndex (rowIndex)}
                            {#if row.kind === "code"}
                              {@const leftSelected = row.leftIndex >= 0 && selectedHunkId === reviewHunk.id && selectedIndices.has(row.leftIndex)}
                              {@const rightSelected = row.rightIndex >= 0 && selectedHunkId === reviewHunk.id && selectedIndices.has(row.rightIndex)}
                              {@const leftComments = row.left ? inlineCommentsAfterLine(change.path, row.left) : []}
                              {@const rightComments = row.right && row.right !== row.left ? inlineCommentsAfterLine(change.path, row.right) : []}
                              {@const rowComments = [...leftComments, ...rightComments]}
                              <div class="mavi-split-row grid grid-cols-2" role="row">
                                <div
                                  class="mavi-split-cell flex items-start min-w-0 group"
                                  class:mavi-line-del={row.left?.type === "del"}
                                  class:mavi-line-selected={leftSelected}
                                  role="cell"
                                  tabindex={row.leftIndex >= 0 && reviewHunk.numbered ? 0 : undefined}
                                  onclick={(e) => {
                                    if (row.leftIndex >= 0) selectLine(change.path, reviewHunk, row.leftIndex, e.shiftKey);
                                  }}
                                  onkeydown={(e) => {
                                    if (row.leftIndex >= 0 && (e.key === "Enter" || e.key === " ")) {
                                      e.preventDefault();
                                      selectLine(change.path, reviewHunk, row.leftIndex, e.shiftKey);
                                    }
                                  }}
                                >
                                  {#if row.left}
                                    {#if reviewHunk.numbered}
                                      <button
                                        type="button"
                                        class="mavi-comment-trigger text-textMuted hover:text-accent"
                                        aria-label={`Comment on ${change.path}:${row.left.oldNo ?? 1}`}
                                        title="Add review comment"
                                        onclick={(e) => {
                                          e.stopPropagation();
                                          openCommentForLine(change.path, reviewHunk, row.leftIndex);
                                        }}
                                      >
                                        <MessageSquarePlus size={12} aria-hidden="true" />
                                      </button>
                                      <span class="mavi-line-num text-faint tabular-nums">{row.left.oldNo ?? ""}</span>
                                    {/if}
                                    <span class="mavi-line-sign" class:text-danger={row.left.type === "del"}>
                                      {row.left.type === "del" ? "-" : " "}
                                    </span>
                                    <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{row.left.content || " "}</span>
                                  {/if}
                                </div>
                                <div
                                  class="mavi-split-cell mavi-split-right flex items-start min-w-0 group"
                                  class:mavi-line-add={row.right?.type === "add"}
                                  class:mavi-line-selected={rightSelected}
                                  role="cell"
                                  tabindex={row.rightIndex >= 0 && reviewHunk.numbered ? 0 : undefined}
                                  onclick={(e) => {
                                    if (row.rightIndex >= 0) selectLine(change.path, reviewHunk, row.rightIndex, e.shiftKey);
                                  }}
                                  onkeydown={(e) => {
                                    if (row.rightIndex >= 0 && (e.key === "Enter" || e.key === " ")) {
                                      e.preventDefault();
                                      selectLine(change.path, reviewHunk, row.rightIndex, e.shiftKey);
                                    }
                                  }}
                                >
                                  {#if row.right}
                                    {#if reviewHunk.numbered}
                                      <button
                                        type="button"
                                        class="mavi-comment-trigger text-textMuted hover:text-accent"
                                        aria-label={`Comment on ${change.path}:${row.right.newNo ?? 1}`}
                                        title="Add review comment"
                                        onclick={(e) => {
                                          e.stopPropagation();
                                          openCommentForLine(change.path, reviewHunk, row.rightIndex);
                                        }}
                                      >
                                        <MessageSquarePlus size={12} aria-hidden="true" />
                                      </button>
                                      <span class="mavi-line-num text-faint tabular-nums">{row.right.newNo ?? ""}</span>
                                    {/if}
                                    <span class="mavi-line-sign" class:text-ok={row.right.type === "add"}>
                                      {row.right.type === "add" ? "+" : " "}
                                    </span>
                                    <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{row.right.content || " "}</span>
                                  {/if}
                                </div>
                              </div>

                              {#if rowComments.length > 0}
                                <div class="mavi-inline-thread px-3 py-2 space-y-1.5 font-sans">
                                  {#each rowComments as comment (comment.id)}
                                    <div class="flex items-start justify-between gap-2 rounded-lg border border-edge bg-background px-2.5 py-1.5">
                                      <div class="min-w-0 flex-1">
                                        <div class="font-mono text-micro text-accent">{formatAnchorRange(comment)}</div>
                                        <p class="mt-0.5 text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
                                      </div>
                                      <button
                                        type="button"
                                        class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                                        data-size="sm"
                                        aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
                                        onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
                                      >
                                        <Trash size={11} />
                                      </button>
                                    </div>
                                  {/each}
                                </div>
                              {/if}

                              {#if commentComposer && commentComposer.hunkId === reviewHunk.id && (commentComposer.afterLineIndex === row.leftIndex || commentComposer.afterLineIndex === row.rightIndex)}
                                <div class="mavi-inline-composer">
                                  <ReviewCommentComposer
                                    target={commentComposer}
                                    bind:note={commentDraftNote}
                                    testId="mavi-review-comment-composer"
                                    submitTestId="mavi-review-comment-submit"
                                    onSubmit={submitReviewComment}
                                    onCancel={() => (commentComposer = null)}
                                  />
                                </div>
                              {/if}
                            {/if}
                          {/each}
                        </div>
                      {/if}
                    </div>
                  {/each}
                  {#if fileData.truncated}
                    <p class="text-micro text-textMuted px-3 py-2">The patch was cut at 256 KiB.</p>
                  {/if}
                {/if}
              </div>
            </article>
          {/each}
        {/if}
      </div>

      <!-- Line selection bar -->
      {#if selectedIndices.size > 0}
        <div
          class="mavi-selection-bar flex shrink-0 items-center justify-between bg-surface px-4 py-2 font-sans text-xs"
          data-testid="mavi-review-selection-bar"
        >
          <span class="font-mono text-meta text-textMuted">
            {selectedIndices.size} line{selectedIndices.size === 1 ? "" : "s"} selected
          </span>
          <div class="flex items-center gap-2">
            <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearSelection}>
              Clear
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              data-testid="mavi-review-selection-comment"
              onclick={openCommentForSelection}
            >
              <MessageSquarePlus size={12} aria-hidden="true" />
              <span>Comment on selection</span>
            </button>
          </div>
        </div>
      {/if}
    </div>
  </div>
</section>

<style>
  .mavi-review-bar {
    min-height: 46px;
    padding: 6px 12px;
    background: rgb(var(--c-surface) / 0.92);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-review-drawer-wrap {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-review-rail {
    width: 248px;
    background: rgb(var(--c-surface) / 0.5);
    border-right: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-file {
    padding: 7px 12px;
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-rail-file:hover,
  .mavi-rail-file-active {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-review-file {
    border: 1px solid var(--gp-edge);
    border-radius: var(--gp-r-md);
    overflow: hidden;
    background: rgb(var(--c-surface) / 0.35);
  }
  .mavi-review-file-head {
    padding: 8px 12px;
    background: rgb(var(--c-surface) / 0.95);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-review-hunk + .mavi-review-hunk {
    border-top: 1px solid var(--gp-edge-soft);
  }
  .mavi-review-hunk-head {
    background: rgb(var(--c-surface-hover) / 0.55);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-diff-row,
  .mavi-split-cell {
    line-height: 1.55;
    padding-right: 8px;
    cursor: pointer;
  }
  .mavi-split-right {
    border-left: 1px solid var(--gp-edge-soft);
  }
  .mavi-comment-trigger {
    flex: 0 0 auto;
    width: 1.75em;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    opacity: 0.45;
    padding-top: 3px;
  }
  .mavi-diff-row:hover .mavi-comment-trigger,
  .mavi-split-cell:hover .mavi-comment-trigger,
  .mavi-comment-trigger:focus-visible {
    opacity: 1;
  }
  .mavi-line-num {
    flex: 0 0 auto;
    width: 3.25em;
    padding-right: 0.5em;
    text-align: right;
    user-select: none;
  }
  .mavi-line-sign {
    flex: 0 0 auto;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .mavi-line-add {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .mavi-line-del {
    background-color: rgb(var(--c-danger) / 0.1);
  }
  .mavi-line-selected {
    background-color: rgb(var(--c-accent) / 0.16);
  }
  .mavi-inline-thread,
  .mavi-inline-composer {
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.7);
  }
  .mavi-selection-bar {
    border-top: 1px solid var(--gp-edge-soft);
  }
</style>
