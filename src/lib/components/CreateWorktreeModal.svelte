<script module lang="ts">
  import type { ViewLoader } from "./LazyView.svelte";
  /**
   * The branch-name helper beside the new-branch field loads as its own chunk:
   * it is a convenience inside a modal, and imported eagerly it was one of the
   * modules that took `main` over the 640 KB production limit. Module scope,
   * because LazyView keys its cache on the loader's identity.
   */
  const loadBranchNameSuggestion: ViewLoader = () => import("./BranchNameSuggestion.svelte");
  const loadCompetitorHooksBanner: ViewLoader = () => import("./CompetitorHooksBanner.svelte");
  const loadWorktreeHooksEditor: ViewLoader = () => import("./WorktreeHooksEditor.svelte");
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import Checkbox from "./Checkbox.svelte";
  import ErrorNotice from "./ErrorNotice.svelte";
  import FormField from "./FormField.svelte";
  import LazyView from "./LazyView.svelte";
  import { guardedDismiss } from "./modalGuard";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { toastStore } from "../stores/toastStore";
  import { currentRepoPath, repoStore, type MutationOutcome } from "../stores/repoStore";
  import { repoScope } from "../repos/repoScope.svelte";
  import { reportFailure } from "../stores/mutationOutcome";
  import {
    type CompetitorHooksCandidate,
    type WorktreeHooksConfig,
    type WorktreeHooksPreview,
  } from "../branches/types";
  import { cloneHooksConfig, emptyHooksConfig } from "../worktrees/hooksEditor";
  import { notifyWorktreeSetupNotices } from "../worktrees/setupRequests";
  import {
    defaultWorktreeParentDir,
    suggestWorktreePath,
  } from "../worktrees/reviewQueue";
  import {
    FolderGit2,
    FolderOpen,
    LoaderCircle,
    Plus,
    RotateCcw,
    X,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
    onCreated,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    onCreated?: () => void | Promise<void>;
  } = $props();

  let newBranch = $state("");
  let startPoint = $state("");
  let parentDir = $state("");
  let newPath = $state("");
  let pathManuallyEdited = $state(false);
  let showAdvanced = $state(false);
  let cowCaches = $state(true);
  // The new worktree's DevMap index: a copy-on-write clone of the main
  // checkout's, then built for this worktree's own tree. The zero-copy pointer
  // is opt-in: only GitPulse reads it; the `devmap` agents run does not, and
  // DevMap's own hook cold-builds a full index beside it.
  let seedDevmap = $state(true);
  let zeroCopyDevmap = $state(false);
  let sparsePathsInput = $state("");
  // Repository hooks run shell commands from a file the working tree
  // controls, so they default on only when the exact file text was already
  // approved here; otherwise they stay off until asked for and approved.
  let runHooks = $state(false);
  let hooksPreview = $state<WorktreeHooksPreview | null>(null);
  let hooksError = $state<string | null>(null);
  let hooksBusy = $state(false);
  // Set once the user clicks the hooks checkbox, so an opening preview read
  // that resolves afterwards never overrides that choice.
  let hooksTouched = false;
  let hooksEditing = $state(false);
  let hooksDraft = $state<WorktreeHooksConfig>(emptyHooksConfig());
  // Conductor / Cursor worktree scripts found in the repository, offered for a
  // one-time import into `.waylode/hooks.json` when the modal opens.
  let competitorCandidates = $state<CompetitorHooksCandidate[]>([]);
  let selectedCompetitorFile = $state<string | null>(null);
  let competitorDismissed = $state(false);
  let competitorOverwriteConfirm = $state(false);
  let competitorBusy = $state(false);
  let competitorError = $state<string | null>(null);
  // Bumped by every preview read and by a repository switch: only the latest
  // read may apply its answer or clear the busy flag.
  let hooksPreviewSeq = 0;
  let isCreating = $state(false);
  let error = $state<string | null>(null);

  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      isCreating = false;
      error = null;
      newBranch = "";
      startPoint = "";
      parentDir = "";
      newPath = "";
      pathManuallyEdited = false;
      showAdvanced = false;
      cowCaches = true;
      seedDevmap = true;
      zeroCopyDevmap = false;
      sparsePathsInput = "";
      // The hooks consent belongs to the repository it was read for: a ticked
      // box and a preview of that repository's `.gitpulse/hooks` must not be
      // offered for approval under the next one.
      runHooks = false;
      hooksPreviewSeq += 1;
      hooksPreview = null;
      hooksError = null;
      hooksBusy = false;
      hooksTouched = false;
      hooksEditing = false;
      hooksDraft = emptyHooksConfig();
      competitorCandidates = [];
      selectedCompetitorFile = null;
      competitorDismissed = false;
      competitorOverwriteConfirm = false;
      competitorBusy = false;
      competitorError = null;
      onClose?.();
    },
  );

  const activeCompetitor = $derived(
    competitorCandidates.find((c) => c.source_file === selectedCompetitorFile) ??
      competitorCandidates[0] ??
      null,
  );

  $effect(() => {
    if (isOpen) {
      untrack(() => void detectCompetitorHooks());
      // Default the hooks checkbox to whether this repository's hooks file is
      // already approved; the backend still runs only approved exact content.
      hooksTouched = false;
      untrack(() => void readHooksPreview(true));
    }
  });

  async function detectCompetitorHooks() {
    const repo = $currentRepoPath;
    const epoch = tabScope.epoch;
    if (!repo || competitorDismissed) return;
    competitorBusy = true;
    competitorError = null;
    try {
      const detected = await invoke<CompetitorHooksCandidate[]>("cmd_detect_competitor_hooks", { repoPath: repo });
      if (!tabScope.isCurrent(epoch)) return;
      competitorCandidates = detected;
      selectedCompetitorFile = detected[0]?.source_file ?? null;
      competitorOverwriteConfirm = false;
    } catch (err: unknown) {
      if (tabScope.isCurrent(epoch)) competitorError = reportPanelError("worktrees", err);
    } finally {
      if (tabScope.isCurrent(epoch)) competitorBusy = false;
    }
  }

  async function importCompetitorHooks(candidate: CompetitorHooksCandidate) {
    const repo = $currentRepoPath;
    if (!repo) return;
    if (candidate.target_exists && !competitorOverwriteConfirm) {
      competitorOverwriteConfirm = true;
      return;
    }
    const epoch = tabScope.epoch;
    competitorBusy = true;
    competitorError = null;
    try {
      const imported = await invoke<WorktreeHooksPreview>("cmd_import_competitor_hooks", {
        repoPath: repo,
        sourceFile: candidate.source_file,
        overwrite: candidate.target_exists && competitorOverwriteConfirm,
        approve: true,
      });
      if (!tabScope.isCurrent(epoch)) return;
      // An in-flight preview read must not replace the imported file's answer.
      hooksPreviewSeq += 1;
      hooksPreview = imported;
      hooksDraft = cloneHooksConfig(imported.config);
      hooksEditing = false;
      hooksError = null;
      hooksBusy = false;
      runHooks = true;
      competitorDismissed = true;
      competitorCandidates = [];
      competitorOverwriteConfirm = false;
      toastStore.success(`Imported ${candidate.source_file} into ${imported.file}`);
    } catch (err: unknown) {
      if (tabScope.isCurrent(epoch)) competitorError = reportPanelError("worktrees", err);
    } finally {
      if (tabScope.isCurrent(epoch)) competitorBusy = false;
    }
  }

  function startEditingHooks() {
    hooksDraft = cloneHooksConfig(hooksPreview?.config);
    hooksEditing = true;
    hooksError = null;
  }

  function cancelEditingHooks() {
    hooksEditing = false;
    hooksDraft = cloneHooksConfig(hooksPreview?.config);
    hooksError = null;
  }

  async function saveEditedHooks() {
    const repo = $currentRepoPath;
    if (!repo) return;
    const epoch = tabScope.epoch;
    // An in-flight preview read must not replace the saved file's answer.
    hooksPreviewSeq += 1;
    hooksBusy = true;
    hooksError = null;
    try {
      const saved = await invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
        repoPath: repo,
        config: hooksDraft,
        approve: true,
      });
      if (!tabScope.isCurrent(epoch)) return;
      hooksPreview = saved;
      hooksDraft = cloneHooksConfig(saved.config);
      hooksEditing = false;
      toastStore.success(`Saved and approved ${saved.file}`);
    } catch (err: unknown) {
      const message = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) hooksError = message;
    } finally {
      if (tabScope.isCurrent(epoch)) hooksBusy = false;
    }
  }

  // Keep the sibling-path preview synced with branch and parent folder until
  // the user edits the destination path directly.
  $effect(() => {
    if (!isOpen) return;
    const repo = $currentRepoPath;
    if (!parentDir && repo) {
      parentDir = defaultWorktreeParentDir(repo);
    }
    if (!pathManuallyEdited) {
      newPath = suggestWorktreePath(repo, newBranch, parentDir);
    }
  });

  function showFailure(outcome: MutationOutcome, what: string, epoch: number) {
    if (outcome.ok) return;
    if (outcome.refused) {
      reportFailure(outcome, what);
      return;
    }
    const message = reportPanelError("worktrees", outcome.cause ?? outcome.error);
    if (tabScope.isCurrent(epoch)) error = message;
    else toastStore.error(`${what}: ${message}`);
  }

  async function pickParentDir() {
    if (isCreating) return;
    try {
      const folder = await invoke<string | null>("cmd_pick_folder");
      if (folder) {
        parentDir = folder;
        pathManuallyEdited = false;
        newPath = suggestWorktreePath($currentRepoPath, newBranch, folder);
      }
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    }
  }

  function resetSuggestedPath() {
    pathManuallyEdited = false;
    newPath = suggestWorktreePath($currentRepoPath, newBranch, parentDir);
  }

  async function readHooksPreview(initializeRunHooks = false) {
    const repo = $repoStore.currentPath;
    // A tab switch ends this read's claim on the consent state: its finally
    // must not clear the busy flag of whatever the next repository started.
    const epoch = tabScope.epoch;
    const seq = ++hooksPreviewSeq;
    hooksPreview = null;
    hooksError = null;
    if (!repo || (!initializeRunHooks && !runHooks)) {
      if (tabScope.isCurrent(epoch)) hooksBusy = false;
      return;
    }
    hooksBusy = true;
    try {
      const preview = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", { repoPath: repo });
      if (seq === hooksPreviewSeq && $repoStore.currentPath === repo && (runHooks || initializeRunHooks)) {
        hooksPreview = preview;
        if (!hooksEditing) hooksDraft = cloneHooksConfig(preview?.config);
        if (initializeRunHooks && !hooksTouched) {
          runHooks = Boolean(preview?.approved);
        }
      }
    } catch (err: unknown) {
      if (seq === hooksPreviewSeq && $repoStore.currentPath === repo && (runHooks || initializeRunHooks)) {
        hooksError = reportPanelError("worktrees", err);
      }
    } finally {
      if (seq === hooksPreviewSeq) {
        if (tabScope.isCurrent(epoch)) hooksBusy = false;
      }
    }
  }

  async function approveHooks() {
    const repo = $repoStore.currentPath;
    const shown = hooksPreview;
    if (!repo || !shown) return;
    const epoch = tabScope.epoch;
    hooksBusy = true;
    hooksError = null;
    try {
      await invoke("cmd_approve_worktree_hooks", { repoPath: repo, content: shown.content });
    } catch (err: unknown) {
      const message = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) hooksError = message;
    } finally {
      if (tabScope.isCurrent(epoch)) hooksBusy = false;
    }
    if (tabScope.isCurrent(epoch)) await readHooksPreview();
  }

  async function create() {
    const target = repoStore.captureTarget();
    const targetPath = newPath.trim();
    const branch = newBranch.trim();
    const base = startPoint.trim();
    const sparsePaths = sparsePathsInput
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!target || !targetPath || isCreating) return;
    const epoch = tabScope.epoch;
    isCreating = true;
    error = null;
    try {
      const outcome = await repoStore.addWorktree(
        {
          targetPath,
          newBranch: branch || null,
          startPoint: base || null,
          detach: !branch,
          cowCaches,
          runHooks,
          seedDevmap,
          zeroCopyDevmap,
          sparsePaths: sparsePaths.length > 0 ? sparsePaths : null,
        },
        target,
        true,
      );
      if (!outcome.ok) return showFailure(outcome, "Couldn't create the worktree", epoch);
      // Created, but not everything it was asked to do happened. Said now,
      // while the reader still knows which worktree they just made.
      notifyWorktreeSetupNotices(outcome.output ?? {}, "create", target?.path);
      if (!repoStore.targetIsActive(target)) return;
      newPath = "";
      newBranch = "";
      startPoint = "";
      sparsePathsInput = "";
      pathManuallyEdited = false;
      onClose?.();
      await onCreated?.();
    } finally {
      // A create started in the repository left behind has no say over the
      // new one's button; the switch already cleared the flag.
      if (tabScope.isCurrent(epoch)) isCreating = false;
    }
  }

  function requestClose() {
    guardedDismiss(isCreating || hooksBusy || competitorBusy, onClose);
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="create-worktree-modal-title"
    tabindex="-1"
    data-testid="create-worktree-modal"
    onclick={(e) => e.target === e.currentTarget && requestClose()}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/45 flex items-center justify-center p-4 gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-lg max-h-[85vh] gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-5 py-4 gp-section-edge flex items-center justify-between gap-3 shrink-0">
        <h2 id="create-worktree-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <FolderGit2 size={16} class="text-accent shrink-0" />
          <span>Create linked worktree</span>
        </h2>
        <button
          type="button"
          onclick={requestClose}
          disabled={isCreating || hooksBusy}
          aria-label="Close create worktree modal"
          class="gp-icon-btn disabled:opacity-40 disabled:cursor-not-allowed"
          data-size="sm"
        >
          <X size={14} />
        </button>
      </div>

      <form
        class="flex-1 min-h-0 flex flex-col"
        onsubmit={(e) => {
          e.preventDefault();
          void create();
        }}
      >
        <div class="flex-1 min-h-0 overflow-y-auto p-5 space-y-3.5">
          {#if error}
            <div class="gp-notice" data-tone="danger" role="alert" title={error}>{error}</div>
          {/if}

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <FormField label="New branch" class="min-w-0">
              {#snippet children({ id })}
                <input
                  {id}
                  bind:value={newBranch}
                  disabled={isCreating}
                  placeholder="new branch (optional)"
                  class="gp-field w-full min-w-0 font-mono"
                />
              {/snippet}
            </FormField>
            <FormField label="Start point" class="min-w-0">
              {#snippet children({ id })}
                <input
                  {id}
                  bind:value={startPoint}
                  disabled={isCreating}
                  placeholder="start point"
                  class="gp-field w-full min-w-0 font-mono"
                />
              {/snippet}
            </FormField>
          </div>

          <LazyView
            load={loadBranchNameSuggestion}
            name="branch name suggestions"
            props={{ onUse: (name: string) => (newBranch = name) }}
          />

          <FormField label="Parent folder">
            {#snippet children({ id })}
            <div class="flex items-center gap-2">
              <input
                {id}
                type="text"
                bind:value={parentDir}
                disabled={isCreating}
                placeholder="/path/to/parent/folder"
                class="gp-field flex-1 min-w-0 font-mono"
                oninput={() => {
                  if (!pathManuallyEdited) {
                    newPath = suggestWorktreePath($currentRepoPath, newBranch, parentDir);
                  }
                }}
              />
              <button
                type="button"
                onclick={() => void pickParentDir()}
                disabled={isCreating}
                title="Choose parent folder"
                aria-label="Choose parent folder"
                data-testid="worktree-pick-folder"
                class="gp-btn px-2.5! shrink-0"
              >
                <FolderOpen size={14} />
              </button>
            </div>
            {/snippet}
          </FormField>

          <div>
            <FormField label="Worktree path">
              {#snippet children({ id })}
                <input
                  {id}
                  bind:value={newPath}
                  disabled={isCreating}
                  placeholder="/absolute/path for the worktree"
                  required
                  oninput={() => (pathManuallyEdited = true)}
                  class="gp-field w-full font-mono"
                />
              {/snippet}
            </FormField>
            <div class="mt-1 flex items-center justify-between gap-2">
              <p class="text-micro text-textMuted">
                No branch name creates a detached checkout.
              </p>
              {#if pathManuallyEdited}
                <button
                  type="button"
                  onclick={resetSuggestedPath}
                  disabled={isCreating}
                  class="inline-flex items-center gap-1 text-micro text-accent hover:underline shrink-0"
                >
                  <RotateCcw size={10} />
                  <span>Reset to sibling preview</span>
                </button>
              {/if}
            </div>
          </div>

          {#if !competitorDismissed && activeCompetitor}
            <LazyView
              load={loadCompetitorHooksBanner}
              name="competitor hooks importer"
              props={{
                candidates: competitorCandidates,
                active: activeCompetitor,
                overwriteConfirm: competitorOverwriteConfirm,
                busy: competitorBusy,
                error: competitorError,
                onSelect: (sourceFile: string) => {
                  selectedCompetitorFile = sourceFile;
                  competitorOverwriteConfirm = false;
                },
                onDismiss: () => (competitorDismissed = true),
                onCancelOverwrite: () => (competitorOverwriteConfirm = false),
                onImport: (candidate: CompetitorHooksCandidate) => void importCompetitorHooks(candidate),
              }}
            />
          {/if}

          <details bind:open={showAdvanced} class="rounded-xl border border-edgeSoft bg-surface/50 px-3 py-2 text-meta" data-testid="worktree-advanced-options">
            <summary class="cursor-pointer select-none font-medium text-textMuted hover:text-textPrimary">
              Advanced options
            </summary>
            <div class="mt-3 space-y-2.5">
              <FormField label="Sparse checkout paths">
                {#snippet children({ id })}
                  <input
                    {id}
                    bind:value={sparsePathsInput}
                    disabled={isCreating}
                    placeholder="Optional, comma-separated (e.g. src/auth)"
                    aria-label="Sparse checkout paths"
                    class="gp-field w-full font-mono"
                  />
                {/snippet}
              </FormField>
              <Checkbox
                label="Share build caches (reflink / clonefile)"
                checked={cowCaches}
                disabled={isCreating}
                onchange={(next) => (cowCaches = next)}
              />
              <Checkbox
                label="Seed the code map index (copy-on-write clone, then built here)"
                checked={seedDevmap}
                disabled={isCreating}
                onchange={(next) => (seedDevmap = next)}
              />
              <Checkbox
                label="Link to the main code map instead of copying it (Waylode only)"
                description="Only Waylode reads the link; the code map tool that agents run does not, and builds a full index beside it."
                checked={zeroCopyDevmap}
                disabled={isCreating}
                onchange={(next) => (zeroCopyDevmap = next)}
              />
              <Checkbox
                label="Run repository hooks (.waylode/hooks)"
                checked={runHooks}
                disabled={isCreating}
                onchange={(next) => {
                  hooksTouched = true;
                  runHooks = next;
                  if (!next) hooksEditing = false;
                  void readHooksPreview();
                }}
              />
              {#if runHooks}
                <div class="rounded-xl bg-surface p-2 text-micro text-textMuted border border-edgeSoft space-y-1.5" data-testid="worktree-hooks-consent">
                  {#if hooksError}
                    <ErrorNotice
                      message={hooksError}
                      compact
                      retrying={hooksBusy}
                      onRetry={() => void (hooksEditing ? saveEditedHooks() : readHooksPreview())}
                      onDismiss={() => (hooksError = null)}
                      testId="worktrees-hooks-error"
                    />
                  {/if}
                  {#if hooksEditing}
                    <LazyView
                      load={loadWorktreeHooksEditor}
                      name="worktree hooks editor"
                      props={{
                        draft: hooksDraft,
                        busy: hooksBusy,
                        onChange: (next: WorktreeHooksConfig) => (hooksDraft = next),
                        onCancel: cancelEditingHooks,
                        onSave: () => void saveEditedHooks(),
                      }}
                    />
                  {:else if hooksBusy && !hooksPreview}
                    <p>Reading the hooks file…</p>
                  {:else if !hooksPreview && !hooksError}
                    <div class="flex items-center justify-between gap-2">
                      <p>This repository has no hooks file. Add <code class="font-mono">.waylode/hooks.json</code> to configure setup or teardown hooks.</p>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="worktree-hooks-edit-btn"
                        disabled={isCreating}
                        onclick={startEditingHooks}
                      >
                        Create hooks
                      </button>
                    </div>
                  {:else if hooksPreview}
                    <div class="flex items-start justify-between gap-1.5">
                      <p class="min-w-0">
                        {hooksPreview.file} runs these as shell commands in the new worktree, when merging, and before removing:
                      </p>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="worktree-hooks-edit-btn"
                        disabled={hooksBusy || isCreating}
                        onclick={startEditingHooks}
                      >
                        Edit
                      </button>
                    </div>
                    <pre class="mt-1 max-h-32 overflow-auto whitespace-pre-wrap font-mono text-textPrimary">{hooksPreview.content}</pre>
                    {#if hooksPreview.approved}
                      <p class="mt-1">Approved. Editing the file asks again.</p>
                    {:else}
                      <p class="mt-1">Not approved: nothing runs until you approve exactly this text.</p>
                      <button
                        type="button"
                        class="gp-btn mt-1"
                        data-variant="primary"
                        data-size="sm"
                        disabled={hooksBusy || isCreating}
                        onclick={approveHooks}
                      >
                        Approve these hooks
                      </button>
                    {/if}
                  {/if}
                </div>
              {/if}
            </div>
          </details>
        </div>

        <div class="px-5 py-3 gp-section-edge bg-surfaceHover/30 flex items-center justify-end gap-2 shrink-0">
          <button
            type="button"
            onclick={requestClose}
            disabled={isCreating || hooksBusy}
            class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed"
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={isCreating || !newPath.trim()}
            class="gp-btn-primary inline-flex items-center gap-1.5"
          >
            {#if isCreating}
              <LoaderCircle size={13} class="animate-spin" />
              <span>Adding…</span>
            {:else}
              <Plus size={13} />
              <span>Add worktree</span>
            {/if}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
