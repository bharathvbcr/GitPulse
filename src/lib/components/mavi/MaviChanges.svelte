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
    ChevronDown,
    ChevronUp,
    FileCode2,
    FilePlus2,
    FileMinus2,
    History,
    Info,
    ShieldQuestion,
    Ban,
    Trash2,
    TriangleAlert,
    LoaderCircle,
    ExternalLink,
    GitCompareArrows,
    Pencil,
    PanelRightClose,
  } from "@lucide/svelte";
  import { changedTurns, collectChanges, describeCode, parsePatch, type ChangeScope, type FileChange } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import type { MaviHunk, MaviPhase, MaviTurnCheckpoint, ThreadState } from "../../mavi/types";
  import MaviHunks from "./MaviHunks.svelte";
  import Checkbox from "../Checkbox.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import { toastStore } from "../../stores/toastStore";
  import { askConfirm } from "../../stores/modalStore";
  import {
    diffTurnCheckpoint,
    formatOmissionSummary,
    parseTurnCheckpointDiff,
    restoreTurnCheckpoint,
    restoreTurnCheckpointPaths,
    totalOmittedFiles,
    undoOpSnapshotBySeq,
    type CheckpointDiffFile,
  } from "../../diff/turnCheckpoints";

  let {
    thread,
    root,
    remote = false,
    phase = "idle",
    sessionId,
    focus = $bindable(null),
    turn = $bindable(null),
    restoreTurnRequest = null,
    onHide,
  }: {
    thread: ThreadState;
    root: string | null;
    remote?: boolean;
    phase?: MaviPhase;
    sessionId: string | null;
    /** The file expanded; set from a chip in the timeline. */
    focus?: string | null;
    /** The turn shown; null follows the newest turn that changed anything. */
    turn?: number | null;
    /** External request (from MaviTimeline) to open selective restore for a turn. */
    restoreTurnRequest?: { turn: number; nonce: number } | null;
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
  let blockedByPhase = $derived(phase === "working" || phase === "approval");

  interface RestoreTarget {
    turn: number;
    checkpoint: MaviTurnCheckpoint;
    againstId: string | null;
  }

  let restoreMode = $state<RestoreTarget | null>(null);
  let restoreLoading = $state(false);
  let restoreError = $state<string | null>(null);
  let restoreFiles = $state<CheckpointDiffFile[]>([]);
  let restoreTruncated = $state(false);
  let restoreSelected = $state<Record<string, boolean>>({});
  let restoreExpanded = $state<string | null>(null);
  let restoring = $state(false);

  function validCp(cp: MaviTurnCheckpoint | null | undefined): MaviTurnCheckpoint | null {
    return cp && cp.id && cp.refName ? cp : null;
  }

  function latestCheckpoint(): { turn: number; cp: MaviTurnCheckpoint } | null {
    const turnNums = Object.keys(thread.turnCheckpoints)
      .map(Number)
      .filter(Number.isFinite)
      .sort((a, b) => b - a);
    for (const t of turnNums) {
      const entry = thread.turnCheckpoints[t];
      const end = validCp(entry?.end);
      if (end) return { turn: t, cp: end };
      const start = validCp(entry?.start);
      if (start) return { turn: t, cp: start };
    }
    return null;
  }

  function priorCheckpointForTurn(t: number): MaviTurnCheckpoint | null {
    const start = validCp(thread.turnCheckpoints[t]?.start);
    if (start) return start;
    const prevEnd = validCp(thread.turnCheckpoints[t - 1]?.end);
    if (prevEnd) return prevEnd;
    return null;
  }

  function checkpointForTurnRestore(t: number): RestoreTarget | null {
    const latest = latestCheckpoint();
    const entry = thread.turnCheckpoints[t];
    const end = validCp(entry?.end);
    const start = validCp(entry?.start);
    if (end && latest && latest.cp.id !== end.id) {
      return { turn: t, checkpoint: end, againstId: latest.cp.id };
    }
    if (start) {
      const headId = latest && latest.cp.id !== start.id ? latest.cp.id : end?.id ?? null;
      return { turn: t, checkpoint: start, againstId: headId };
    }
    if (end) {
      return { turn: t, checkpoint: end, againstId: null };
    }
    return null;
  }

  function checkpointForFile(change: FileChange): RestoreTarget | null {
    const fileTurn = wholeThread ? (change.turns[0] ?? shownTurn) : shownTurn;
    const prior = priorCheckpointForTurn(fileTurn);
    if (prior) {
      const latest = latestCheckpoint();
      const headId = latest && latest.cp.id !== prior.id ? latest.cp.id : validCp(thread.turnCheckpoints[fileTurn]?.end)?.id ?? null;
      return { turn: fileTurn, checkpoint: prior, againstId: headId };
    }
    return checkpointForTurnRestore(fileTurn);
  }

  let shownTurnRestoreTarget = $derived(
    !remote && root && !wholeThread ? checkpointForTurnRestore(shownTurn) : null,
  );

  let selectedRestorePaths = $derived(
    restoreFiles.filter((f) => restoreSelected[f.path]).map((f) => f.path),
  );

  let restoreOmissionNotes = $derived(
    restoreMode?.checkpoint.omissions && totalOmittedFiles(restoreMode.checkpoint.omissions) > 0
      ? formatOmissionSummary(restoreMode.checkpoint.omissions)
      : [],
  );

  async function openRestorePreview(target: RestoreTarget, preselectOnlyPath?: string) {
    if (!root || remote) return;
    restoreMode = target;
    restoreLoading = true;
    restoreError = null;
    restoreFiles = [];
    restoreTruncated = false;
    restoreSelected = {};
    restoreExpanded = preselectOnlyPath ?? null;
    try {
      const diff = target.againstId && target.checkpoint.id && target.againstId !== target.checkpoint.id
        ? await diffTurnCheckpoint(root, target.againstId, target.checkpoint.id)
        : await diffTurnCheckpoint(root, target.checkpoint.id!, null);
      const parsed = parseTurnCheckpointDiff(diff.patch);
      restoreFiles = parsed;
      restoreTruncated = diff.truncated;
      const nextSelected: Record<string, boolean> = {};
      for (const file of parsed) {
        nextSelected[file.path] = preselectOnlyPath ? file.path === preselectOnlyPath : true;
      }
      restoreSelected = nextSelected;
      if (preselectOnlyPath && parsed.some((f) => f.path === preselectOnlyPath)) {
        restoreExpanded = preselectOnlyPath;
      } else if (parsed.length > 0) {
        restoreExpanded = parsed[0]!.path;
      }
    } catch (err) {
      restoreError = err instanceof Error ? err.message : String(err);
    } finally {
      restoreLoading = false;
    }
  }

  function cancelRestoreMode() {
    restoreMode = null;
    restoreError = null;
    restoreFiles = [];
    restoreSelected = {};
    restoreExpanded = null;
  }

  let handledRestoreNonce = 0;
  $effect(() => {
    const req = restoreTurnRequest;
    if (!req || req.nonce === handledRestoreNonce) return;
    handledRestoreNonce = req.nonce;
    untrack(() => {
      wholeThread = false;
      turn = req.turn;
      if (remote || !root) {
        toastStore.info("Turn checkpoints and restore are available for local threads only.");
        return;
      }
      const target = checkpointForTurnRestore(req.turn);
      if (!target) {
        toastStore.info(`No checkpoint was captured for Turn ${req.turn}. Enable Turn checkpoints in Customize.`);
        return;
      }
      void openRestorePreview(target);
    });
  });

  function showUndoRestoreToast(repoRoot: string, opSnapshotSeq: number, summaryText: string) {
    toastStore.success(summaryText, {
      label: "Undo restore",
      onClick: async () => {
        try {
          await undoOpSnapshotBySeq(repoRoot, opSnapshotSeq);
          if (($currentRepoPath ?? "").replace(/\/+$/, "") === repoRoot.replace(/\/+$/, "")) {
            await repoStore.refresh(repoRoot);
          }
          toastStore.info("Restored worktree to pre-restore safety snapshot.");
        } catch (err) {
          toastStore.warning(
            `Couldn't undo restore: ${err instanceof Error ? err.message : String(err)}`,
          );
          return false;
        }
      },
    });
  }

  async function runRestore(pathsToRestore: readonly string[], fullTurn: boolean) {
    if (!root || !restoreMode?.checkpoint.refName || restoring) return;
    if (blockedByPhase) {
      toastStore.warning("Wait for the active turn or pending approval to finish before restoring.");
      return;
    }
    const omissionNote =
      restoreOmissionNotes.length > 0
        ? `\n\nNote: this checkpoint omitted ${restoreOmissionNotes.join(", ")}. Omitted untracked files will be preserved.`
        : "";
    const label = fullTurn
      ? `Restore all ${restoreFiles.length} changed ${restoreFiles.length === 1 ? "file" : "files"} to Turn ${restoreMode.turn}?`
      : pathsToRestore.length === 1
        ? `Restore ${pathsToRestore[0]} to Turn ${restoreMode.turn}?`
        : `Restore ${pathsToRestore.length} selected files to Turn ${restoreMode.turn}?`;
    const confirmed = await askConfirm({
      title: "Confirm checkpoint restore",
      message: `${label} A safety snapshot will be recorded first so you can undo this restore.${omissionNote}`,
      confirmLabel: fullTurn ? "Restore turn" : "Restore selected",
    });
    if (!confirmed) return;

    restoring = true;
    restoreError = null;
    try {
      const targetRef = restoreMode.checkpoint.refName;
      const targetTurn = restoreMode.turn;
      if (fullTurn) {
        const result = await restoreTurnCheckpoint(root, targetRef, {
          worktreePath: root,
          force: true,
        });
        cancelRestoreMode();
        if (($currentRepoPath ?? "").replace(/\/+$/, "") === root.replace(/\/+$/, "")) {
          await repoStore.refresh(root);
        }
        showUndoRestoreToast(root, result.op_snapshot_seq, `Restored worktree to Turn ${targetTurn}.`);
      } else {
        const result = await restoreTurnCheckpointPaths(root, targetRef, pathsToRestore, {
          worktreePath: root,
          force: true,
        });
        cancelRestoreMode();
        if (($currentRepoPath ?? "").replace(/\/+$/, "") === root.replace(/\/+$/, "")) {
          await repoStore.refresh(root);
        }
        const count = result.restored_paths.length + result.removed_paths.length;
        const msg =
          pathsToRestore.length === 1
            ? `Restored ${pathsToRestore[0]} to Turn ${targetTurn}.`
            : `Restored ${count} ${count === 1 ? "file" : "files"} to Turn ${targetTurn}.`;
        showUndoRestoreToast(root, result.op_snapshot_seq, msg);
      }
    } catch (err) {
      restoreError = err instanceof Error ? err.message : String(err);
    } finally {
      restoring = false;
    }
  }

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
    {#if restoreMode}
      <span class="gp-chip" data-tone="accent" data-testid="mavi-restore-turn-badge">Turn {restoreMode.turn}</span>
    {:else if changes.length}
      <span class="gp-chip" data-kind="count" data-tone="neutral">{changes.length}</span>
      {#if totals.added || totals.removed}
        <span class="text-meta tabular-nums">{#if totals.added}<span class="text-ok">+{totals.added}</span>{/if} {#if totals.removed}<span class="text-danger">−{totals.removed}</span>{/if}</span>
      {/if}
    {/if}
    <span class="ml-auto"></span>
    <div class="gp-segmented" role="group" aria-label="Scope">
      <button
        class="gp-seg-btn"
        data-active={!wholeThread}
        onclick={() => {
          wholeThread = false;
        }}
      >Turn</button>
      <button
        class="gp-seg-btn"
        data-active={wholeThread}
        onclick={() => {
          wholeThread = true;
          cancelRestoreMode();
        }}
      >Thread</button>
    </div>
    <button class="gp-icon-btn" aria-label="Hide changes" title="Hide changes" onclick={onHide}>
      <PanelRightClose size={14} aria-hidden="true" />
    </button>
  </header>

  {#if !restoreMode && !wholeThread && (turns.length > 1 || shownTurnRestoreTarget)}
    <div class="mavi-turns flex items-center gap-1.5 overflow-x-auto" role="group" aria-label="Turn">
      {#if turns.length > 1}
        {#each [...turns].reverse() as t (t)}
          <button class="gp-chip shrink-0" data-tone={t === shownTurn ? "accent" : "neutral"} onclick={() => (turn = t)}>Turn {t}</button>
        {/each}
      {/if}
      {#if shownTurnRestoreTarget}
        <button
          type="button"
          class="gp-btn ml-auto shrink-0"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-changes-restore-turn"
          disabled={blockedByPhase}
          title={blockedByPhase ? "Wait for the current turn or approval to finish before restoring" : `Preview and restore files to Turn ${shownTurn}`}
          onclick={() => {
            if (shownTurnRestoreTarget) void openRestorePreview(shownTurnRestoreTarget);
          }}
        >
          <History size={11} aria-hidden="true" />
          <span>Restore turn</span>
        </button>
      {/if}
    </div>
  {/if}

  {#if restoreMode}
    <div class="flex-1 min-h-0 overflow-y-auto mavi-changes-body px-3 py-3 flex flex-col gap-2.5" data-testid="mavi-restore-preview">
      <div class="gp-notice text-meta" data-tone="warn" role="status">
        <span class="inline-flex items-start gap-1.5">
          <Info size={13} class="mt-0.5 shrink-0" aria-hidden="true" />
          <span>Select files to restore to Turn {restoreMode.turn}. A safety snapshot will be saved before changes.</span>
        </span>
      </div>

      {#if blockedByPhase}
        <div class="gp-notice text-meta" data-tone="danger" role="alert">
          <span class="inline-flex items-start gap-1.5">
            <TriangleAlert size={13} class="mt-0.5 shrink-0" aria-hidden="true" />
            <span>Restore is blocked while the agent is working or waiting for approval.</span>
          </span>
        </div>
      {/if}

      {#if restoreOmissionNotes.length > 0}
        <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="mavi-restore-omissions">
          <span class="inline-flex items-start gap-1.5">
            <TriangleAlert size={13} class="mt-0.5 shrink-0" aria-hidden="true" />
            <span>Checkpoint omitted {restoreOmissionNotes.join(", ")}. Omitted untracked files will not be deleted.</span>
          </span>
        </div>
      {/if}

      {#if restoreError}
        <p class="gp-notice text-meta" data-tone="danger" role="alert">{restoreError}</p>
      {/if}

      {#if restoreLoading}
        <div class="flex items-center justify-center gap-2 py-8 text-xs text-textMuted" role="status">
          <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
          <span>Loading checkpoint diff…</span>
        </div>
      {:else if restoreFiles.length === 0}
        <p class="text-xs text-textMuted py-6 text-center">No tracked file differences against Turn {restoreMode.turn}.</p>
      {:else}
        {#if restoreTruncated}
          <p class="text-micro text-textMuted">Diff preview was cut at 256 KiB.</p>
        {/if}
        <ul class="flex flex-col gap-2">
          {#each restoreFiles as file (file.path)}
            {@const checked = Boolean(restoreSelected[file.path])}
            {@const expanded = restoreExpanded === file.path}
            <li
              class="mavi-restore-card rounded-lg border border-border overflow-hidden"
              class:mavi-restore-card-muted={!checked}
              data-testid="mavi-restore-file-row"
              data-path={file.path}
            >
              <div class="px-2.5 py-2 flex items-center gap-2">
                <div class="flex items-center gap-2 min-w-0 flex-1">
                  <Checkbox
                    checked={checked}
                    ariaLabel={`Select ${file.path} for restore`}
                    onchange={(next) => {
                      restoreSelected[file.path] = next;
                    }}
                  />
                  {#if file.kind === "added_after"}
                    <Trash2 size={13} class="text-danger shrink-0" aria-hidden="true" />
                  {:else}
                    <FileCode2 size={13} class={checked ? "text-accent shrink-0" : "text-textMuted shrink-0"} aria-hidden="true" />
                  {/if}
                  <div class="min-w-0 flex-1">
                    <div class="text-xs font-mono truncate" class:text-textPrimary={checked} class:text-textMuted={!checked}>
                      {file.path}
                    </div>
                    {#if file.kind === "added_after" && checked}
                      <div class="text-micro text-danger">Remove · created after Turn {restoreMode.turn}</div>
                    {:else if !checked}
                      <div class="text-micro text-textMuted">Kept as-is</div>
                    {/if}
                  </div>
                </div>
                <div class="flex items-center gap-1.5 shrink-0 tabular-nums text-meta">
                  {#if file.added > 0}<span class={checked ? "text-ok" : "text-textMuted"}>+{file.added}</span>{/if}
                  {#if file.removed > 0}<span class={checked ? "text-danger" : "text-textMuted"}>−{file.removed}</span>{/if}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    aria-label={expanded ? `Collapse ${file.path}` : `Expand ${file.path}`}
                    aria-expanded={expanded}
                    onclick={() => {
                      restoreExpanded = expanded ? null : file.path;
                    }}
                  >
                    {#if expanded}
                      <ChevronUp size={13} aria-hidden="true" />
                    {:else}
                      <ChevronDown size={13} aria-hidden="true" />
                    {/if}
                  </button>
                </div>
              </div>
              {#if expanded}
                <div class="bg-background/60">
                  <div class="p-2">
                    {#if file.binary}
                      <p class="text-meta text-textMuted">Binary file changed.</p>
                    {:else if file.hunks.length > 0}
                      <MaviHunks hunks={file.hunks} maxLines={250} />
                    {:else}
                      <p class="text-meta text-textMuted">No textual diff hunks available.</p>
                    {/if}
                  </div>
                  {#if canOpen}
                    <div class="px-2 py-1.5 flex flex-wrap items-center justify-between gap-1 bg-surface/60">
                      <div class="flex flex-wrap items-center gap-1">
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="sm"
                          onclick={() => void openInExplorer({ path: file.path, edits: [], added: file.added, removed: file.removed, attributed: false, code: null, turns: [restoreMode!.turn], latestState: "moved" })}
                        >
                          <ExternalLink size={11} aria-hidden="true" /> Open in Explorer
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="sm"
                          onclick={() => void openInDiff({ path: file.path, edits: [], added: file.added, removed: file.removed, attributed: false, code: null, turns: [restoreMode!.turn], latestState: "moved" })}
                        >
                          <GitCompareArrows size={11} aria-hidden="true" /> Open in Diff
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="sm"
                          onclick={() => void openChangeInEditor({ path: file.path, edits: [], added: file.added, removed: file.removed, attributed: false, code: null, turns: [restoreMode!.turn], latestState: "moved" })}
                        >
                          <Pencil size={11} aria-hidden="true" /> Open in editor
                        </button>
                      </div>
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="mavi-restore-single-file"
                        disabled={restoring || blockedByPhase}
                        onclick={() => void runRestore([file.path], false)}
                      >
                        <History size={11} aria-hidden="true" /> Restore file
                      </button>
                    </div>
                  {/if}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    <footer class="mavi-restore-footer px-3 py-2.5 flex items-center justify-between gap-2 shrink-0">
      <span class="text-meta text-textMuted tabular-nums" data-testid="mavi-restore-selected-count">
        {selectedRestorePaths.length} of {restoreFiles.length} {restoreFiles.length === 1 ? "file" : "files"} selected
      </span>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          disabled={restoring}
          onclick={cancelRestoreMode}
        >Cancel</button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-restore-selected-btn"
          disabled={restoring || blockedByPhase || selectedRestorePaths.length === 0}
          onclick={() => {
            const allSelected = restoreFiles.length > 0 && selectedRestorePaths.length === restoreFiles.length;
            void runRestore(selectedRestorePaths, allSelected);
          }}
        >
          {#if restoring}
            <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
          {/if}
          <span>Restore selected</span>
        </button>
      </div>
    </footer>
  {:else}
    <div class="flex-1 min-h-0 overflow-y-auto mavi-changes-body">
      {#if remote}
        <p class="text-micro text-textMuted px-3 pt-2.5 pb-1">
          Turn checkpoints and file restore are available for local threads only.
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
          {@const fileRestoreTarget = !remote && root ? checkpointForFile(change) : null}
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
                    <div class="text-micro text-textMuted mb-1.5 mt-2.5 flex items-center gap-1.5">
                      <span class="font-medium text-textPrimary">{edit.toolName}</span>
                      {#if wholeThread}<span>· turn {edit.turn}</span>{/if}
                      <span>· {edit.state === "proposed" ? "proposed, waiting for you" : edit.state === "applying" ? "being applied" : edit.state === "not_applied" ? "not applied" : edit.state}</span>
                    </div>
                    {#if edit.hunks.length}
                      <MaviHunks hunks={edit.hunks} numbered={!edit.fromInput} maxLines={400} />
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
                    <MaviHunks hunks={patch.hunks} maxLines={400} />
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
                    {#if fileRestoreTarget}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="mavi-change-restore-file"
                        disabled={blockedByPhase}
                        title={blockedByPhase ? "Wait for the current turn or approval to finish before restoring" : `Preview and restore ${change.path} to Turn ${fileRestoreTarget.turn}`}
                        onclick={() => void openRestorePreview(fileRestoreTarget, change.path)}
                      >
                        <History size={11} aria-hidden="true" /> Restore file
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
  .mavi-restore-card {
    background: rgb(var(--c-surface) / 0.8);
  }
  .mavi-restore-card-muted {
    opacity: 0.72;
  }
  .mavi-restore-footer {
    background: rgb(var(--c-surface) / 0.9);
  }
</style>
