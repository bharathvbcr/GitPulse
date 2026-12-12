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
    ChevronDown,
    ChevronUp,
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
  import { maviStore } from "../../mavi/store.svelte";
  import { buildFilePatchFromMaviHunk, canMutateFileChange } from "../../mavi/hunkPatch";
  import type { MaviHunk, ThreadState } from "../../mavi/types";
  import MaviHunks from "./MaviHunks.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { hasUnstagedChanges } from "../../files/fileStatus";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
  } from "../../diff/reviewComments";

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
    /** Stable key of the active Mavi thread, used to scope review comments and dispatch messages. */
    threadKey?: string | null;
    /** The file expanded; set from a chip in the timeline. */
    focus?: string | null;
    /** The turn shown; null follows the newest turn that changed anything. */
    turn?: number | null;
    onHide: () => void;
  } = $props();

  let wholeThread = $state(false);
  let diffLayout = $state<"unified" | "split">("unified");
  let reviewListOpen = $state(false);
  let sendingComments = $state(false);
  let mutatingPath = $state<string | null>(null);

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

  let effectiveThreadKey = $derived(threadKey ?? sessionId ?? thread.conversationId ?? "mavi-active");
  let reviewScopeKey = $derived(`mavi:${effectiveThreadKey}`);
  let reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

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

  let sameRepoAsStore = $derived(
    Boolean(root) &&
      root!.replace(/\/+$/, "") === ($currentRepoPath ?? "").replace(/\/+$/, ""),
  );

  function fileIndexStatus(path: string): { isStaged: boolean; isUnstaged: boolean } {
    if (!sameRepoAsStore) return { isStaged: false, isUnstaged: true };
    const entries = $repoStore.statuses.filter((s) => s.path === path);
    if (entries.length === 0) return { isStaged: false, isUnstaged: true };
    const isStaged = entries.some((s) => s.is_staged);
    const isUnstaged = entries.some((s) => hasUnstagedChanges(s));
    return { isStaged, isUnstaged };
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

  async function stageFileChange(change: FileChange) {
    if (mutatingPath) return;
    const guard = canMutateFileChange(change, root);
    if (!guard.allowed) return;
    mutatingPath = change.path;
    try {
      if (!(await ensureChangeRepoOpen())) return;
      const res = await repoStore.stageFile(change.path);
      if (!res.ok) toastStore.warning(res.error ?? `Couldn't stage ${change.path}`);
    } finally {
      mutatingPath = null;
    }
  }

  async function unstageFileChange(change: FileChange) {
    if (mutatingPath) return;
    const guard = canMutateFileChange(change, root);
    if (!guard.allowed) return;
    mutatingPath = change.path;
    try {
      if (!(await ensureChangeRepoOpen())) return;
      const res = await repoStore.unstageFile(change.path);
      if (!res.ok) toastStore.warning(res.error ?? `Couldn't unstage ${change.path}`);
    } finally {
      mutatingPath = null;
    }
  }

  async function discardFileChange(change: FileChange) {
    if (mutatingPath) return;
    const guard = canMutateFileChange(change, root);
    if (!guard.allowed) return;
    const confirmed = await askConfirm({
      title: "Discard changes",
      message: `Discard uncommitted worktree changes in ${change.path}? This cannot be undone.`,
      confirmLabel: "Discard",
      destructive: true,
    });
    if (!confirmed) return;
    mutatingPath = change.path;
    try {
      if (!(await ensureChangeRepoOpen())) return;
      const res = await repoStore.discardChanges(change.path);
      if (!res.ok) {
        toastStore.warning(res.error ?? `Couldn't discard changes in ${change.path}`);
        return;
      }
      if (!change.attributed && sessionId) {
        await loadPatch(change, true);
      }
    } finally {
      mutatingPath = null;
    }
  }

  async function stageHunkChange(change: FileChange, hunk: MaviHunk) {
    if (mutatingPath) return;
    const guard = canMutateFileChange(change, root);
    if (!guard.allowed) return;
    const patch = buildFilePatchFromMaviHunk(change.path, hunk);
    if (!patch) {
      toastStore.warning("This hunk cannot be staged selectively.");
      return;
    }
    mutatingPath = change.path;
    try {
      if (!(await ensureChangeRepoOpen())) return;
      const res = await repoStore.stageSelectivePatch(patch, true);
      if (!res.ok) toastStore.warning(res.error ?? `Couldn't stage hunk in ${change.path}`);
    } finally {
      mutatingPath = null;
    }
  }

  async function sendReviewCommentsToThread() {
    if (reviewComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      let pendingSend: Promise<void> | null = null;
      const result = await dispatchReviewCommentsToAgent(
        reviewComments,
        {
          target: "mavi",
          label: wholeThread ? "thread changes" : `turn ${shownTurn}`,
        },
        {
          sendToTerminal: async () => false,
          sendToMavi: (text) => {
            if (threadKey && sessionId) {
              pendingSend = maviStore.send(threadKey, text).catch(() => {
                maviStore.setDraft(threadKey, text);
                toastStore.info("Placed review comments in the thread draft.");
              });
            } else if (threadKey) {
              maviStore.setDraft(threadKey, text);
              toastStore.info("Placed review comments in the thread draft.");
            }
          },
        },
      );
      if (pendingSend) await pendingSend;
      if (result.sent) {
        reviewCommentsStore.clearScope(reviewScopeKey);
        reviewListOpen = false;
      }
    } finally {
      sendingComments = false;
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
    <div class="gp-segmented" role="group" aria-label="Diff layout">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={diffLayout === "unified"}
        data-testid="mavi-layout-unified"
        onclick={() => (diffLayout = "unified")}
      >Unified</button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={diffLayout === "split"}
        data-testid="mavi-layout-split"
        onclick={() => (diffLayout = "split")}
      >Split</button>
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
        {@const mutationGuard = canMutateFileChange(change, root)}
        {@const indexStatus = fileIndexStatus(change.path)}
        {@const busy = mutatingPath === change.path}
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
                  {@const editMutable = canMutateFileChange({ latestState: edit.state }, root)}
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
                      layout={diffLayout}
                      {reviewScopeKey}
                      canStageHunk={mutationGuard.allowed && editMutable.allowed && !busy}
                      stageDisabledReason={editMutable.reason ?? mutationGuard.reason}
                      onStageHunk={(hunk) => stageHunkChange(change, hunk)}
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
                    layout={diffLayout}
                    {reviewScopeKey}
                    canStageHunk={mutationGuard.allowed && !busy}
                    stageDisabledReason={mutationGuard.reason}
                    onStageHunk={(hunk) => stageHunkChange(change, hunk)}
                  />
                  {#if patch.truncated}
                    <div class="mt-1.5 flex items-center gap-2 text-micro text-textMuted">
                      <span>The patch was cut at 256 KiB.</span>
                      {#if canOpen}
                        <button
                          type="button"
                          class="text-accent hover:underline"
                          onclick={() => void openInDiff(change)}
                        >
                          Open in Diff
                        </button>
                      {/if}
                    </div>
                  {/if}
                {/if}
              {/if}

              <div class="mt-2.5 flex flex-wrap items-center justify-between gap-1.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  {#if !indexStatus.isStaged || indexStatus.isUnstaged}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="mavi-change-stage"
                      disabled={!mutationGuard.allowed || busy}
                      title={mutationGuard.allowed ? `Stage ${change.path}` : (mutationGuard.reason ?? "Staging unavailable")}
                      onclick={() => void stageFileChange(change)}
                    >
                      Stage file
                    </button>
                  {/if}
                  {#if indexStatus.isStaged}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="mavi-change-unstage"
                      disabled={!mutationGuard.allowed || busy}
                      title={mutationGuard.allowed ? `Unstage ${change.path}` : (mutationGuard.reason ?? "Unstaging unavailable")}
                      onclick={() => void unstageFileChange(change)}
                    >
                      Unstage
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="mavi-change-discard"
                    disabled={!mutationGuard.allowed || busy}
                    title={mutationGuard.allowed ? `Discard uncommitted changes in ${change.path}` : (mutationGuard.reason ?? "Discard unavailable")}
                    onclick={() => void discardFileChange(change)}
                  >
                    <span class="text-danger">Discard</span>
                  </button>
                </div>

                {#if canOpen}
                  <div class="flex flex-wrap items-center gap-1.5">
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
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  </div>

  {#if reviewComments.length > 0}
    <div class="mavi-review-bar shrink-0" data-testid="mavi-review-bar">
      {#if reviewListOpen}
        <div class="mavi-review-list max-h-48 overflow-y-auto px-3 py-2 space-y-1.5">
          {#each reviewComments as comment (comment.id)}
            <div class="flex items-start justify-between gap-2 rounded border border-edge bg-surface px-2 py-1.5">
              <div class="min-w-0 flex-1">
                <div class="font-mono text-micro text-accent truncate">
                  {comment.filePath}:{comment.startLine}{comment.endLine > comment.startLine ? `-${comment.endLine}` : ""}
                </div>
                <p class="text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
              </div>
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                data-size="sm"
                aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
                onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
              >
                <Trash2 size={11} aria-hidden="true" />
              </button>
            </div>
          {/each}
        </div>
      {/if}
      <div class="mavi-review-footer flex items-center justify-between gap-2 px-3 py-2">
        <button
          type="button"
          class="flex items-center gap-1 text-meta text-textMuted hover:text-textPrimary"
          aria-expanded={reviewListOpen}
          onclick={() => (reviewListOpen = !reviewListOpen)}
        >
          <span>{reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"}</span>
          {#if reviewListOpen}
            <ChevronDown size={13} aria-hidden="true" />
          {:else}
            <ChevronUp size={13} aria-hidden="true" />
          {/if}
        </button>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-testid="mavi-review-clear"
            onclick={() => {
              reviewCommentsStore.clearScope(reviewScopeKey);
              reviewListOpen = false;
            }}
          >
            Clear
          </button>
          <button
            type="button"
            class="gp-btn-primary"
            data-size="sm"
            data-testid="mavi-review-send"
            disabled={sendingComments}
            onclick={() => void sendReviewCommentsToThread()}
          >
            Send to thread
          </button>
        </div>
      </div>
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
    padding: 4px 12px 12px 24px;
  }
  .mavi-review-bar {
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.92);
  }
  .mavi-review-list {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
</style>
