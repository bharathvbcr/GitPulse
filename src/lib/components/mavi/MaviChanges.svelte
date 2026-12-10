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
  import { FileCode2, FilePlus2, FileMinus2, ShieldQuestion, Ban, TriangleAlert, LoaderCircle, ExternalLink, GitCompareArrows, Pencil, PanelRightClose, SendHorizontal, MessageSquare } from "@lucide/svelte";
  import { changedTurns, collectChanges, describeCode, maviHunkToFilePatch, parsePatch, type ChangeScope, type FileChange } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviHunk, ThreadState } from "../../mavi/types";
  import {
    dispatchReviewCommentsToAgent,
    formatReviewCommentsForAgent,
    reviewCommentsStore,
    type ReviewComment,
  } from "../../diff/reviewComments";
  import MaviHunks, { type MaviInlineCommentInput } from "./MaviHunks.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";

  let {
    thread,
    root,
    sessionId,
    threadKey = null,
    isRemote = false,
    focus = $bindable(null),
    turn = $bindable(null),
    onHide,
  }: {
    thread: ThreadState;
    root: string | null;
    sessionId: string | null;
    threadKey?: string | null;
    isRemote?: boolean;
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
   * Patches of unattributed files, read on demand. Keyed by session, path and
   * the last turn that moved the file, so a later turn reads it again.
   */
  let fetched = $state<Record<string, { hunks: MaviHunk[]; binary: boolean; truncated: boolean } | { error: string } | "loading">>({});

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

  async function loadPatch(change: FileChange, force = false) {
    const key = patchKey(change);
    if (!sessionId || (!force && fetched[key] !== undefined)) return;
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

  // An unattributed file opened from anywhere (a click, the timeline) reads its patch.
  $effect(() => {
    const target = focus;
    if (!target) return;
    const change = changes.find((c) => c.path === target);
    if (change && !change.attributed) untrack(() => void loadPatch(change));
  });

  function split(path: string): { dir: string; name: string } {
    const at = path.lastIndexOf("/");
    return at < 0 ? { dir: "", name: path } : { dir: path.slice(0, at + 1), name: path.slice(at + 1) };
  }

  let canOpen = $derived(Boolean(root));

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

  const STATE_LABEL: Record<FileChange["latestState"], string> = {
    proposed: "Waiting for you",
    applying: "Applying",
    applied: "",
    denied: "Denied",
    failed: "Failed",
    not_applied: "Not applied",
    moved: "",
  };

  let reviewScopeKey = $derived(threadKey ? `mavi:${threadKey}` : null);
  let threadComments = $derived<ReviewComment[]>(
    reviewScopeKey ? ($reviewCommentsStore[reviewScopeKey] ?? []) : [],
  );
  let sendingComments = $state(false);

  let keptByGroup = $state<Record<string, Set<number>>>({});
  let revertedByGroup = $state<Record<string, Set<number>>>({});
  let revertingTarget = $state<{ groupKey: string; hunkIndex: number } | null>(null);
  let revertError = $state<Record<string, string>>({});

  let revertDisabled = $derived(isRemote || !sessionId);
  let revertDisabledReason = $derived(
    isRemote
      ? "Reverting hunks in a remote SSH session is not supported."
      : !sessionId
        ? "Resume this thread to revert hunks."
        : "",
  );

  function commentsForFile(path: string): ReviewComment[] {
    return threadComments.filter((c) => c.filePath === path);
  }

  function addInlineComment(filePath: string, input: MaviInlineCommentInput): void {
    if (!reviewScopeKey) return;
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      filePath,
      startLine: input.startLine,
      endLine: input.endLine,
      side: input.side,
      snippet: input.snippet,
      note: input.note,
    });
  }

  function removeInlineComment(id: string): void {
    if (!reviewScopeKey) return;
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendCommentsToThread(): Promise<void> {
    if (!reviewScopeKey || !threadKey || threadComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      let pendingSend: Promise<void> | null = null;
      const res = await dispatchReviewCommentsToAgent(
        threadComments,
        { target: "mavi", label: "Mavi changes" },
        {
          sendToTerminal: async () => false,
          sendToMavi: (text) => {
            pendingSend = maviStore.send(threadKey, text);
          },
        },
      );
      if (pendingSend) await pendingSend;
      if (res.sent) {
        reviewCommentsStore.clearScope(reviewScopeKey);
        toastStore.success("Sent review comments to thread.");
      }
    } catch (err) {
      toastStore.error(err instanceof Error ? err.message : String(err));
    } finally {
      sendingComments = false;
    }
  }

  function insertCommentsIntoDraft(): void {
    if (!reviewScopeKey || !threadKey || threadComments.length === 0) return;
    const formatted = formatReviewCommentsForAgent(threadComments, { label: "Mavi changes" });
    if (!formatted) return;
    const existing = maviStore.drafts[threadKey]?.trim();
    const next = existing ? `${existing}\n\n${formatted}` : formatted;
    maviStore.setDraft(threadKey, next);
    reviewCommentsStore.clearScope(reviewScopeKey);
  }

  function clearThreadComments(): void {
    if (!reviewScopeKey) return;
    reviewCommentsStore.clearScope(reviewScopeKey);
  }

  function toggleKeepHunk(groupKey: string, hunkIndex: number): void {
    const next = new Set(keptByGroup[groupKey] ?? []);
    if (next.has(hunkIndex)) next.delete(hunkIndex);
    else next.add(hunkIndex);
    keptByGroup = { ...keptByGroup, [groupKey]: next };
  }

  async function revertHunk(
    change: FileChange,
    groupKey: string,
    hunkIndex: number,
    hunk: MaviHunk,
  ): Promise<void> {
    if (!sessionId || isRemote || revertingTarget) return;
    revertingTarget = { groupKey, hunkIndex };
    const { [change.path]: _, ...restErrors } = revertError;
    revertError = restErrors;
    try {
      const filePatch = maviHunkToFilePatch(change.path, hunk);
      await maviClient.revertHunk(sessionId, filePatch);
      const nextReverted = new Set(revertedByGroup[groupKey] ?? []);
      nextReverted.add(hunkIndex);
      revertedByGroup = { ...revertedByGroup, [groupKey]: nextReverted };
      await loadPatch(change, true);
      toastStore.success(`Reverted hunk in ${change.path}`);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      revertError = { ...revertError, [change.path]: msg };
      toastStore.error(msg);
    } finally {
      revertingTarget = null;
    }
  }
</script>

<aside class="mavi-changes flex flex-col min-h-0 h-full" aria-label="Changes">
  <header class="mavi-changes-head flex items-center gap-2">
    <span class="text-xs font-medium text-textPrimary">Changes</span>
    {#if changes.length}
      <span class="gp-chip" data-kind="count" data-tone="neutral">{changes.length}</span>
      {#if totals.added || totals.removed}
        <span class="text-meta tabular-nums">{#if totals.added}<span class="text-ok">+{totals.added}</span>{/if} {#if totals.removed}<span class="text-danger">−{totals.removed}</span>{/if}</span>
      {/if}
    {/if}
    <span class="ml-auto"></span>
    <div class="gp-segmented" role="group" aria-label="Scope">
      <button class="gp-seg-btn" data-active={!wholeThread} onclick={() => (wholeThread = false)}>Turn</button>
      <button class="gp-seg-btn" data-active={wholeThread} onclick={() => (wholeThread = true)}>Thread</button>
    </div>
    <button class="gp-icon-btn" aria-label="Hide changes" title="Hide changes" onclick={onHide}>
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
            {#if commentsForFile(change.path).length > 0}
              <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title="Anchored review comments">
                <MessageSquare size={10} aria-hidden="true" /> {commentsForFile(change.path).length}
              </span>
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
            {@const fileComments = commentsForFile(change.path)}
            <div class="mavi-file-body">
              {#if revertError[change.path]}
                <p class="gp-notice text-meta mb-2" data-tone="danger" role="alert">{revertError[change.path]}</p>
              {/if}
              {#if change.attributed}
                {#each change.edits as edit (edit.toolId)}
                  {@const groupKey = `edit:${change.path}:${edit.toolId}`}
                  {@const canAct = edit.state === "applied" && !edit.fromInput}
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
                      filePath={change.path}
                      comments={fileComments}
                      onAddComment={reviewScopeKey && !edit.fromInput ? (input) => addInlineComment(change.path, input) : undefined}
                      onRemoveComment={reviewScopeKey ? removeInlineComment : undefined}
                      hunkActions={canAct}
                      {revertDisabled}
                      {revertDisabledReason}
                      keptHunks={keptByGroup[groupKey]}
                      revertedHunks={revertedByGroup[groupKey]}
                      revertingHunk={revertingTarget?.groupKey === groupKey ? revertingTarget.hunkIndex : null}
                      onToggleKeep={canAct ? (idx) => toggleKeepHunk(groupKey, idx) : undefined}
                      onRevertHunk={canAct ? (idx, hunk) => void revertHunk(change, groupKey, idx, hunk) : undefined}
                    />
                  {:else}
                    <p class="text-meta text-textMuted">No line changes were reported for this call.</p>
                  {/if}
                {/each}
              {:else}
                {@const patch = fetched[patchKey(change)]}
                {@const groupKey = `patch:${patchKey(change)}`}
                <p class="text-micro text-textMuted mt-2 mb-1.5">Changed during this turn outside the agent's edit tools: a command it ran, a formatter, or another program. Shown against HEAD.</p>
                {#if patch === "loading" || patch === undefined}
                  <p class="text-meta text-textMuted">Reading the change…</p>
                {:else if "error" in patch}
                  <p class="text-meta text-danger" role="alert">{patch.error}</p>
                {:else if patch.binary}
                  <p class="text-meta text-textMuted">A binary file changed.</p>
                {:else if patch.hunks.length === 0}
                  <p class="text-meta text-textMuted">{change.code?.trim() ? "No textual difference against HEAD." : "The file matches HEAD again."}</p>
                {:else}
                  <MaviHunks
                    hunks={patch.hunks}
                    maxLines={400}
                    filePath={change.path}
                    comments={fileComments}
                    onAddComment={reviewScopeKey ? (input) => addInlineComment(change.path, input) : undefined}
                    onRemoveComment={reviewScopeKey ? removeInlineComment : undefined}
                    hunkActions={true}
                    {revertDisabled}
                    {revertDisabledReason}
                    keptHunks={keptByGroup[groupKey]}
                    revertedHunks={revertedByGroup[groupKey]}
                    revertingHunk={revertingTarget?.groupKey === groupKey ? revertingTarget.hunkIndex : null}
                    onToggleKeep={(idx) => toggleKeepHunk(groupKey, idx)}
                    onRevertHunk={(idx, hunk) => void revertHunk(change, groupKey, idx, hunk)}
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
                </div>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  </div>

  {#if threadComments.length > 0}
    <div class="mavi-review-bar shrink-0 flex flex-wrap items-center gap-1.5" data-testid="mavi-review-bar">
      <span class="gp-chip" data-kind="count" data-tone="accent" data-testid="mavi-review-count">
        {threadComments.length} comment{threadComments.length === 1 ? "" : "s"}
      </span>
      <span class="ml-auto"></span>
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-review-clear"
        onclick={clearThreadComments}
      >
        Clear
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={!threadKey}
        data-testid="mavi-review-insert-draft"
        onclick={insertCommentsIntoDraft}
      >
        Insert into draft
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={!threadKey || !sessionId || sendingComments}
        data-testid="mavi-review-send"
        onclick={() => void sendCommentsToThread()}
      >
        <SendHorizontal size={11} aria-hidden="true" /> {sendingComments ? "Sending…" : "Send to thread"}
      </button>
    </div>
  {/if}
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
  .mavi-review-bar {
    padding: 8px 12px;
    background: rgb(var(--c-surface) / 0.95);
    border-top: 1px solid var(--gp-edge);
  }
</style>
