<script lang="ts">
  /**
   * Embedded DiffViewer workspace inside Mavi, scoped to a local thread's
   * worktree `root`. Provides:
   * - Turn checkpoint header bar (`listTurnCheckpoints`, `diffTurnCheckpoint`,
   *   `restoreTurnCheckpoint` -> `cmd_restore_turn_checkpoint`)
   * - Embedded `DiffViewer.svelte` with syntax highlighting, split/unified view,
   *   anchored multi-line comments sent straight to `activeThreadKey`, and hunk staging
   * - Compact worktree commit & file-discard bar (`cmd_stage_file`,
   *   `cmd_unstage_file`, `cmd_discard_changes`, `cmd_commit`) bound to `root`
   */
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    Check,
    GitCommitHorizontal,
    History,
    RefreshCw,
    RotateCcw,
    Trash2,
    X,
  } from "@lucide/svelte";
  import DiffViewer from "../DiffViewer.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { invoke } from "../../ipc/invoke";
  import type { DiffPayload, FileStatus } from "../../repos/storeTypes";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { formatError } from "../../ui/formatError";
  import {
    diffTurnCheckpoint,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    type TurnCheckpointDiff,
    type TurnCheckpointSummary,
  } from "../../diff/turnCheckpoints";

  let {
    root,
    threadKey,
    filePath,
    turnRefreshKey = 0,
    onClose,
  }: {
    root: string;
    threadKey: string;
    filePath: string | null;
    /** Bumped when a turn finishes so checkpoints and statuses refresh. */
    turnRefreshKey?: number;
    onClose?: () => void;
  } = $props();

  // --- Worktree status & file diff state ------------------------------------
  let worktreeStatuses = $state<FileStatus[]>([]);
  let isStaged = $state(false);
  let ignoreWhitespace = $state(false);
  let fileDiff = $state<DiffPayload | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let statusGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  // --- Turn checkpoint state ------------------------------------------------
  let checkpoints = $state<TurnCheckpointSummary[]>([]);
  let checkpointsLoading = $state(false);
  let selectedCheckpointId = $state<string | null>(null);
  let againstPrevious = $state(true);
  let checkpointDiff = $state<TurnCheckpointDiff | null>(null);
  let checkpointDiffLoading = $state(false);
  let checkpointDiffError = $state<string | null>(null);
  let confirmRestore = $state(false);
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);
  let checkpointListGuard: AsyncGuard | null = null;
  let checkpointDiffGuard: AsyncGuard | null = null;

  // --- Compact commit & discard bar state -----------------------------------
  let commitMessage = $state("");
  let committing = $state(false);
  let commitError = $state<string | null>(null);
  let commitSecretBlocked = $state(false);
  let confirmDiscard = $state(false);
  let mutatingFile = $state(false);

  const selectedCheckpoint = $derived(
    selectedCheckpointId
      ? (checkpoints.find((c) => c.id === selectedCheckpointId) ?? null)
      : null,
  );
  const previousCheckpointId = $derived.by(() => {
    if (!selectedCheckpoint) return null;
    const idx = checkpoints.findIndex((c) => c.id === selectedCheckpoint.id);
    if (idx === -1 || idx + 1 >= checkpoints.length) return null;
    return checkpoints[idx + 1].id;
  });

  const fileEntries = $derived(
    filePath ? worktreeStatuses.filter((s) => s.path === filePath) : [],
  );
  const hasStagedForFile = $derived(fileEntries.some((s) => s.is_staged));
  const hasUnstagedForFile = $derived(fileEntries.some((s) => !s.is_staged));
  const stagedCount = $derived(worktreeStatuses.filter((s) => s.is_staged).length);

  function normalizePath(p: string | null | undefined): string {
    return (p ?? "").replace(/\/+$/, "");
  }

  function syncActiveRepoIfSame(): void {
    if (normalizePath($currentRepoPath) === normalizePath(root)) {
      void repoStore.refresh(root, "status");
    }
  }

  async function loadStatuses(): Promise<void> {
    statusGuard?.cancel();
    const guard = createAsyncGuard();
    statusGuard = guard;
    try {
      const next = await invoke<FileStatus[]>("cmd_get_status", { repoPath: root });
      if (!guard.isLive()) return;
      worktreeStatuses = next;
      if (filePath) {
        const entries = next.filter((s) => s.path === filePath);
        const hasStaged = entries.some((s) => s.is_staged);
        const hasUnstaged = entries.some((s) => !s.is_staged);
        if (isStaged && !hasStaged && hasUnstaged) isStaged = false;
        else if (!isStaged && !hasUnstaged && hasStaged) isStaged = true;
      }
    } catch {
      if (guard.isLive()) worktreeStatuses = [];
    }
  }

  async function loadFileDiff(): Promise<void> {
    diffGuard?.cancel();
    if (!filePath || selectedCheckpointId !== null) {
      fileDiff = null;
      diffLoading = false;
      diffError = null;
      return;
    }
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const payload = await invoke<DiffPayload>("cmd_get_file_diff", {
        repoPath: root,
        filePath,
        isStaged,
        ignoreWhitespace,
      });
      if (guard.isLive()) fileDiff = payload;
    } catch (err) {
      if (guard.isLive()) diffError = formatError(err);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function loadCheckpoints(): Promise<void> {
    checkpointListGuard?.cancel();
    const guard = createAsyncGuard();
    checkpointListGuard = guard;
    checkpointsLoading = true;
    try {
      const list = await listTurnCheckpoints(root, 50);
      if (!guard.isLive()) return;
      checkpoints = list.entries;
      if (selectedCheckpointId && !list.entries.some((e) => e.id === selectedCheckpointId)) {
        selectedCheckpointId = null;
        checkpointDiff = null;
      }
    } catch {
      if (guard.isLive()) checkpoints = [];
    } finally {
      if (guard.isLive()) checkpointsLoading = false;
    }
  }

  async function loadCheckpointDiff(): Promise<void> {
    checkpointDiffGuard?.cancel();
    const cp = selectedCheckpoint;
    if (!cp) {
      checkpointDiff = null;
      checkpointDiffLoading = false;
      checkpointDiffError = null;
      return;
    }
    const against = againstPrevious ? previousCheckpointId : null;
    if (against === null && cp.parent === null) {
      checkpointDiff = {
        id: cp.id,
        against: null,
        base_commit: cp.commit,
        commit: cp.commit,
        patch: "",
        truncated: false,
        redacted: false,
      };
      checkpointDiffLoading = false;
      checkpointDiffError = null;
      return;
    }
    const guard = createAsyncGuard();
    checkpointDiffGuard = guard;
    checkpointDiffLoading = true;
    checkpointDiffError = null;
    try {
      const diff = await diffTurnCheckpoint(root, cp.id, against);
      if (guard.isLive()) checkpointDiff = diff;
    } catch (err) {
      if (guard.isLive()) checkpointDiffError = formatError(err);
    } finally {
      if (guard.isLive()) checkpointDiffLoading = false;
    }
  }

  // Refresh statuses and checkpoints when root or turnRefreshKey changes.
  $effect(() => {
    void root;
    void turnRefreshKey;
    untrack(() => {
      void loadStatuses();
      void loadCheckpoints();
    });
    return () => {
      statusGuard?.cancel();
      checkpointListGuard?.cancel();
    };
  });

  // Reset file-local UI when the selected file changes.
  $effect(() => {
    void filePath;
    untrack(() => {
      confirmDiscard = false;
      selectedCheckpointId = null;
      confirmRestore = false;
      restoreError = null;
    });
  });

  // Load working-tree file diff when filePath, staged side, whitespace, or mode changes.
  $effect(() => {
    void root;
    void filePath;
    void isStaged;
    void ignoreWhitespace;
    void selectedCheckpointId;
    untrack(() => {
      void loadFileDiff();
    });
    return () => diffGuard?.cancel();
  });

  // Load checkpoint diff when checkpoint selection or compare mode changes.
  $effect(() => {
    void root;
    void selectedCheckpointId;
    void againstPrevious;
    untrack(() => {
      confirmRestore = false;
      restoreError = null;
      void loadCheckpointDiff();
    });
    return () => checkpointDiffGuard?.cancel();
  });

  async function handleWorktreeMutated(): Promise<void> {
    await loadStatuses();
    await loadFileDiff();
    syncActiveRepoIfSame();
  }

  async function handleStageToggle(): Promise<void> {
    if (!filePath || mutatingFile) return;
    mutatingFile = true;
    try {
      await invoke(isStaged ? "cmd_unstage_file" : "cmd_stage_file", {
        repoPath: root,
        filePath,
      });
      await handleWorktreeMutated();
    } catch (err) {
      toastStore.error(`${isStaged ? "Couldn't unstage" : "Couldn't stage"} ${filePath}: ${formatError(err)}`);
    } finally {
      mutatingFile = false;
    }
  }

  async function handleDiscardFile(): Promise<void> {
    if (!filePath || mutatingFile) return;
    mutatingFile = true;
    try {
      await invoke("cmd_discard_changes", {
        repoPath: root,
        filePath,
      });
      confirmDiscard = false;
      toastStore.success(`Discarded changes in ${filePath}.`);
      await handleWorktreeMutated();
    } catch (err) {
      toastStore.error(`Couldn't discard ${filePath}: ${formatError(err)}`);
    } finally {
      mutatingFile = false;
    }
  }

  async function handleCommit(allowSecrets = false): Promise<void> {
    const msg = commitMessage.trim();
    if (!msg || stagedCount === 0 || committing) return;
    committing = true;
    commitError = null;
    commitSecretBlocked = false;
    try {
      await invoke("cmd_commit", {
        repoPath: root,
        message: msg,
        amend: false,
        allowSecrets,
      });
      commitMessage = "";
      toastStore.success("Committed staged changes to worktree.");
      await handleWorktreeMutated();
      await loadCheckpoints();
    } catch (err) {
      const formatted = formatError(err);
      commitError = formatted;
      commitSecretBlocked =
        formatted.toLowerCase().includes("secret_scan_blocked") ||
        formatted.toLowerCase().includes("secret");
    } finally {
      committing = false;
    }
  }

  async function handleRestoreCheckpoint(force = false): Promise<void> {
    const cp = selectedCheckpoint;
    if (!cp || restoring) return;
    restoring = true;
    restoreError = null;
    try {
      const restored = await restoreTurnCheckpoint(root, cp.ref_name, {
        worktreePath: root,
        force,
      });
      confirmRestore = false;
      selectedCheckpointId = null;
      toastStore.success(
        `Restored "${cp.label || cp.id}". Undo snapshot saved (${restored.op_snapshot_ref}).`,
      );
      await handleWorktreeMutated();
      await loadCheckpoints();
    } catch (err) {
      restoreError = formatError(err);
    } finally {
      restoring = false;
    }
  }
</script>

<section
  class="mavi-embedded-review flex flex-1 flex-col min-w-0 min-h-0 h-full bg-background"
  aria-label="Embedded diff review workspace"
  data-testid="mavi-embedded-review"
>
  <!-- Turn checkpoint bar -->
  <div
    class="mavi-turn-bar flex shrink-0 flex-wrap items-center gap-1.5 px-2.5 py-1.5 font-sans text-xs"
    data-testid="mavi-turn-checkpoint-bar"
  >
    <div class="gp-segmented" role="group" aria-label="Diff source">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={selectedCheckpointId === null ? "true" : "false"}
        aria-pressed={selectedCheckpointId === null}
        onclick={() => (selectedCheckpointId = null)}
      >
        Working tree
      </button>
      {#if checkpoints.length > 0}
        <button
          type="button"
          class="gp-seg-btn flex items-center gap-1"
          data-active={selectedCheckpointId !== null ? "true" : "false"}
          aria-pressed={selectedCheckpointId !== null}
          onclick={() => {
            if (selectedCheckpointId === null && checkpoints[0]) {
              selectedCheckpointId = checkpoints[0].id;
            }
          }}
        >
          <History size={11} aria-hidden="true" />
          <span>Checkpoints ({checkpoints.length})</span>
        </button>
      {/if}
    </div>

    {#if checkpoints.length > 0}
      <select
        class="gp-select text-micro max-w-52"
        aria-label="Select turn checkpoint"
        data-testid="mavi-checkpoint-select"
        value={selectedCheckpointId ?? ""}
        onchange={(e) => {
          const val = (e.currentTarget as HTMLSelectElement).value;
          selectedCheckpointId = val || null;
        }}
      >
        <option value="">Live working tree</option>
        {#each checkpoints as cp (cp.id)}
          <option value={cp.id}>
            {cp.label || cp.id} · {formatRelativeTurnTime(cp.created_at)} (+{cp.additions}/−{cp.deletions})
          </option>
        {/each}
      </select>
    {:else if !checkpointsLoading}
      <span class="text-micro text-textMuted">No turn checkpoints yet</span>
    {/if}

    {#if selectedCheckpoint}
      {#if previousCheckpointId && selectedCheckpoint.parent !== null}
        <div class="gp-segmented" role="group" aria-label="Checkpoint comparison base">
          <button
            type="button"
            class="gp-seg-btn text-micro"
            data-active={againstPrevious ? "true" : "false"}
            aria-pressed={againstPrevious}
            onclick={() => (againstPrevious = true)}
          >
            Prev turn
          </button>
          <button
            type="button"
            class="gp-seg-btn text-micro"
            data-active={!againstPrevious ? "true" : "false"}
            aria-pressed={!againstPrevious}
            onclick={() => (againstPrevious = false)}
          >
            Since HEAD
          </button>
        </div>
      {/if}

      {#if !confirmRestore}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          data-testid="mavi-restore-turn-btn"
          disabled={restoring}
          onclick={() => {
            restoreError = null;
            confirmRestore = true;
          }}
        >
          <RotateCcw size={12} aria-hidden="true" />
          <span>Restore turn</span>
        </button>
      {:else}
        <span class="flex items-center gap-1" data-testid="mavi-restore-turn-confirm">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            disabled={restoring}
            onclick={() => void handleRestoreCheckpoint(false)}
          >
            {restoring ? "Restoring…" : "Confirm restore"}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            disabled={restoring}
            onclick={() => {
              confirmRestore = false;
              restoreError = null;
            }}
          >
            Cancel
          </button>
        </span>
      {/if}
    {/if}

    <div class="ml-auto flex items-center gap-1">
      {#if selectedCheckpointId === null && filePath && (hasStagedForFile || hasUnstagedForFile)}
        <div class="gp-segmented" role="group" aria-label="Index side">
          <button
            type="button"
            class="gp-seg-btn text-micro"
            data-active={!isStaged ? "true" : "false"}
            aria-pressed={!isStaged}
            disabled={!hasUnstagedForFile}
            onclick={() => (isStaged = false)}
          >
            Unstaged
          </button>
          <button
            type="button"
            class="gp-seg-btn text-micro"
            data-active={isStaged ? "true" : "false"}
            aria-pressed={isStaged}
            disabled={!hasStagedForFile}
            onclick={() => (isStaged = true)}
          >
            Staged
          </button>
        </div>
      {/if}
      <button
        type="button"
        class="gp-icon-btn text-textMuted"
        data-size="sm"
        title="Refresh worktree status and checkpoints"
        aria-label="Refresh worktree status and checkpoints"
        onclick={() => {
          void loadStatuses();
          void loadFileDiff();
          void loadCheckpoints();
        }}
      >
        <RefreshCw size={12} aria-hidden="true" />
      </button>
      {#if onClose}
        <button
          type="button"
          class="gp-icon-btn text-textMuted"
          data-size="sm"
          title="Collapse embedded diff viewer"
          aria-label="Collapse embedded diff viewer"
          onclick={onClose}
        >
          <X size={13} aria-hidden="true" />
        </button>
      {/if}
    </div>
  </div>

  {#if restoreError}
    <div class="gp-notice flex shrink-0 flex-wrap items-center gap-2 mx-2.5 mt-1.5 text-meta" data-tone="danger" role="alert">
      <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
      <span class="min-w-0 flex-1">{restoreError}</span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={restoring}
        onclick={() => void handleRestoreCheckpoint(true)}
      >
        Force restore
      </button>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        data-variant="ghost"
        onclick={() => (restoreError = null)}
      >
        Dismiss
      </button>
    </div>
  {/if}

  <!-- Embedded DiffViewer -->
  <div class="flex-1 min-h-0 flex flex-col overflow-hidden">
    {#if selectedCheckpoint}
      <DiffViewer
        embedded={true}
        readOnly={true}
        repoPath={root}
        activeThreadKey={threadKey}
        selectedFilePath={null}
        diffText={checkpointDiff?.patch ?? ""}
        diffTruncated={checkpointDiff?.truncated ?? false}
        diffTruncationReason={checkpointDiff?.truncated ? "was truncated at the checkpoint diff limit" : null}
        diffPending={checkpointDiffLoading}
        diffError={checkpointDiffError}
        onRetryDiff={() => void loadCheckpointDiff()}
      />
    {:else if filePath}
      <DiffViewer
        embedded={true}
        repoPath={root}
        activeThreadKey={threadKey}
        selectedFilePath={filePath}
        selectedIsStaged={isStaged}
        diffText={fileDiff?.text ?? ""}
        diffTruncated={fileDiff?.truncated ?? false}
        diffTruncationReason={fileDiff?.truncation_reason ?? null}
        diffPending={diffLoading}
        diffError={diffError}
        statuses={worktreeStatuses}
        {ignoreWhitespace}
        onIgnoreWhitespaceChange={(next) => (ignoreWhitespace = next)}
        onMutate={handleWorktreeMutated}
        onRetryDiff={() => void loadFileDiff()}
      />
    {:else}
      <div class="flex flex-1 items-center justify-center p-6 text-xs text-textMuted">
        Select a file from the changes list to inspect its diff, stage hunks, or leave review comments.
      </div>
    {/if}
  </div>

  <!-- Compact commit and file-discard bar bound to thread root -->
  {#if selectedCheckpointId === null}
    <footer
      class="mavi-commit-bar shrink-0 px-2.5 py-2 font-sans text-xs space-y-1.5"
      data-testid="mavi-commit-discard-bar"
    >
      {#if commitError}
        <div class="gp-notice flex flex-wrap items-center gap-2 text-meta" data-tone="danger" role="alert">
          <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
          <span class="min-w-0 flex-1">{commitError}</span>
          {#if commitSecretBlocked}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={committing}
              data-testid="mavi-commit-allow-secrets-btn"
              onclick={() => void handleCommit(true)}
            >
              Commit anyway
            </button>
          {/if}
        </div>
      {/if}

      <div class="flex flex-wrap items-center gap-1.5">
        {#if filePath && fileEntries.length > 0}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            data-testid="mavi-stage-file-btn"
            disabled={mutatingFile}
            onclick={() => void handleStageToggle()}
          >
            <Check size={12} aria-hidden="true" />
            <span>{isStaged ? "Unstage file" : "Stage file"}</span>
          </button>

          {#if !confirmDiscard}
            <button
              type="button"
              class="gp-btn shrink-0 text-danger"
              data-size="sm"
              data-variant="ghost"
              data-testid="mavi-discard-file-btn"
              disabled={mutatingFile}
              onclick={() => (confirmDiscard = true)}
            >
              <Trash2 size={12} aria-hidden="true" />
              <span>Discard</span>
            </button>
          {:else}
            <span class="flex items-center gap-1" data-testid="mavi-discard-confirm">
              <button
                type="button"
                class="gp-btn shrink-0 text-danger"
                data-size="sm"
                disabled={mutatingFile}
                onclick={() => void handleDiscardFile()}
              >
                Confirm discard
              </button>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-variant="ghost"
                disabled={mutatingFile}
                onclick={() => (confirmDiscard = false)}
              >
                Cancel
              </button>
            </span>
          {/if}
        {/if}

        <span class="gp-chip shrink-0" data-kind="count" data-tone={stagedCount > 0 ? "ok" : "neutral"}>
          {stagedCount} staged
        </span>

        <input
          type="text"
          class="gp-field min-w-36 flex-1 text-xs py-1!"
          placeholder={stagedCount > 0 ? "Commit message for worktree…" : "Stage hunks or files to commit…"}
          aria-label="Worktree commit message"
          data-testid="mavi-commit-input"
          bind:value={commitMessage}
          onkeydown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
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
          <GitCommitHorizontal size={12} aria-hidden="true" />
          <span>{committing ? "Committing…" : "Commit"}</span>
        </button>
      </div>
    </footer>
  {/if}
</section>

<style>
  .mavi-turn-bar {
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.7);
  }
  .mavi-commit-bar {
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.8);
  }
</style>
