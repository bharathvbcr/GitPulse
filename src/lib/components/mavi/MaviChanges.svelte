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
   *
   * On applied hunks, developers can anchor inline review comments and dispatch
   * them directly into the active Mavi thread. On local worktrees, developers
   * can also restore turn checkpoints (with pre-restore undo snapshots) and
   * stage, unstage, discard, and commit directly against the thread `root`
   * without switching repository tabs.
   */
  import { untrack } from "svelte";
  import {
    Ban,
    Check,
    ExternalLink,
    FileCode2,
    FileMinus2,
    FilePlus2,
    GitCommitHorizontal,
    GitCompareArrows,
    History,
    LoaderCircle,
    MessageSquare,
    PanelRightClose,
    Pencil,
    RotateCcw,
    Send,
    ShieldQuestion,
    Trash2,
    TriangleAlert,
    Undo2,
    X,
  } from "@lucide/svelte";
  import { changedTurns, collectChanges, describeCode, parsePatch, type ChangeScope, type FileChange } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import {
    commitWorktree,
    discardWorktreeFile,
    fetchWorktreeStatus,
    isDirtyWorktreeRestoreError,
    stageWorktreeFile,
    stageWorktreeHunk,
    undoTurnRestoreSnapshot,
    unstageWorktreeFile,
  } from "../../mavi/gitLanding";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviHunk, ThreadState } from "../../mavi/types";
  import {
    formatReviewCommentsForAgent,
    reviewCommentsStore,
    type ReviewComment,
    type ReviewCommentSide,
  } from "../../diff/reviewComments";
  import { restoreTurnCheckpoint } from "../../diff/turnCheckpoints";
  import { ipcErrorKind } from "../../ipc/invoke";
  import type { FileStatus } from "../../repos/storeTypes";
  import { askConfirm } from "../../stores/modalStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    thread,
    root,
    sessionId,
    threadKey = "",
    isRemote = false,
    focus = $bindable(null),
    turn = $bindable(null),
    onHide,
  }: {
    thread: ThreadState;
    root: string | null;
    sessionId: string | null;
    threadKey?: string;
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

  let canUseLocalGit = $derived(!isRemote && Boolean(root));
  let shownTurnCheckpoint = $derived(!wholeThread ? (thread.turnCheckpoints?.[shownTurn] ?? null) : null);
  let canRestoreTurn = $derived(canUseLocalGit && Boolean(shownTurnCheckpoint?.refName));

  // Thread + worktree scoped review comments queue.
  let reviewScopeKey = $derived(`mavi:${threadKey || sessionId || "thread"}:${root ?? "remote"}`);
  let queuedComments = $derived<ReviewComment[]>($reviewCommentsStore[reviewScopeKey] ?? []);
  let editingCommentId = $state<string | null>(null);
  let editingCommentDraft = $state("");
  let sendingComments = $state(false);

  // Direct worktree Git landing state (never opens a new repo tab).
  let worktreeStatuses = $state<FileStatus[]>([]);
  let busyFile = $state<string | null>(null);
  let stagingHunkKey = $state<string | null>(null);
  let restoringTurn = $state(false);
  let gitError = $state<string | null>(null);

  // Compact commit footer state.
  let commitMessage = $state("");
  let committing = $state(false);
  let commitError = $state<{ kind: string; message: string } | null>(null);

  let stagedPaths = $derived(new Set(worktreeStatuses.filter((s) => s.is_staged).map((s) => s.path)));
  let unstagedPaths = $derived(new Set(worktreeStatuses.filter((s) => !s.is_staged).map((s) => s.path)));
  let stagedCount = $derived(stagedPaths.size);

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

  async function refreshWorktreeStatus() {
    if (!canUseLocalGit || !root) {
      worktreeStatuses = [];
      return;
    }
    try {
      worktreeStatuses = await fetchWorktreeStatus(root);
    } catch {
      // Status refresh is best-effort; explicit Git actions surface their own errors.
    }
  }

  function syncActiveRepoIfSame(targetRoot: string) {
    const norm = (p: string) => p.replace(/[\\/]+$/, "");
    if ($currentRepoPath && norm($currentRepoPath) === norm(targetRoot)) {
      void repoStore.refresh(targetRoot);
    }
  }

  $effect(() => {
    const localRoot = canUseLocalGit ? root : null;
    // Track turn & change count so status refreshes when edits land.
    void changes.length;
    void thread.turn;
    if (!localRoot) {
      worktreeStatuses = [];
      return;
    }
    untrack(() => {
      void refreshWorktreeStatus();
    });
  });

  function patchKey(change: FileChange): string {
    return `${sessionId ?? ""}:${change.path}:${change.turns[change.turns.length - 1] ?? 0}`;
  }

  async function loadPatch(change: FileChange) {
    const key = patchKey(change);
    if (!sessionId || fetched[key] !== undefined) return;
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

  function fileCommentCount(path: string): number {
    return queuedComments.filter((c) => c.filePath === path).length;
  }

  function handleAddComment(input: {
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
    note: string;
  }) {
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      ...input,
    });
  }

  function beginEditComment(comment: ReviewComment) {
    editingCommentId = comment.id;
    editingCommentDraft = comment.note;
  }

  function saveEditComment(id: string) {
    reviewCommentsStore.update(reviewScopeKey, id, editingCommentDraft);
    editingCommentId = null;
    editingCommentDraft = "";
  }

  function cancelEditComment() {
    editingCommentId = null;
    editingCommentDraft = "";
  }

  async function sendQueuedComments() {
    if (queuedComments.length === 0 || sendingComments) return;
    const formatted = formatReviewCommentsForAgent(queuedComments, {
      label: wholeThread ? "Mavi thread" : `Turn ${shownTurn}`,
    });
    if (!formatted) return;

    const count = queuedComments.length;
    const plural = count === 1 ? "" : "s";
    const key = threadKey || maviStore.openKey || "";
    const record = key ? maviStore.record(key) : undefined;
    const summary = record ? maviStore.summaryOf(record) : null;
    const busyOrInactive =
      !record?.sessionId ||
      !summary ||
      summary.phase === "working" ||
      summary.phase === "approval" ||
      summary.phase === "ended";

    sendingComments = true;
    try {
      if (key && busyOrInactive) {
        const existing = maviStore.drafts[key]?.trim();
        maviStore.setDraft(key, existing ? `${existing}\n\n${formatted}` : formatted);
        reviewCommentsStore.clearScope(reviewScopeKey);
        toastStore.info(`Prefilled thread composer with ${count} review comment${plural}.`);
        return;
      }
      if (!key) {
        toastStore.warning("No active thread is available to receive review comments.");
        return;
      }
      await maviStore.send(key, formatted);
      reviewCommentsStore.clearScope(reviewScopeKey);
      toastStore.success(`Sent ${count} review comment${plural} to thread.`);
    } catch (err) {
      toastStore.error(err instanceof Error ? err.message : String(err));
    } finally {
      sendingComments = false;
    }
  }

  async function handleRestoreTurn() {
    if (!canUseLocalGit || !root || !shownTurnCheckpoint?.refName || restoringTurn) return;
    const targetRoot = root;
    const checkpointRef = shownTurnCheckpoint.refName;
    const targetTurn = shownTurn;
    restoringTurn = true;
    gitError = null;

    const execute = async (force: boolean) => {
      const restored = await restoreTurnCheckpoint(targetRoot, checkpointRef, {
        worktreePath: targetRoot,
        force,
      });
      fetched = {};
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
      toastStore.action(`Restored Turn ${targetTurn}.`, "Undo", async () => {
        try {
          await undoTurnRestoreSnapshot(targetRoot, restored.op_snapshot_seq);
          fetched = {};
          await refreshWorktreeStatus();
          syncActiveRepoIfSame(targetRoot);
          toastStore.success(`Undid restore of Turn ${targetTurn}.`);
        } catch (undoErr) {
          toastStore.error(`Could not undo restore: ${undoErr instanceof Error ? undoErr.message : String(undoErr)}`);
          return false;
        }
      });
    };

    try {
      await execute(false);
    } catch (err) {
      if (isDirtyWorktreeRestoreError(err)) {
        const confirmed = await askConfirm({
          title: "Overwrite uncommitted changes?",
          message:
            `Restoring Turn ${targetTurn} will overwrite uncommitted changes in this worktree. ` +
            "Waylode records a pre-restore snapshot under refs/gitpulse/ops/* first so you can undo it.",
          confirmLabel: "Restore anyway",
          destructive: true,
        });
        if (confirmed) {
          try {
            await execute(true);
          } catch (forceErr) {
            gitError = forceErr instanceof Error ? forceErr.message : String(forceErr);
          }
        }
      } else {
        gitError = err instanceof Error ? err.message : String(err);
      }
    } finally {
      restoringTurn = false;
    }
  }

  async function handleStageFile(path: string) {
    if (!canUseLocalGit || !root || busyFile) return;
    const targetRoot = root;
    busyFile = path;
    gitError = null;
    try {
      await stageWorktreeFile(targetRoot, path);
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
    } catch (err) {
      gitError = err instanceof Error ? err.message : String(err);
    } finally {
      busyFile = null;
    }
  }

  async function handleUnstageFile(path: string) {
    if (!canUseLocalGit || !root || busyFile) return;
    const targetRoot = root;
    busyFile = path;
    gitError = null;
    try {
      await unstageWorktreeFile(targetRoot, path);
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
    } catch (err) {
      gitError = err instanceof Error ? err.message : String(err);
    } finally {
      busyFile = null;
    }
  }

  async function handleStageHunk(path: string, hunk: MaviHunk, hunkIndex: number, editId: string) {
    if (!canUseLocalGit || !root || stagingHunkKey) return;
    const targetRoot = root;
    const key = `${editId}:${hunkIndex}`;
    stagingHunkKey = key;
    gitError = null;
    try {
      await stageWorktreeHunk(targetRoot, path, hunk);
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
      toastStore.success(`Staged hunk in ${path}.`);
    } catch (err) {
      gitError = err instanceof Error ? err.message : String(err);
    } finally {
      stagingHunkKey = null;
    }
  }

  async function handleDiscardFile(path: string) {
    if (!canUseLocalGit || !root || busyFile) return;
    const ok = await askConfirm({
      title: "Discard file changes?",
      message: `Discard uncommitted changes to ${path}? Untracked files will be removed.`,
      confirmLabel: "Discard",
      destructive: true,
    });
    if (!ok) return;
    const targetRoot = root;
    busyFile = path;
    gitError = null;
    try {
      await discardWorktreeFile(targetRoot, path);
      fetched = {};
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
      toastStore.info(`Discarded changes to ${path}.`);
    } catch (err) {
      gitError = err instanceof Error ? err.message : String(err);
    } finally {
      busyFile = null;
    }
  }

  async function handleCommit(allowSecrets = false) {
    if (!canUseLocalGit || !root || committing) return;
    const message = commitMessage.trim();
    if (!message) return;
    const targetRoot = root;
    committing = true;
    commitError = null;
    try {
      await commitWorktree(targetRoot, message, { allowSecrets });
      commitMessage = "";
      fetched = {};
      await refreshWorktreeStatus();
      syncActiveRepoIfSame(targetRoot);
      toastStore.success("Committed staged changes.");
    } catch (err) {
      commitError = {
        kind: ipcErrorKind(err),
        message: err instanceof Error ? err.message : String(err),
      };
    } finally {
      committing = false;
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

  {#if !wholeThread && (turns.length > 1 || canRestoreTurn)}
    <div class="mavi-turns flex items-center gap-1.5 overflow-x-auto" role="group" aria-label="Turn">
      {#if turns.length > 1}
        {#each [...turns].reverse() as t (t)}
          <button class="gp-chip shrink-0" data-tone={t === shownTurn ? "accent" : "neutral"} onclick={() => (turn = t)}>Turn {t}</button>
        {/each}
      {:else}
        <span class="text-micro text-textMuted shrink-0">Turn {shownTurn}</span>
      {/if}
      {#if canRestoreTurn}
        <button
          type="button"
          class="gp-btn ml-auto shrink-0"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-restore-turn-btn"
          disabled={restoringTurn}
          title="Restore this worktree to the checkpoint recorded at the end of this turn (records an undo snapshot first)"
          onclick={() => void handleRestoreTurn()}
        >
          <History size={11} aria-hidden="true" />
          {restoringTurn ? "Restoring…" : "Restore turn"}
        </button>
      {/if}
    </div>
  {/if}

  <div class="flex-1 min-h-0 overflow-y-auto mavi-changes-body">
    {#if isRemote}
      <p class="gp-notice text-meta mx-3 mt-2" data-tone="unknown" data-testid="mavi-remote-git-notice">
        Local Git staging, commits, and turn checkpoint restores are unavailable on remote SSH threads. Inline review comments still work.
      </p>
    {/if}
    {#if gitError}
      <div class="gp-notice gp-notice-error text-meta mx-3 mt-2 flex items-start gap-2" role="alert" data-testid="mavi-git-error">
        <span class="min-w-0 flex-1 whitespace-pre-wrap">{gitError}</span>
        <button type="button" class="gp-icon-btn shrink-0" aria-label="Dismiss error" onclick={() => (gitError = null)}>
          <X size={12} aria-hidden="true" />
        </button>
      </div>
    {/if}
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
        {@const commentCount = fileCommentCount(change.path)}
        {@const isStaged = stagedPaths.has(change.path)}
        {@const hasUnstaged = unstagedPaths.has(change.path)}
        {@const canMutateFile = canUseLocalGit && change.latestState !== "proposed"}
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
            {#if isStaged}
              <span class="gp-chip shrink-0" data-tone="ok" data-testid="mavi-file-staged-badge">Staged</span>
            {/if}
            {#if commentCount > 0}
              <span class="gp-chip shrink-0 inline-flex items-center gap-0.5" data-tone="accent" data-testid="mavi-file-comment-badge">
                <MessageSquare size={10} aria-hidden="true" />{commentCount}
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
            <div class="mavi-file-body">
              {#if change.attributed}
                {#each change.edits as edit (edit.toolId)}
                  {@const appliedHunk = !edit.fromInput && edit.state === "applied"}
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
                      comments={queuedComments}
                      canComment={appliedHunk}
                      canStageHunk={canUseLocalGit && appliedHunk}
                      stagingHunkIndex={stagingHunkKey?.startsWith(`${edit.toolId}:`) ? Number(stagingHunkKey.split(":")[1]) : null}
                      onAddComment={handleAddComment}
                      onStageHunk={(hunk, idx) => void handleStageHunk(change.path, hunk, idx, edit.toolId)}
                    />
                  {:else}
                    <p class="text-meta text-textMuted">No line changes were reported for this call.</p>
                  {/if}
                {/each}
              {:else}
                {@const patch = fetched[patchKey(change)]}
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
                    comments={queuedComments}
                    canComment={true}
                    canStageHunk={canUseLocalGit}
                    stagingHunkIndex={stagingHunkKey?.startsWith(`other:${change.path}:`) ? Number(stagingHunkKey.split(":").pop()) : null}
                    onAddComment={handleAddComment}
                    onStageHunk={(hunk, idx) => void handleStageHunk(change.path, hunk, idx, `other:${change.path}`)}
                  />
                  {#if patch.truncated}<p class="text-micro text-textMuted mt-1.5">The patch was cut at 256 KiB.</p>{/if}
                {/if}
              {/if}

              {#if canMutateFile || canOpen}
                <div class="mt-2.5 flex flex-wrap items-center gap-1.5">
                  {#if canMutateFile}
                    {#if !isStaged || hasUnstaged}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="mavi-change-stage-btn"
                        disabled={busyFile === change.path}
                        onclick={() => void handleStageFile(change.path)}
                      >
                        <Check size={11} aria-hidden="true" /> Stage
                      </button>
                    {/if}
                    {#if isStaged}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="mavi-change-unstage-btn"
                        disabled={busyFile === change.path}
                        onclick={() => void handleUnstageFile(change.path)}
                      >
                        <Undo2 size={11} aria-hidden="true" /> Unstage
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      data-testid="mavi-change-discard-btn"
                      disabled={busyFile === change.path}
                      onclick={() => void handleDiscardFile(change.path)}
                    >
                      <RotateCcw size={11} aria-hidden="true" /> Discard
                    </button>
                  {/if}
                  {#if canOpen}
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
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  </div>

  {#if queuedComments.length > 0}
    <section class="mavi-review-footer" aria-label="Review queue" data-testid="mavi-review-queue">
      <div class="flex items-center gap-1.5 mb-2">
        <MessageSquare size={12} class="text-accent shrink-0" aria-hidden="true" />
        <span class="text-xs font-medium text-textPrimary">Review queue</span>
        <span class="gp-chip" data-kind="count" data-tone="accent">{queuedComments.length}</span>
        <button
          type="button"
          class="gp-btn ml-auto"
          data-variant="ghost"
          data-size="sm"
          onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
        >
          Clear
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-send-review-btn"
          disabled={sendingComments}
          onclick={() => void sendQueuedComments()}
        >
          <Send size={11} aria-hidden="true" />
          {sendingComments ? "Sending…" : "Send to thread"}
        </button>
      </div>
      <ul class="flex flex-col gap-1.5 max-h-36 overflow-y-auto">
        {#each queuedComments as comment (comment.id)}
          <li class="mavi-review-item rounded px-2 py-1.5 text-xs" data-testid="mavi-review-queue-item">
            <div class="flex items-center gap-1.5">
              <span class="font-mono text-micro text-textMuted truncate flex-1">
                {comment.filePath}:{comment.endLine > comment.startLine ? `${comment.startLine}-${comment.endLine}` : comment.startLine}
              </span>
              {#if editingCommentId !== comment.id}
                <button
                  type="button"
                  class="gp-icon-btn"
                  aria-label="Edit review comment"
                  data-testid="mavi-review-edit-btn"
                  onclick={() => beginEditComment(comment)}
                >
                  <Pencil size={11} aria-hidden="true" />
                </button>
              {/if}
              <button
                type="button"
                class="gp-icon-btn"
                aria-label="Remove review comment"
                data-testid="mavi-review-remove-btn"
                onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
              >
                <Trash2 size={11} aria-hidden="true" />
              </button>
            </div>
            {#if editingCommentId === comment.id}
              <div class="mt-1 flex flex-col gap-1">
                <textarea
                  class="gp-field-multi w-full text-xs resize-y"
                  rows="2"
                  data-testid="mavi-review-edit-input"
                  bind:value={editingCommentDraft}
                ></textarea>
                <div class="flex items-center justify-end gap-1">
                  <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelEditComment}>Cancel</button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="mavi-review-edit-save"
                    onclick={() => saveEditComment(comment.id)}
                  >
                    Save
                  </button>
                </div>
              </div>
            {:else}
              <p class="text-xs text-textPrimary mt-0.5 whitespace-pre-wrap break-words">{comment.note}</p>
            {/if}
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if canUseLocalGit}
    <section class="mavi-landing-footer" aria-label="Git landing" data-testid="mavi-landing-footer">
      <div class="flex items-center gap-1.5 mb-1.5">
        <GitCommitHorizontal size={12} class="text-textMuted shrink-0" aria-hidden="true" />
        <span class="text-micro font-medium text-textPrimary">Land in worktree</span>
        <span class="gp-chip ml-auto" data-tone={stagedCount > 0 ? "ok" : "neutral"} data-testid="mavi-staged-count">
          {stagedCount} staged
        </span>
      </div>
      <div class="flex items-center gap-1.5">
        <input
          type="text"
          class="gp-field flex-1 min-w-0 text-xs"
          placeholder={stagedCount > 0 ? "Commit message…" : "Stage files or hunks to commit…"}
          data-testid="mavi-commit-input"
          bind:value={commitMessage}
          onkeydown={(e) => {
            if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              void handleCommit(false);
            }
          }}
        />
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-commit-btn"
          disabled={committing || stagedCount === 0 || !commitMessage.trim()}
          onclick={() => void handleCommit(false)}
        >
          {committing ? "Committing…" : "Commit"}
        </button>
      </div>
      {#if commitError?.kind === "secret_scan_blocked"}
        <div data-secret-scan-blocked class="mt-2 flex flex-col gap-1.5" role="alert">
          <div class="text-micro text-danger whitespace-pre-wrap font-mono leading-relaxed">{commitError.message}</div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="danger"
              data-testid="mavi-commit-anyway-btn"
              title="Commit without the secret scan's approval. Anything credential-shaped stays in history even after it is removed."
              onclick={() => {
                commitError = null;
                void handleCommit(true);
              }}
            >
              Commit anyway
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="ghost"
              onclick={() => (commitError = null)}
            >
              Dismiss
            </button>
          </div>
        </div>
      {:else if commitError}
        <div class="mt-2 text-micro text-danger whitespace-pre-wrap font-mono leading-relaxed" role="alert" data-testid="mavi-commit-error">
          {commitError.message}
        </div>
      {/if}
    </section>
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
  .mavi-review-footer,
  .mavi-landing-footer {
    padding: 8px 12px;
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.85);
  }
  .mavi-review-item {
    background: rgb(var(--c-surface-hover) / 0.55);
    border: 1px solid var(--gp-edge-soft);
  }
</style>
