<script lang="ts">
  /**
   * What the thread changed, beside the conversation. A turn at a time by
   * default (the newest that changed anything, or the one picked from a turn
   * footer), or the whole thread.
   *
   * Each file says where its change came from: an edit the agent is asking to
   * make (proposed, shown before it lands), one it made with its own tools
   * (applied, with the exact hunks it reported, per call), or a path that
   * moved during the turn without any edit tool naming it ("Other changes"),
   * whose patch against HEAD is read only when opened. Nothing here claims a
   * shell or editor change was the agent's.
   */
  import { untrack } from "svelte";
  import {
    FileCode2,
    FilePlus2,
    FileMinus2,
    ShieldQuestion,
    Ban,
    TriangleAlert,
    LoaderCircle,
    ExternalLink,
    GitCompareArrows,
    Pencil,
    PanelRightClose,
    Trash2,
  } from "@lucide/svelte";
  import {
    buildFilePatchFromMaviHunk,
    changedTurns,
    collectChanges,
    commentsOverlappingHunk,
    describeCode,
    parsePatch,
    type ChangeScope,
    type FileChange,
  } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviHunk, ThreadState } from "../../mavi/types";
  import MaviHunks, { type MaviCommentDraft } from "./MaviHunks.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { askConfirm } from "../../stores/modalStore";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { toastStore } from "../../stores/toastStore";
  import {
    formatReviewCommentsForAgent,
    reviewCommentsStore,
    type ReviewComment,
  } from "../../diff/reviewComments";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";

  let {
    thread,
    root,
    sessionId,
    threadKey = null,
    focus = $bindable(null),
    turn = $bindable(null),
    onHide,
  }: {
    thread: ThreadState;
    root: string | null;
    sessionId: string | null;
    /** Active Mavi thread key used to scope inline review comments and send them back to the thread. */
    threadKey?: string | null;
    /** The file expanded; set from a chip in the timeline. */
    focus?: string | null;
    /** The turn shown; null follows the newest turn that changed anything. */
    turn?: number | null;
    onHide: () => void;
  } = $props();

  let wholeThread = $state(false);
  let turns = $derived(changedTurns(thread));
  let shownTurn = $derived(turn ?? turns[0] ?? thread.turn);
  let scope = $derived<ChangeScope>(wholeThread ? { kind: "thread" } : { kind: "turn", turn: shownTurn });
  let changes = $derived(collectChanges(thread, root, scope));
  let totals = $derived({
    added: changes.reduce((n, c) => n + c.added, 0),
    removed: changes.reduce((n, c) => n + c.removed, 0),
  });
  let turnFiles = $derived(wholeThread ? null : thread.turnFiles[shownTurn] ?? null);
  let liveTurn = $derived(!wholeThread && shownTurn === thread.turn && !thread.items.some((i) => i.kind === "turn_end" && i.turn === thread.turn));

  /**
   * Patches read on demand from the worktree against HEAD. Keyed by session,
   * path and the last turn that moved the file, so a later turn reads it again.
   */
  let fetched = $state<Record<string, { hunks: MaviHunk[]; binary: boolean; truncated: boolean } | { error: string } | "loading">>({});
  /**
   * Attributed files that have had a hunk reverted or been discarded in this
   * session view, mapped to the turn number at revert time so we show the live
   * worktree diff until a newer turn edits the file again.
   */
  let liveDiffAfterRevert = $state<Record<string, number>>({});
  let revertErrors = $state<Record<string, string>>({});
  let revertingKey = $state<string | null>(null);
  let revertingIndex = $state<number | null>(null);
  let discardingPath = $state<string | null>(null);
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(threadKey ? `mavi:${threadKey}` : null);
  const threadComments = $derived<ReviewComment[]>(
    reviewScopeKey ? ($reviewCommentsStore[reviewScopeKey] ?? []) : [],
  );
  const commentsByFile = $derived.by(() => {
    const grouped = new Map<string, ReviewComment[]>();
    for (const comment of threadComments) {
      const list = grouped.get(comment.filePath);
      if (list) list.push(comment);
      else grouped.set(comment.filePath, [comment]);
    }
    return grouped;
  });

  $effect(() => {
    // A new focus from the timeline opens that file and the turn it is in.
    const target = focus;
    if (!target) return;
    untrack(() => {
      const change = collectChanges(thread, root, { kind: "thread" }).find((c) => c.path === target);
      if (change && !wholeThread && !change.turns.includes(shownTurn)) turn = change.turns[change.turns.length - 1] ?? null;
    });
  });

  function patchKey(change: FileChange): string {
    return `${sessionId ?? ""}:${change.path}:${change.turns[change.turns.length - 1] ?? 0}`;
  }

  function showingLiveDiff(change: FileChange): boolean {
    const revertedTurn = liveDiffAfterRevert[change.path];
    if (revertedTurn === undefined) return false;
    const latestTurn = change.turns[change.turns.length - 1] ?? 0;
    return latestTurn <= revertedTurn;
  }

  function invalidateCachedPatch(filePath: string) {
    const next: typeof fetched = {};
    const prefix = `${sessionId ?? ""}:${filePath}:`;
    for (const [k, v] of Object.entries(fetched)) {
      if (!k.startsWith(prefix)) next[k] = v;
    }
    fetched = next;
  }

  async function loadPatch(change: FileChange, force = false) {
    const key = patchKey(change);
    if (!sessionId) return;
    if (!force && fetched[key] !== undefined) return;
    fetched[key] = "loading";
    try {
      const diff = await maviClient.fileDiff(sessionId, change.path);
      const parsed = parsePatch(diff.patch);
      fetched[key] = { ...parsed, truncated: diff.truncated };
    } catch (e) {
      fetched[key] = { error: e instanceof Error ? e.message : String(e) };
    }
  }

  function toggle(change: FileChange) {
    focus = focus === change.path ? null : change.path;
  }

  // An unattributed file (or an attributed file switched to live diff after revert) reads its patch.
  $effect(() => {
    const target = focus;
    if (!target) return;
    const change = changes.find((c) => c.path === target);
    if (change && (!change.attributed || showingLiveDiff(change))) {
      untrack(() => void loadPatch(change));
    }
  });

  function split(path: string): { dir: string; name: string } {
    const at = path.lastIndexOf("/");
    return at < 0 ? { dir: "", name: path } : { dir: path.slice(0, at + 1), name: path.slice(at + 1) };
  }

  let canOpen = $derived(Boolean(root));

  function canDiscardFile(change: FileChange): boolean {
    if (!canOpen) return false;
    if (!change.attributed) return true;
    return change.edits.some((e) => !e.fromInput && (e.state === "applied" || e.state === "applying"));
  }

  function firstChangedLine(change: FileChange): number | undefined {
    const editHunk = change.edits.flatMap((e) => (e.fromInput ? [] : e.hunks))[0];
    if (editHunk && editHunk.newStart > 0) return editHunk.newStart;
    const anyEditHunk = change.edits.flatMap((e) => e.hunks)[0];
    if (anyEditHunk && anyEditHunk.newStart > 0) return anyEditHunk.newStart;
    const fetchedPatch = fetched[patchKey(change)];
    if (fetchedPatch && typeof fetchedPatch === "object" && "hunks" in fetchedPatch) {
      const h = fetchedPatch.hunks[0];
      if (h && h.newStart > 0) return h.newStart;
    }
    return undefined;
  }

  async function ensureChangeRepoOpen(): Promise<boolean> {
    if (!root) return false;
    const normalizedRoot = root.replace(/\/+$/, "");
    const normalizedCurrent = ($currentRepoPath ?? "").replace(/\/+$/, "");
    if (normalizedRoot === normalizedCurrent) return true;
    return await repoStore.openRepo(root);
  }

  async function openInExplorer(change: FileChange) {
    if (!(await ensureChangeRepoOpen())) return;
    const line = firstChangedLine(change);
    if (line && line > 0) requestReveal(change.path, line, null);
    repoStore.selectFilePath(change.path);
    repoStore.setActiveTab("code", "explorer");
  }

  async function openInDiff(change: FileChange) {
    if (!(await ensureChangeRepoOpen())) return;
    await repoStore.selectFileDiff(change.path, false);
    repoStore.setActiveTab("history", "diff");
  }

  async function openChangeInEditor(change: FileChange) {
    if (!root) return;
    const line = firstChangedLine(change);
    try {
      await openInPreferredEditor(root, change.path, { line });
    } catch (err) {
      reportEditorFailure(err);
    }
  }

  function addComment(filePath: string, draft: MaviCommentDraft) {
    if (!reviewScopeKey) return;
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      filePath,
      startLine: draft.startLine,
      endLine: draft.endLine,
      side: draft.side,
      snippet: draft.snippet,
      note: draft.note,
    });
  }

  function updateComment(id: string, note: string) {
    if (!reviewScopeKey) return;
    reviewCommentsStore.update(reviewScopeKey, id, note);
  }

  function deleteComment(id: string) {
    if (!reviewScopeKey) return;
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  function clearFileComments(filePath: string) {
    if (!reviewScopeKey) return;
    const toRemove = threadComments.filter((c) => c.filePath === filePath);
    for (const c of toRemove) reviewCommentsStore.remove(reviewScopeKey, c.id);
  }

  async function sendComments() {
    if (!threadKey || !reviewScopeKey || threadComments.length === 0 || sendingComments) return;
    const count = threadComments.length;
    const formatted = formatReviewCommentsForAgent(threadComments);
    if (!formatted) return;

    sendingComments = true;
    try {
      const summary = sessionId ? maviStore.summaries[sessionId] : undefined;
      const willQueue = Boolean(summary && (summary.phase === "working" || summary.phase === "approval"));
      await maviStore.send(threadKey, formatted);
      reviewCommentsStore.clearScope(reviewScopeKey);
      toastStore.success(
        willQueue
          ? `Queued ${count} review ${count === 1 ? "comment" : "comments"} for the next turn`
          : `Sent ${count} review ${count === 1 ? "comment" : "comments"} to Mavi`,
      );
    } catch (err) {
      toastStore.error(err instanceof Error ? err.message : String(err));
    } finally {
      sendingComments = false;
    }
  }

  function clearRevertError(filePath: string) {
    if (!(filePath in revertErrors)) return;
    const next = { ...revertErrors };
    delete next[filePath];
    revertErrors = next;
  }

  async function revertHunk(
    change: FileChange,
    hunk: MaviHunk,
    hunkIndex: number,
    ownerKey: string,
    isNewFile: boolean,
  ) {
    if (!root) return;
    const filePatch = buildFilePatchFromMaviHunk(change.path, hunk, { isNewFile });
    if (!filePatch) return;

    // Resolve the worktree target before prompting so the mutation lands on
    // the thread's repository even if the active tab changes while confirming.
    const target = await repoStore.targetForPath(root);
    if (!target) {
      revertErrors = {
        ...revertErrors,
        [change.path]: "Couldn't resolve the thread's working tree for this revert.",
      };
      return;
    }

    const confirmed = await askConfirm({
      title: "Revert hunk",
      message: `Revert this hunk in ${change.path}? Other changes in the file will be kept. This cannot be undone.`,
      confirmLabel: "Revert hunk",
      destructive: true,
    });
    if (!confirmed) return;

    clearRevertError(change.path);
    revertingKey = ownerKey;
    revertingIndex = hunkIndex;
    try {
      const outcome = await repoStore.discardSelectivePatch(filePatch, target);
      if (!outcome.ok) {
        const message =
          outcome.error ||
          "This hunk no longer applies cleanly to the working tree. Open the file in Diff or discard the whole file instead.";
        revertErrors = { ...revertErrors, [change.path]: message };
        return;
      }

      // Clear stale review comments anchored to lines in the reverted hunk.
      if (reviewScopeKey) {
        for (const stale of commentsOverlappingHunk(threadComments, change.path, hunk)) {
          reviewCommentsStore.remove(reviewScopeKey, stale.id);
        }
      }

      // Invalidate cached patches for this file and switch to the live diff
      // against HEAD so the panel immediately reflects the remaining changes.
      invalidateCachedPatch(change.path);
      liveDiffAfterRevert = {
        ...liveDiffAfterRevert,
        [change.path]: change.turns[change.turns.length - 1] ?? shownTurn,
      };
      void loadPatch(change, true);
      toastStore.success(`Reverted hunk in ${change.path}`);
    } finally {
      revertingKey = null;
      revertingIndex = null;
    }
  }

  async function discardFile(change: FileChange) {
    if (!root) return;
    const target = await repoStore.targetForPath(root);
    if (!target) {
      revertErrors = {
        ...revertErrors,
        [change.path]: "Couldn't resolve the thread's working tree for this discard.",
      };
      return;
    }

    const confirmed = await askConfirm({
      title: "Discard file",
      message: `Discard all uncommitted changes to ${change.path}? Tracked files will be restored and untracked files will be removed. This cannot be undone.`,
      confirmLabel: "Discard file",
      destructive: true,
    });
    if (!confirmed) return;

    clearRevertError(change.path);
    discardingPath = change.path;
    try {
      const outcome = await repoStore.discardChanges(change.path, target);
      if (!outcome.ok) {
        reportFailure(outcome, "Couldn't discard file changes");
        revertErrors = {
          ...revertErrors,
          [change.path]: outcome.error || "Couldn't discard file changes.",
        };
        return;
      }

      clearFileComments(change.path);
      invalidateCachedPatch(change.path);
      liveDiffAfterRevert = {
        ...liveDiffAfterRevert,
        [change.path]: change.turns[change.turns.length - 1] ?? shownTurn,
      };
      void loadPatch(change, true);
      toastStore.success(`Discarded changes to ${change.path}`);
    } finally {
      discardingPath = null;
    }
  }

  const PROPOSED_DISABLED_REASON =
    "This edit is not applied yet. Line comments and hunk revert are available once applied.";

  const STATE_LABEL: Record<FileChange["latestState"], string> = {
    proposed: "Waiting for you",
    applying: "Applying",
    applied: "",
    denied: "Denied",
    failed: "Failed",
    not_applied: "Not applied",
    moved: "",
  };
</script>

<aside class="mavi-changes flex flex-col min-h-0 h-full" aria-label="Changes">
  <header class="mavi-changes-head flex flex-wrap items-center gap-x-2 gap-y-1.5">
    <span class="text-xs font-medium text-textPrimary">Changes</span>
    {#if changes.length}
      <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">{changes.length}</span>
      {#if totals.added || totals.removed}
        <span class="text-meta tabular-nums whitespace-nowrap shrink-0">{#if totals.added}<span class="text-ok">+{totals.added}</span>{/if} {#if totals.removed}<span class="text-danger">−{totals.removed}</span>{/if}</span>
      {/if}
    {/if}
    <span class="ml-auto"></span>
    {#if threadKey && threadComments.length > 0}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        data-testid="mavi-send-comments"
        disabled={sendingComments}
        onclick={() => void sendComments()}
      >
        {sendingComments
          ? "Sending…"
          : `Send ${threadComments.length} ${threadComments.length === 1 ? "comment" : "comments"}`}
      </button>
    {/if}
    <div class="gp-segmented shrink-0" role="group" aria-label="Scope">
      <button class="gp-seg-btn" data-active={!wholeThread} onclick={() => (wholeThread = false)}>Turn</button>
      <button class="gp-seg-btn" data-active={wholeThread} onclick={() => (wholeThread = true)}>Thread</button>
    </div>
    <button class="gp-icon-btn shrink-0" aria-label="Hide changes" title="Hide changes" onclick={onHide}>
      <PanelRightClose size={14} aria-hidden="true" />
    </button>
  </header>

  {#if !wholeThread && turns.length > 1}
    <div class="mavi-turns flex gap-1.5 overflow-x-auto" role="group" aria-label="Turn">
      {#each [...turns].reverse() as t (t)}
        <button class="gp-chip shrink-0" data-tone={t === shownTurn ? "accent" : "neutral"} onclick={() => (turn = t)}>Turn {t}</button>
      {/each}
    </div>
  {/if}

  <div class="flex-1 min-h-0 overflow-y-auto mavi-changes-body">
    {#if liveTurn && changes.length}
      <p class="text-micro text-textMuted px-3 pt-2.5 pb-1" aria-live="polite">Live: edits appear as the agent makes them; other changes are listed when the turn ends.</p>
    {/if}
    {#if turnFiles && !turnFiles.available}
      <p class="gp-notice text-meta mx-3 mt-2" data-tone="unknown">
        {thread.turnFiles[shownTurn]?.reason ?? "Changes made outside the agent's edit tools were not tracked for this turn."}
      </p>
    {:else if turnFiles?.partial}
      <p class="gp-notice text-meta mx-3 mt-2" data-tone="warn">The worktree had too many changed paths to compare in full; this list may be incomplete.</p>
    {/if}

    {#if changes.length === 0}
      <p class="text-xs text-textMuted px-3 py-6 text-center">
        {wholeThread ? "Nothing changed in this thread yet." : liveTurn ? "Nothing changed yet in this turn." : "This turn changed no files."}
      </p>
    {/if}

    <ul>
      {#each changes as change (change.path)}
        {@const parts = split(change.path)}
        {@const open = focus === change.path}
        {@const fileComments = commentsByFile.get(change.path) ?? []}
        {@const useLiveDiff = !change.attributed || showingLiveDiff(change)}
        <li class="mavi-file" class:mavi-file-open={open}>
          <button class="mavi-file-row flex items-center gap-2 w-full text-left" data-path={change.path} aria-expanded={open} onclick={() => toggle(change)}>
            {#if change.latestState === "proposed"}
              <ShieldQuestion size={13} class="text-warn shrink-0" aria-hidden="true" />
            {:else if change.latestState === "applying"}
              <LoaderCircle size={13} class="text-accent shrink-0 animate-spin" aria-hidden="true" />
            {:else if change.latestState === "denied" || change.latestState === "not_applied"}
              <Ban size={13} class="text-textMuted shrink-0" aria-hidden="true" />
            {:else if change.latestState === "failed"}
              <TriangleAlert size={13} class="text-danger shrink-0" aria-hidden="true" />
            {:else if change.code?.includes("?") || change.edits.some((e) => e.toolName === "Write" && e.hunks[0]?.oldLines === 0)}
              <FilePlus2 size={13} class="text-ok shrink-0" aria-hidden="true" />
            {:else if change.code?.includes("D")}
              <FileMinus2 size={13} class="text-danger shrink-0" aria-hidden="true" />
            {:else}
              <FileCode2 size={13} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span class="min-w-0 flex-1 truncate text-xs">
              <span class="text-textMuted">{parts.dir}</span><span class="text-textPrimary font-medium">{parts.name}</span>
            </span>
            {#if fileComments.length > 0}
              <span
                class="gp-chip shrink-0"
                data-kind="count"
                data-tone="accent"
                title={`${fileComments.length} pending review ${fileComments.length === 1 ? "comment" : "comments"}`}
              >{fileComments.length}</span>
            {/if}
            {#if STATE_LABEL[change.latestState]}
              <span class="text-micro shrink-0" class:text-warn={change.latestState === "proposed"} class:text-textMuted={change.latestState !== "proposed"}>{STATE_LABEL[change.latestState]}</span>
            {/if}
            {#if change.attributed}
              {#if change.added || change.removed}
                <span class="text-meta tabular-nums shrink-0">{#if change.added}<span class="text-ok">+{change.added}</span>{/if} {#if change.removed}<span class="text-danger">−{change.removed}</span>{/if}</span>
              {/if}
            {:else}
              <span class="gp-chip shrink-0" data-tone="unknown" title="Changed during this turn, but no agent edit names it">Other · {describeCode(change.code)}</span>
            {/if}
          </button>
          {#if open}
            <div class="mavi-file-body">
              {#if revertErrors[change.path]}
                <div class="gp-notice text-meta mb-2 flex flex-col gap-2" data-tone="danger" role="alert" data-testid="mavi-revert-error">
                  <span>{revertErrors[change.path]}</span>
                  <div class="flex flex-wrap items-center gap-1.5">
                    {#if canOpen}
                      <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => void openInDiff(change)}>
                        <GitCompareArrows size={11} aria-hidden="true" /> Open in Diff
                      </button>
                      {#if canDiscardFile(change)}
                        <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => void discardFile(change)}>
                          <Trash2 size={11} aria-hidden="true" /> Discard file
                        </button>
                      {/if}
                    {/if}
                    <button type="button" class="gp-btn ml-auto" data-variant="ghost" data-size="sm" onclick={() => clearRevertError(change.path)}>
                      Dismiss
                    </button>
                  </div>
                </div>
              {/if}

              {#if !useLiveDiff}
                {#each change.edits as edit (edit.toolId)}
                  {@const appliedEdit = !edit.fromInput && edit.state === "applied"}
                  <div class="text-micro text-textMuted mb-1.5 mt-2.5 flex items-center gap-1.5">
                    <span class="font-medium text-textPrimary">{edit.toolName}</span>
                    {#if wholeThread}<span>· turn {edit.turn}</span>{/if}
                    <span>· {edit.state === "proposed" ? "proposed, waiting for you" : edit.state === "applying" ? "being applied" : edit.state === "not_applied" ? "not applied" : edit.state}</span>
                  </div>
                  {#if edit.hunks.length}
                    <MaviHunks
                      hunks={edit.hunks}
                      numbered={!edit.fromInput}
                      maxLines={400}
                      interactive={appliedEdit && Boolean(threadKey)}
                      canRevert={appliedEdit && Boolean(root)}
                      revertingHunkIndex={revertingKey === edit.toolId ? revertingIndex : null}
                      disabledReason={edit.fromInput ? PROPOSED_DISABLED_REASON : null}
                      comments={appliedEdit ? fileComments : []}
                      onSaveComment={(draft) => addComment(change.path, draft)}
                      onUpdateComment={updateComment}
                      onDeleteComment={deleteComment}
                      onRevertHunk={(hunk, idx) =>
                        void revertHunk(
                          change,
                          hunk,
                          idx,
                          edit.toolId,
                          edit.toolName === "Write" && hunk.oldStart === 0 && hunk.oldLines === 0,
                        )}
                    />
                  {:else}
                    <p class="text-meta text-textMuted">No line changes were reported for this call.</p>
                  {/if}
                {/each}
              {:else}
                {@const patch = fetched[patchKey(change)]}
                {#if !change.attributed}
                  <p class="text-micro text-textMuted mt-2 mb-1.5">Changed during this turn outside the agent's edit tools: a command it ran, a formatter, or another program. Shown against HEAD.</p>
                {:else}
                  <p class="text-micro text-textMuted mt-2 mb-1.5">Showing current working tree diff against HEAD after revert.</p>
                {/if}
                {#if patch === "loading" || patch === undefined}
                  <p class="text-meta text-textMuted">Reading the change…</p>
                {:else if "error" in patch}
                  <p class="text-meta text-danger" role="alert">{patch.error}</p>
                {:else if patch.binary}
                  <p class="text-meta text-textMuted">A binary file changed.</p>
                {:else if patch.hunks.length === 0}
                  <p class="text-meta text-textMuted">{change.code?.trim() && !showingLiveDiff(change) ? "No textual difference against HEAD." : "The file matches HEAD again."}</p>
                {:else}
                  <MaviHunks
                    hunks={patch.hunks}
                    maxLines={400}
                    interactive={Boolean(threadKey)}
                    canRevert={Boolean(root)}
                    revertingHunkIndex={revertingKey === patchKey(change) ? revertingIndex : null}
                    comments={fileComments}
                    onSaveComment={(draft) => addComment(change.path, draft)}
                    onUpdateComment={updateComment}
                    onDeleteComment={deleteComment}
                    onRevertHunk={(hunk, idx) =>
                      void revertHunk(
                        change,
                        hunk,
                        idx,
                        patchKey(change),
                        change.code?.includes("?") ?? false,
                      )}
                  />
                  {#if patch.truncated}<p class="text-micro text-textMuted mt-1.5">The patch was cut at 256 KiB.</p>{/if}
                {/if}
              {/if}
              {#if canOpen}
                <div class="mt-2.5 flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="mavi-change-open-explorer"
                    onclick={() => void openInExplorer(change)}
                  >
                    <ExternalLink size={11} aria-hidden="true" /> Open in Explorer
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="mavi-change-open-diff"
                    onclick={() => void openInDiff(change)}
                  >
                    <GitCompareArrows size={11} aria-hidden="true" /> Open in Diff
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="mavi-change-open-editor"
                    onclick={() => void openChangeInEditor(change)}
                  >
                    <Pencil size={11} aria-hidden="true" /> Open in editor
                  </button>
                  {#if canDiscardFile(change)}
                    <button
                      type="button"
                      class="gp-btn text-danger ml-auto"
                      data-variant="ghost"
                      data-size="sm"
                      data-testid="mavi-change-discard-file"
                      disabled={discardingPath === change.path}
                      onclick={() => void discardFile(change)}
                    >
                      <Trash2 size={11} aria-hidden="true" />
                      {discardingPath === change.path ? "Discarding…" : "Discard file"}
                    </button>
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  </div>
</aside>

<style>
  .mavi-changes {
    background: rgb(var(--c-surface) / 0.5);
  }
  .mavi-changes-head {
    min-height: 44px;
    padding: 6px 10px 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-turns {
    padding: 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-changes-body {
    padding-bottom: 12px;
  }
  .mavi-file-row {
    padding: 7px 12px;
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-file-row:hover {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-file-open > .mavi-file-row {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-file-body {
    padding: 4px 12px 12px 33px;
  }
</style>
