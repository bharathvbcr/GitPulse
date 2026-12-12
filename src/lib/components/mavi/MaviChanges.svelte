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
  import { untrack, type Snippet } from "svelte";
  import {
    FileCodeCorner,
    FilePlusCorner,
    FileMinusCorner,
    ShieldQuestionMark,
    Ban,
    TriangleAlert,
    LoaderCircle,
    ExternalLink,
    GitCompareArrows,
    Pencil,
    PanelRightClose,
    RotateCcw,
    Undo2,
    Plus,
    Minus,
    Trash,
    Check,
    MessageSquare,
  } from "@lucide/svelte";
  import { changedTurns, collectChanges, describeCode, hunksToUnifiedDiff, parsePatch, type ChangeScope, type FileChange } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import { formatMaviError, type MaviError } from "../../mavi/errors";
  import { setDiffMaviOrigin } from "../../mavi/navigate";
  import type { MaviFileDiffSource, MaviHunk, ThreadState } from "../../mavi/types";
  import MaviErrorNotice from "./MaviErrorNotice.svelte";
  import EmbeddedDiffViewer from "../EmbeddedDiffViewer.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { invoke } from "../../ipc/invoke";
  import { formatError } from "../../ui/formatError";
  import type { FileStatus } from "../../repos/storeTypes";
  import type { Guarded } from "../../stores/harnessStore";
  import type { OpSnapshotList, OpUndoOutcome, OpUndoPlan } from "../../ops/model";
  import {
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    type TurnCheckpointSummary,
  } from "../../diff/turnCheckpoints";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import { reviewCommentsStore } from "../../diff/reviewComments";
  import { countReviewCommentsByFile, maviReviewScopeKey } from "../../diff/reviewCommentAnchor";

  let {
    thread,
    root,
    threadKey = null,
    sessionId,
    remote = false,
    focus = $bindable(null),
    turn = $bindable(null),
    onHide,
    headerActions,
    onReviewAll,
  }: {
    thread: ThreadState;
    root: string | null;
    threadKey?: string | null;
    sessionId: string | null;
    /** True for SSH remote threads, which stay on read-only HEAD diff fallback. */
    remote?: boolean;
    /** The file expanded; set from a chip in the timeline. */
    focus?: string | null;
    /** The turn shown; null follows the newest turn that changed anything. */
    turn?: number | null;
    onHide: () => void;
    headerActions?: Snippet;
    onReviewAll?: (opts: { wholeThread: boolean; turn: number | null; focusPath: string | null }) => void;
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
  let reviewScopeKey = $derived(threadKey ? maviReviewScopeKey(threadKey) : null);
  let reviewCommentsByFile = $derived(
    reviewScopeKey ? countReviewCommentsByFile($reviewCommentsStore[reviewScopeKey] ?? []) : new Map<string, number>(),
  );
  let turnFiles = $derived(wholeThread ? null : thread.turnFiles[shownTurn] ?? null);
  let liveTurn = $derived(!wholeThread && shownTurn === thread.turn && !thread.items.some((i) => i.kind === "turn_end" && i.turn === thread.turn));

  /**
   * Patches of unattributed files, read on demand. Keyed by session, path,
   * turn scope, and live/done status so switching turns or finishing a turn
   * reads that turn's exact ODB tree diff.
   */
  let fetched = $state<
    Record<
      string,
      | { rawPatch: string; hunks: MaviHunk[]; binary: boolean; truncated: boolean; source?: MaviFileDiffSource }
      | { error: MaviError }
      | "loading"
    >
  >({});

  /** Working-tree status for `root`, read directly without opening extra repo tabs. */
  let statusLoaded = $state(false);
  let statusEntries = $state<FileStatus[]>([]);
  let busyPaths = $state<Record<string, boolean>>({});
  let confirmingDiscardPath = $state<string | null>(null);
  let commitMessage = $state("");
  let committing = $state(false);
  let actionError = $state<string | null>(null);

  /** Local turn checkpoints fetched from `refs/gitpulse/turns/` for fallback lookup. */
  let checkpointEntries = $state<TurnCheckpointSummary[]>([]);
  let restoringTurn = $state(false);
  let confirmForceRestore = $state<{ turn: number; refName: string } | null>(null);
  let lastRestore = $state<{ turn: number; opSnapshotSeq: number; opSnapshotRef: string } | null>(null);
  let undoingRestore = $state(false);

  let statusByPath = $derived.by(() => {
    const map = new Map<string, { staged: boolean; unstaged: boolean; conflicted: boolean }>();
    for (const entry of statusEntries) {
      const prev = map.get(entry.path) ?? { staged: false, unstaged: false, conflicted: false };
      if (entry.is_staged) prev.staged = true;
      else prev.unstaged = true;
      if (entry.is_conflicted) prev.conflicted = true;
      map.set(entry.path, prev);
    }
    return map;
  });

  let stagedCount = $derived.by(() => {
    let count = 0;
    for (const info of statusByPath.values()) {
      if (info.staged) count += 1;
    }
    return count;
  });

  function normalizePath(path: string | null | undefined): string {
    return (path ?? "").replace(/[\\/]+$/, "");
  }

  async function refreshLocalState(): Promise<void> {
    if (!root) return;
    const targetRoot = root;
    try {
      const next = await invoke<FileStatus[]>("cmd_get_status", { repoPath: targetRoot });
      if (root === targetRoot) {
        statusEntries = Array.isArray(next) ? next : [];
        statusLoaded = true;
      }
    } catch {
      // Leave statusLoaded as-is if the repo is temporarily unavailable.
    }
    try {
      const list = await listTurnCheckpoints(targetRoot, 50);
      if (root === targetRoot) {
        checkpointEntries = list?.entries ?? [];
      }
    } catch {
      // Checkpoints are best-effort; inline timeline refs still work.
    }
  }

  function syncCurrentRepoIfMatching(): void {
    if (!root) return;
    if (normalizePath(root) === normalizePath($currentRepoPath)) {
      void repoStore.refresh(root);
    }
  }

  $effect(() => {
    const targetRoot = root;
    const seq = thread.lastSeq;
    const turnCount = Object.keys(thread.turnFiles).length;
    void seq;
    void turnCount;
    if (!targetRoot) {
      statusEntries = [];
      statusLoaded = false;
      checkpointEntries = [];
      return;
    }
    untrack(() => {
      void refreshLocalState();
    });
  });

  /** Resolves the checkpoint ref to roll back `shownTurn` (preferring pre-turn `turn_start`). */
  let shownTurnCheckpointRef = $derived.by(() => {
    if (wholeThread || !root || shownTurn <= 0) return null;
    const fromTimeline = thread.turnCheckpoints?.[shownTurn];
    if (fromTimeline?.startRef) return fromTimeline.startRef;
    const startNeedle = `mavi turn ${shownTurn} start`;
    const endNeedle = `mavi turn ${shownTurn} end`;
    const matchingSession = checkpointEntries.filter(
      (entry) => !sessionId || !entry.session_id || entry.session_id === sessionId,
    );
    const startHit = matchingSession.find(
      (entry) => entry.event === "turn_start" && entry.label.toLowerCase().includes(startNeedle),
    );
    if (startHit) return startHit.ref_name;
    if (fromTimeline?.endRef) return fromTimeline.endRef;
    const endHit = matchingSession.find(
      (entry) => entry.event === "turn_end" && entry.label.toLowerCase().includes(endNeedle),
    );
    return endHit?.ref_name ?? null;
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

  function turnForPatch(): number | null {
    return wholeThread ? null : shownTurn;
  }

  function patchKey(change: FileChange): string {
    const scopeKey = wholeThread ? `thread:${change.turns[change.turns.length - 1] ?? 0}` : `turn:${shownTurn}:${liveTurn ? "live" : "done"}`;
    return `${sessionId ?? ""}:${change.path}:${scopeKey}`;
  }

  async function loadPatch(change: FileChange, force = false) {
    const key = patchKey(change);
    if (!sessionId) return;
    const current = fetched[key];
    if (current === "loading") return;
    if (!force && current !== undefined) return;
    fetched[key] = "loading";
    try {
      const diff = await maviClient.fileDiff(sessionId, change.path, turnForPatch());
      const parsed = parsePatch(diff.patch);
      fetched[key] = { ...parsed, rawPatch: diff.patch, truncated: diff.truncated, source: diff.source };
    } catch (e) {
      fetched[key] = {
        error: formatMaviError("diff", { verb: "read", object: "the diff" }, e, { retryable: true }),
      };
    }
  }

  function createTurnContentLoader(turnNumber: number | null): ((filePath: string) => Promise<string | null>) | null {
    if (remote || !sessionId) return null;
    const sid = sessionId;
    return (filePath: string) => maviClient.turnFileContent(sid, filePath, turnNumber);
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
    if (threadKey && root) {
      setDiffMaviOrigin(threadKey, root);
    }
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

  async function runFileGitAction(
    path: string,
    action: "stage" | "unstage" | "discard",
    successLabel: string,
  ): Promise<void> {
    if (!root || busyPaths[path]) return;
    busyPaths = { ...busyPaths, [path]: true };
    actionError = null;
    try {
      // Through the store, by path: the thread's worktree is often not the
      // open tab, and the store is what queues the write and files its
      // policy verdict. It never rejects, so a failure is read off the outcome.
      const outcome =
        action === "stage"
          ? await repoStore.stageFileAt(root, path)
          : action === "unstage"
            ? await repoStore.unstageFileAt(root, path)
            : await repoStore.discardChangesAt(root, path);
      if (!outcome.ok) {
        const msg = outcome.error ?? "Another change to this checkout is still running.";
        actionError = msg;
        toastStore.error(msg);
        return;
      }
      if (action === "discard") {
        confirmingDiscardPath = null;
        fetched = {};
      }
      toastStore.success(successLabel);
      await refreshLocalState();
      syncCurrentRepoIfMatching();
    } catch (err) {
      const msg = formatError(err);
      actionError = msg;
      toastStore.error(msg);
    } finally {
      const next = { ...busyPaths };
      delete next[path];
      busyPaths = next;
    }
  }

  async function handleCommit(): Promise<void> {
    const message = commitMessage.trim();
    if (!root || !message || stagedCount === 0 || committing) return;
    committing = true;
    actionError = null;
    try {
      const outcome = await repoStore.commitAt(root, message);
      if (!outcome.ok) {
        const msg = outcome.error ?? "A commit to this checkout is already running.";
        actionError = msg;
        toastStore.error(msg);
        return;
      }
      commitMessage = "";
      fetched = {};
      toastStore.success("Committed staged changes.");
      await refreshLocalState();
      syncCurrentRepoIfMatching();
    } catch (err) {
      const msg = formatError(err);
      actionError = msg;
      toastStore.error(msg);
    } finally {
      committing = false;
    }
  }

  async function handleRestoreTurn(refName: string, targetTurn: number, force = false): Promise<void> {
    if (!root || restoringTurn) return;
    restoringTurn = true;
    actionError = null;
    try {
      const restored = await restoreTurnCheckpoint(root, refName, {
        worktreePath: root,
        force,
      });
      confirmForceRestore = null;
      lastRestore = {
        turn: targetTurn,
        opSnapshotSeq: restored.op_snapshot_seq,
        opSnapshotRef: restored.op_snapshot_ref,
      };
      fetched = {};
      toastStore.success(`Restored worktree to Turn ${targetTurn} checkpoint.`);
      await refreshLocalState();
      syncCurrentRepoIfMatching();
    } catch (err) {
      const msg = formatError(err);
      if (!force && /uncommitted changes|force=true/i.test(msg)) {
        confirmForceRestore = { turn: targetTurn, refName };
      } else {
        actionError = msg;
        toastStore.error(msg);
      }
    } finally {
      restoringTurn = false;
    }
  }

  async function handleUndoRestore(): Promise<void> {
    if (!root || !lastRestore || undoingRestore) return;
    undoingRestore = true;
    actionError = null;
    const seq = lastRestore.opSnapshotSeq;
    try {
      const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
        repoPath: root,
        limit: 50,
      });
      const snap = list.entries.find((s) => s.seq === seq);
      if (!snap) {
        throw new Error(`Pre-restore snapshot #${seq} is no longer available.`);
      }
      const plan: OpUndoPlan = {
        seq: snap.seq,
        expected_refs: snap.refs.map((r) => ({
          refname: r.refname,
          expected_oid: r.current_oid,
        })),
        confirm_dirty: true,
      };
      await invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
        repoPath: root,
        plan,
      });
      lastRestore = null;
      fetched = {};
      toastStore.success(`Undid restore (snapshot #${seq}).`);
      await refreshLocalState();
      syncCurrentRepoIfMatching();
    } catch (err) {
      const msg = formatError(err);
      actionError = msg;
      toastStore.error(msg);
    } finally {
      undoingRestore = false;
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
    {#if onReviewAll && changes.length > 0}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="mavi-changes-review-all"
        onclick={() => onReviewAll({ wholeThread, turn: wholeThread ? null : shownTurn, focusPath: focus })}
      >
        Review all
      </button>
    {/if}
    <div class="gp-segmented" role="group" aria-label="Scope">
      <button type="button" class="gp-seg-btn" data-active={!wholeThread} aria-pressed={!wholeThread} onclick={() => (wholeThread = false)}>Turn</button>
      <button type="button" class="gp-seg-btn" data-active={wholeThread} aria-pressed={wholeThread} onclick={() => (wholeThread = true)}>Thread</button>
    </div>
    {#if headerActions}
      {@render headerActions()}
    {/if}
    <button class="gp-icon-btn" aria-label="Hide changes" title="Hide changes" onclick={onHide}>
      <PanelRightClose size={14} aria-hidden="true" />
    </button>
  </header>

  {#if !wholeThread && (turns.length > 1 || shownTurnCheckpointRef)}
    <div class="mavi-turns flex items-center gap-1.5 overflow-x-auto" role="group" aria-label="Turn">
      {#if turns.length > 1}
        {#each [...turns].reverse() as t (t)}
          <button type="button" class="gp-chip shrink-0" data-tone={t === shownTurn ? "accent" : "neutral"} aria-pressed={t === shownTurn} onclick={() => { turn = t; confirmForceRestore = null; }}>Turn {t}</button>
        {/each}
      {:else}
        <span class="text-micro text-textMuted shrink-0">Turn {shownTurn}</span>
      {/if}
      {#if shownTurnCheckpointRef && !liveTurn}
        <button
          type="button"
          class="gp-btn ml-auto shrink-0"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-restore-turn"
          disabled={restoringTurn}
          title={`Restore worktree to before Turn ${shownTurn}`}
          onclick={() => void handleRestoreTurn(shownTurnCheckpointRef, shownTurn, false)}
        >
          <RotateCcw size={11} aria-hidden="true" />
          <span>{restoringTurn ? "Restoring…" : "Restore turn"}</span>
        </button>
      {/if}
    </div>
  {/if}

  {#if confirmForceRestore}
    <div class="mavi-banner mx-3 mt-2 rounded border border-edge bg-surface px-2.5 py-2 text-meta" data-testid="mavi-restore-confirm">
      <p class="text-textPrimary">
        Worktree has uncommitted changes. Overwrite them to restore Turn {confirmForceRestore.turn}? A pre-restore undo snapshot will be saved.
      </p>
      <div class="mt-2 flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-restore-confirm-force"
          disabled={restoringTurn}
          onclick={() => confirmForceRestore && void handleRestoreTurn(confirmForceRestore.refName, confirmForceRestore.turn, true)}
        >
          Overwrite &amp; restore
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          onclick={() => (confirmForceRestore = null)}
        >
          Cancel
        </button>
      </div>
    </div>
  {/if}

  {#if lastRestore}
    <div class="mavi-banner mx-3 mt-2 flex items-center justify-between gap-2 rounded border border-edge bg-surface px-2.5 py-1.5 text-meta" data-testid="mavi-undo-restore-banner">
      <span class="text-textPrimary truncate">Restored Turn {lastRestore.turn} checkpoint.</span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-undo-restore"
        disabled={undoingRestore}
        onclick={() => void handleUndoRestore()}
      >
        <Undo2 size={11} aria-hidden="true" />
        <span>{undoingRestore ? "Undoing…" : "Undo restore"}</span>
      </button>
    </div>
  {/if}

  {#if actionError}
    <p class="gp-notice text-meta mx-3 mt-2" data-tone="danger" role="alert">{actionError}</p>
  {/if}

  <div class="flex-1 min-h-0 overflow-y-auto mavi-changes-body">
    {#if remote}
      <p class="gp-notice text-micro mx-3 mt-2" data-tone="unknown" data-testid="mavi-ssh-head-fallback-indicator">
        Remote SSH thread · unattributed diffs use read-only HEAD fallback (per-turn Git trees are local-only).
      </p>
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
        {@const fileStatus = statusByPath.get(change.path)}
        {@const isBusy = Boolean(busyPaths[change.path])}
        {@const showStage = canOpen && (!statusLoaded || Boolean(fileStatus?.unstaged))}
        {@const showUnstage = canOpen && Boolean(fileStatus?.staged)}
        {@const showDiscard = canOpen && (!statusLoaded || Boolean(fileStatus?.unstaged))}
        {@const commentCount = reviewCommentsByFile.get(change.path) ?? 0}
        <li class="mavi-file" class:mavi-file-open={open}>
          <div class="mavi-file-row flex items-center gap-1.5">
            <button
              type="button"
              class="flex min-w-0 flex-1 items-center gap-2 text-left"
              data-path={change.path}
              aria-expanded={open}
              onclick={() => toggle(change)}
            >
              {#if change.latestState === "proposed"}
                <ShieldQuestionMark size={13} class="text-warn shrink-0" aria-hidden="true" />
              {:else if change.latestState === "applying"}
                <LoaderCircle size={13} class="text-accent shrink-0 animate-spin" aria-hidden="true" />
              {:else if change.latestState === "denied" || change.latestState === "not_applied"}
                <Ban size={13} class="text-textMuted shrink-0" aria-hidden="true" />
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
                  class="gp-chip shrink-0 inline-flex items-center gap-1"
                  data-kind="count"
                  data-tone="accent"
                  data-testid="mavi-change-comment-count"
                  title={`${commentCount} review comment${commentCount === 1 ? "" : "s"}`}
                >
                  <MessageSquare size={10} aria-hidden="true" />
                  {commentCount}
                </span>
              {/if}
              {#if STATE_LABEL[change.latestState]}
                <span class="text-micro shrink-0" class:text-warn={change.latestState === "proposed"} class:text-textMuted={change.latestState !== "proposed"}>{STATE_LABEL[change.latestState]}</span>
              {/if}
              {#if fileStatus?.staged}
                <span class="gp-chip shrink-0" data-kind="label" data-tone="ok">Staged</span>
              {/if}
              {#if change.attributed}
                {#if change.added || change.removed}
                  <span class="text-meta tabular-nums shrink-0">{#if change.added}<span class="text-ok">+{change.added}</span>{/if} {#if change.removed}<span class="text-danger">−{change.removed}</span>{/if}</span>
                {/if}
              {:else}
                <span class="gp-chip shrink-0" data-tone="unknown" title="Changed during this turn, but no agent edit names it">Other · {describeCode(change.code)}</span>
              {/if}
            </button>
            {#if canOpen}
              <div class="flex shrink-0 items-center gap-0.5">
                {#if showStage}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-testid="mavi-change-stage"
                    disabled={isBusy}
                    title={`Stage ${change.path}`}
                    aria-label={`Stage ${change.path}`}
                    onclick={() => void runFileGitAction(change.path, "stage", `Staged ${parts.name}`)}
                  >
                    <Plus size={12} aria-hidden="true" />
                  </button>
                {/if}
                {#if showUnstage}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-testid="mavi-change-unstage"
                    disabled={isBusy}
                    title={`Unstage ${change.path}`}
                    aria-label={`Unstage ${change.path}`}
                    onclick={() => void runFileGitAction(change.path, "unstage", `Unstaged ${parts.name}`)}
                  >
                    <Minus size={12} aria-hidden="true" />
                  </button>
                {/if}
                {#if showDiscard}
                  {#if confirmingDiscardPath === change.path}
                    <button
                      type="button"
                      class="gp-btn text-danger"
                      data-variant="ghost"
                      data-size="sm"
                      data-testid="mavi-change-discard-confirm"
                      disabled={isBusy}
                      onclick={() => void runFileGitAction(change.path, "discard", `Discarded ${parts.name}`)}
                    >
                      Discard
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => (confirmingDiscardPath = null)}
                    >
                      Cancel
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      data-size="sm"
                      data-testid="mavi-change-discard"
                      disabled={isBusy}
                      title={`Discard changes in ${change.path}`}
                      aria-label={`Discard ${change.path}`}
                      onclick={() => (confirmingDiscardPath = change.path)}
                    >
                      <Trash size={12} aria-hidden="true" />
                    </button>
                  {/if}
                {/if}
              </div>
            {/if}
          </div>
          {#if open}
            <div class="mavi-file-body">
              {#if change.attributed}
                {#each change.edits as edit (edit.toolId)}
                  <div class="text-micro text-textMuted mb-1.5 mt-2.5 flex items-center gap-1.5">
                    <span class="font-medium text-textPrimary">{edit.toolName}</span>
                    {#if wholeThread}<span>· turn {edit.turn}</span>{/if}
                    <span>· {edit.state === "proposed" ? "proposed, waiting for you" : edit.state === "applying" ? "being applied" : edit.state === "not_applied" ? "not applied" : edit.state}</span>
                  </div>
                  {#if edit.hunks.length}
                    <EmbeddedDiffViewer
                      diffText={hunksToUnifiedDiff(change.path, edit.hunks, { numbered: !edit.fromInput })}
                      filePath={change.path}
                      numbered={!edit.fromInput}
                      loadFileContent={edit.fromInput ? null : createTurnContentLoader(edit.turn)}
                      readOnly
                    />
                  {:else}
                    <p class="text-meta text-textMuted">No line changes were reported for this call.</p>
                  {/if}
                {/each}
              {:else}
                {@const patch = fetched[patchKey(change)]}
                {#if patch && typeof patch === "object" && "source" in patch && patch.source === "turn_tree"}
                  <p class="text-micro text-textMuted mt-2 mb-1.5">Changed during turn {shownTurn} outside the agent's edit tools (exact turn snapshot).</p>
                {:else if patch && typeof patch === "object" && "source" in patch && patch.source === "live_tree"}
                  <p class="text-micro text-textMuted mt-2 mb-1.5">Changed during this live turn outside the agent's edit tools (against turn start).</p>
                {:else if remote || (patch && typeof patch === "object" && "source" in patch && patch.source === "remote_head")}
                  <p class="text-micro text-textMuted mt-2 mb-1.5" data-testid="mavi-ssh-patch-fallback-note">Remote SSH thread: read-only diff shown against HEAD.</p>
                {:else}
                  <p class="text-micro text-textMuted mt-2 mb-1.5">Changed during this turn outside the agent's edit tools: a command it ran, a formatter, or another program. Shown against HEAD.</p>
                {/if}
                {#if patch === "loading" || patch === undefined}
                  <p class="text-meta text-textMuted">Reading the change…</p>
                {:else if "error" in patch}
                  <MaviErrorNotice
                    error={patch.error}
                    testId="mavi-diff-error"
                    onRetry={() => void loadPatch(change, true)}
                  />
                {:else if patch.binary}
                  <p class="text-meta text-textMuted">A binary file changed.</p>
                {:else if patch.hunks.length === 0}
                  <p class="text-meta text-textMuted">{change.code?.trim() ? "No textual difference in this snapshot." : "The file matches its baseline again."}</p>
                {:else}
                  <EmbeddedDiffViewer
                    diffText={patch.rawPatch}
                    filePath={change.path}
                    truncated={patch.truncated}
                    loadFileContent={patch.source === "remote_head" ? null : createTurnContentLoader(turnForPatch())}
                    readOnly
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

  {#if canOpen}
    <footer class="mavi-changes-foot shrink-0" data-testid="mavi-changes-commit-footer">
      <div class="flex items-center justify-between text-micro text-textMuted mb-1.5">
        <span>{stagedCount > 0 ? `${stagedCount} staged file${stagedCount === 1 ? "" : "s"}` : "Stage files to commit"}</span>
      </div>
      <form
        class="flex items-center gap-1.5"
        onsubmit={(e) => {
          e.preventDefault();
          void handleCommit();
        }}
      >
        <input
          type="text"
          class="gp-field min-w-0 flex-1"
          data-testid="mavi-commit-input"
          placeholder="Commit message…"
          aria-label="Commit message"
          bind:value={commitMessage}
          disabled={committing}
        />
        <button
          type="submit"
          class="gp-btn shrink-0"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-commit-submit"
          disabled={committing || stagedCount === 0 || !commitMessage.trim()}
        >
          <Check size={12} aria-hidden="true" />
          <span>{committing ? "Committing…" : "Commit"}</span>
        </button>
      </form>
    </footer>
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
  .mavi-changes-foot {
    padding: 8px 12px 10px;
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.7);
  }
  .mavi-file-row {
    padding: 7px 10px 7px 12px;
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
