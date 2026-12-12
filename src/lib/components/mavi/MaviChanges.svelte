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
  import { invoke } from "@tauri-apps/api/core";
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
    Maximize2,
    Minimize2,
    MessageSquare,
    Send,
    Trash2,
  } from "@lucide/svelte";
  import { changedTurns, collectChanges, describeCode, parsePatch, type ChangeScope, type FileChange } from "../../mavi/changes";
  import { adaptChangeEdit, adaptFilePatch } from "../../mavi/diffAdapter";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { ThreadState } from "../../mavi/types";
  import type { FilePatch } from "../../diff/patchBuilder";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type ReviewComment,
  } from "../../diff/reviewComments";
  import CoreDiffView, { type CoreCommentDraft } from "../CoreDiffView.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { askConfirm } from "../../stores/modalStore";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { toastStore } from "../../stores/toastStore";
  import { requestReveal } from "../../files/revealRequests";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";

  let {
    thread,
    root,
    sessionId,
    threadKey = null,
    focus = $bindable(null),
    turn = $bindable(null),
    wide = false,
    onToggleWide,
    onHide,
  }: {
    thread: ThreadState;
    root: string | null;
    sessionId: string | null;
    /** Active Mavi thread key for dispatching review comments to the conversation. */
    threadKey?: string | null;
    /** The file expanded; set from a chip in the timeline. */
    focus?: string | null;
    /** The turn shown; null follows the newest turn that changed anything. */
    turn?: number | null;
    /** Whether the changes drawer is expanded to wide split-diff mode. */
    wide?: boolean;
    onToggleWide?: () => void;
    onHide: () => void;
  } = $props();

  let wholeThread = $state(false);
  let diffViewMode = $state<"unified" | "split">("unified");
  let stagedPaths = $state<Set<string>>(new Set());
  let sendingComments = $state(false);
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

  let reviewScopeKey = $derived(`mavi:${threadKey ?? sessionId ?? "thread"}`);
  let reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  let reviewCommentsByFile = $derived.by(() => {
    const map = new Map<string, ReviewComment[]>();
    for (const c of reviewComments) {
      const list = map.get(c.filePath);
      if (list) list.push(c);
      else map.set(c.filePath, [c]);
    }
    return map;
  });
  let reviewCommentFileCount = $derived(reviewCommentsByFile.size);

  /**
   * Patches of unattributed files, read on demand. Keyed by session, path and
   * the last turn that moved the file, so a later turn reads it again.
   */
  let fetched = $state<
    Record<
      string,
      | { patch: string; binary: boolean; truncated: boolean; hasHunks: boolean; firstNewStart?: number }
      | { error: string }
      | "loading"
    >
  >({});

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
      fetched[key] = {
        patch: diff.patch,
        binary: parsed.binary,
        truncated: diff.truncated,
        hasHunks: parsed.hunks.length > 0,
        firstNewStart: parsed.hunks[0]?.newStart,
      };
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

  function isChangeStaged(change: FileChange): boolean {
    if (stagedPaths.has(change.path)) return true;
    const code = change.code;
    return Boolean(code && code.length >= 2 && code[0] !== " " && code[0] !== "?" && code[1] === " ");
  }

  function firstChangedLine(change: FileChange): number | undefined {
    const editHunk = change.edits.flatMap((e) => (e.fromInput ? [] : e.hunks))[0];
    if (editHunk && editHunk.newStart > 0) return editHunk.newStart;
    const anyEditHunk = change.edits.flatMap((e) => e.hunks)[0];
    if (anyEditHunk && anyEditHunk.newStart > 0) return anyEditHunk.newStart;
    const fetchedPatch = fetched[patchKey(change)];
    if (fetchedPatch && typeof fetchedPatch === "object" && "firstNewStart" in fetchedPatch) {
      if (fetchedPatch.firstNewStart && fetchedPatch.firstNewStart > 0) return fetchedPatch.firstNewStart;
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

  async function loadFileContent(filePath: string): Promise<readonly string[]> {
    if (!root) return [];
    try {
      const text = await invoke<string>("cmd_get_file_content", {
        repoPath: root,
        filePath,
        commitId: null,
      });
      return text.replace(/\r\n/g, "\n").split("\n");
    } catch {
      return [];
    }
  }

  async function stageChangeFile(path: string) {
    if (!(await ensureChangeRepoOpen())) return;
    const outcome = await repoStore.stageFile(path);
    if (!reportFailure(outcome, "stage file")) {
      const next = new Set(stagedPaths);
      next.add(path);
      stagedPaths = next;
    }
  }

  async function unstageChangeFile(path: string) {
    if (!(await ensureChangeRepoOpen())) return;
    const outcome = await repoStore.unstageFile(path);
    if (!reportFailure(outcome, "unstage file")) {
      const next = new Set(stagedPaths);
      next.delete(path);
      stagedPaths = next;
    }
  }

  async function stageChangePatch(patch: FilePatch, isStaging: boolean): Promise<boolean> {
    if (!(await ensureChangeRepoOpen())) return false;
    const outcome = await repoStore.stageSelectivePatch(patch, isStaging);
    return !reportFailure(outcome, isStaging ? "stage selection" : "unstage selection");
  }

  async function discardChangeFile(path: string) {
    if (!(await ensureChangeRepoOpen())) return;
    const target = repoStore.captureTarget();
    const confirmed = await askConfirm({
      title: "Discard changes",
      message: `Discard all unstaged changes in ${path}? This cannot be undone.`,
      confirmLabel: "Discard changes",
      destructive: true,
    });
    if (!confirmed) return;
    const outcome = await repoStore.discardChanges(path, target);
    if (!reportFailure(outcome, "discard changes")) {
      toastStore.info(`Discarded changes in ${path}`);
    }
  }

  function handleAddComment(draft: CoreCommentDraft) {
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      filePath: draft.filePath,
      startLine: draft.startLine,
      endLine: draft.endLine,
      side: draft.side,
      snippet: draft.snippet,
      note: draft.note,
    });
  }

  function handleUpdateComment(id: string, note: string) {
    reviewCommentsStore.update(reviewScopeKey, id, note);
  }

  function handleRemoveComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendReviewCommentsToThread() {
    if (reviewComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      let formatted = "";
      const { sent, text } = await dispatchReviewCommentsToAgent(
        reviewComments,
        {
          target: "mavi",
          label: wholeThread ? "Mavi thread changes" : `Mavi turn ${shownTurn} changes`,
        },
        {
          sendToTerminal: async () => false,
          sendToMavi: (promptText) => {
            formatted = promptText;
          },
        },
      );
      if (!sent || !text) return;
      const prompt = formatted || text;
      if (!threadKey) {
        toastStore.warning("No active thread to send review comments to.");
        return;
      }
      try {
        await maviStore.send(threadKey, prompt);
        reviewCommentsStore.clearScope(reviewScopeKey);
        toastStore.info("Sent review comments to thread.");
      } catch {
        maviStore.setDraft(threadKey, prompt);
        toastStore.info("Placed review comments in the thread draft.");
      }
    } finally {
      sendingComments = false;
    }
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
    {#if onToggleWide}
      <button
        type="button"
        class="gp-icon-btn"
        aria-label={wide ? "Restore changes width" : "Expand changes for split diff"}
        title={wide ? "Restore changes width" : "Expand changes for split diff"}
        aria-pressed={wide}
        data-testid="mavi-changes-wide-toggle"
        onclick={onToggleWide}
      >
        {#if wide}
          <Minimize2 size={14} aria-hidden="true" />
        {:else}
          <Maximize2 size={14} aria-hidden="true" />
        {/if}
      </button>
    {/if}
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
        {@const fileComments = reviewCommentsByFile.get(change.path) ?? []}
        {@const staged = isChangeStaged(change)}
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
              <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title="{fileComments.length} review comment{fileComments.length === 1 ? '' : 's'}">
                <MessageSquare size={10} aria-hidden="true" /> {fileComments.length}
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
                  {@const adapted = adaptChangeEdit(change.path, edit, {
                    isLocal: Boolean(root),
                    isDeletedFile: Boolean(change.code?.includes("D")),
                  })}
                  <div class="text-micro text-textMuted mb-1.5 mt-2.5 flex items-center gap-1.5">
                    <span class="font-medium text-textPrimary">{edit.toolName}</span>
                    {#if wholeThread}<span>· turn {edit.turn}</span>{/if}
                    <span>· {edit.state === "proposed" ? "proposed, waiting for you" : edit.state === "applying" ? "being applied" : edit.state === "not_applied" ? "not applied" : edit.state}</span>
                  </div>
                  {#if edit.hunks.length}
                    <div class="mavi-diff-frame flex flex-col min-h-0" class:mavi-diff-frame-wide={wide}>
                      <CoreDiffView
                        diff={adapted.diff}
                        filePath={adapted.filePath}
                        selectionResetKey={`mavi:${change.path}:${edit.toolId}`}
                        bind:viewMode={diffViewMode}
                        numbered={adapted.numbered}
                        readOnly={adapted.readOnly}
                        showToolbar={true}
                        showMinimap={wide}
                        showNotices={true}
                        showFileComments={true}
                        canStage={!adapted.readOnly}
                        isStaged={staged}
                        canDiscard={!adapted.readOnly}
                        canExpandContext={Boolean(root) && adapted.numbered}
                        commentsEnabled={true}
                        comments={fileComments}
                        onLoadFileContent={root ? loadFileContent : undefined}
                        onStageFile={adapted.readOnly ? undefined : () => stageChangeFile(change.path)}
                        onUnstageFile={adapted.readOnly ? undefined : () => unstageChangeFile(change.path)}
                        onStageHunk={adapted.readOnly ? undefined : stageChangePatch}
                        onStageLines={adapted.readOnly ? undefined : stageChangePatch}
                        onDiscardFile={adapted.readOnly ? undefined : () => discardChangeFile(change.path)}
                        onAddComment={handleAddComment}
                        onUpdateComment={handleUpdateComment}
                        onRemoveComment={handleRemoveComment}
                      />
                    </div>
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
                {:else if !patch.hasHunks}
                  <p class="text-meta text-textMuted">{change.code?.trim() ? "No textual difference against HEAD." : "The file matches HEAD again."}</p>
                {:else}
                  {@const adapted = adaptFilePatch(change.path, patch.patch, {
                    isLocal: Boolean(root),
                    truncated: patch.truncated,
                  })}
                  <div class="mavi-diff-frame flex flex-col min-h-0" class:mavi-diff-frame-wide={wide}>
                    <CoreDiffView
                      diff={adapted.diff}
                      filePath={adapted.filePath}
                      selectionResetKey={`mavi:patch:${patchKey(change)}`}
                      bind:viewMode={diffViewMode}
                      numbered={adapted.numbered}
                      readOnly={adapted.readOnly}
                      truncated={adapted.truncated}
                      truncationReason={adapted.truncationReason}
                      showToolbar={true}
                      showMinimap={wide}
                      showNotices={true}
                      showFileComments={true}
                      canStage={!adapted.readOnly}
                      isStaged={staged}
                      canDiscard={!adapted.readOnly}
                      canExpandContext={Boolean(root)}
                      commentsEnabled={true}
                      comments={fileComments}
                      onLoadFileContent={root ? loadFileContent : undefined}
                      onStageFile={adapted.readOnly ? undefined : () => stageChangeFile(change.path)}
                      onUnstageFile={adapted.readOnly ? undefined : () => unstageChangeFile(change.path)}
                      onStageHunk={adapted.readOnly ? undefined : stageChangePatch}
                      onStageLines={adapted.readOnly ? undefined : stageChangePatch}
                      onDiscardFile={adapted.readOnly ? undefined : () => discardChangeFile(change.path)}
                      onAddComment={handleAddComment}
                      onUpdateComment={handleUpdateComment}
                      onRemoveComment={handleRemoveComment}
                    />
                  </div>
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

  {#if reviewComments.length > 0}
    <footer class="mavi-review-bar flex items-center gap-2 shrink-0" data-testid="mavi-review-queue">
      <MessageSquare size={13} class="text-accent shrink-0" aria-hidden="true" />
      <span class="text-meta text-textPrimary truncate">
        {reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"} across {reviewCommentFileCount} file{reviewCommentFileCount === 1 ? "" : "s"}
      </span>
      <span class="ml-auto"></span>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        data-testid="mavi-review-send"
        disabled={sendingComments}
        onclick={() => void sendReviewCommentsToThread()}
      >
        <Send size={11} aria-hidden="true" /> Send to thread
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-review-clear"
        onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
      >
        <Trash2 size={11} aria-hidden="true" /> Clear
      </button>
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
    padding: 4px 12px 12px 16px;
  }
  .mavi-diff-frame {
    height: min(56vh, 460px);
    border: 1px solid var(--gp-edge);
    border-radius: var(--gp-r-sm);
    overflow: hidden;
    background: rgb(var(--c-bg) / 0.65);
  }
  .mavi-diff-frame-wide {
    height: min(68vh, 620px);
  }
  .mavi-review-bar {
    padding: 8px 12px;
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.9);
  }
</style>
