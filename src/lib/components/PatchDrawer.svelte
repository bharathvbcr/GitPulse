<script lang="ts">
  import { untrack } from "svelte";
  import { fade, fly } from "svelte/transition";
  import {
    AlertTriangle,
    CheckCircle2,
    Download,
    FileCode2,
    FolderOutput,
    FolderUp,
    GitCommit,
    Loader2,
    RefreshCw,
    X,
  } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { saveExport } from "../desktop/saveFile";
  import { displayName } from "../repos/paths";
  import { formatError } from "../ui/formatError";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { DURATION_MS, EXIT_MS } from "../motion/tokens";
  import Checkbox from "./Checkbox.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import OperationBanner from "./OperationBanner.svelte";
  import {
    applyPatchSession,
    closePatchSession,
    dryRunBadgeLabel,
    dryRunBadgeTone,
    exportPatchSeriesToFolder,
    openPatchSession,
    previewExportPatch,
    selectedPatchIndices,
    summarizePatchQueue,
  } from "../patches/client";
  import type {
    PatchApplyMode,
    PatchDrawerTab,
    PatchExportOptions,
    PatchExportPreview,
    PatchExportSource,
    PatchSessionSnapshot,
  } from "../patches/types";

  let {
    isOpen = false,
    initialTab = "export" as PatchDrawerTab,
    initialCommitId = null as string | null,
    onClose,
  }: {
    isOpen?: boolean;
    initialTab?: PatchDrawerTab;
    initialCommitId?: string | null;
    onClose?: () => void;
  } = $props();

  let activeTab = $state<PatchDrawerTab>("export");

  // Export tab state
  let exportSource = $state<PatchExportSource>("single_commit");
  let commitId = $state("HEAD");
  let baseRef = $state("HEAD~1");
  let headRef = $state("HEAD");
  let subjectPrefix = $state("PATCH");
  let rerollText = $state("");
  let coverLetter = $state(false);
  let exportLoading = $state(false);
  let exportSaving = $state(false);
  let exportError = $state<string | null>(null);
  let exportPreview = $state<PatchExportPreview | null>(null);
  let exportNotice = $state<string | null>(null);

  // Apply tab state
  let session = $state<PatchSessionSnapshot | null>(null);
  let checkedMap = $state<Record<number, boolean>>({});
  let selectedQueueIndex = $state<number>(0);
  let applyMode = $state<PatchApplyMode>("mailbox");
  let threeWay = $state(true);
  let rejectFlag = $state(false);
  let signoffFlag = $state(false);
  let applyLoading = $state(false);
  let applyRunning = $state(false);
  let applyError = $state<string | null>(null);
  let applyNotice = $state<string | null>(null);

  const repoPath = $derived($repoStore.currentPath);
  const repoLabel = $derived(repoPath ? displayName(repoPath) : "No repository");
  const activeMailboxOp = $derived(
    $repoStore.operation.operation?.kind === "ApplyMailbox" ? $repoStore.operation : null,
  );
  const queueSummary = $derived(
    session ? summarizePatchQueue(session.patches) : { total: 0, clean: 0, threeWay: 0, conflicts: 0 },
  );
  const selectedIndices = $derived(
    session ? selectedPatchIndices(session.patches, checkedMap) : [],
  );
  const activePatchItem = $derived(
    session?.patches.find((p) => p.index === selectedQueueIndex) ?? session?.patches[0] ?? null,
  );

  let lastOpenKey = "";
  $effect(() => {
    if (!isOpen) {
      lastOpenKey = "";
      return;
    }
    const key = `${initialTab}:${initialCommitId ?? ""}:${repoPath ?? ""}`;
    if (key === lastOpenKey) return;
    lastOpenKey = key;
    untrack(() => {
      activeTab = initialTab;
      exportError = null;
      exportNotice = null;
      applyError = null;
      applyNotice = null;
      if (initialCommitId) {
        exportSource = "single_commit";
        commitId = initialCommitId;
      } else if ($repoStore.selectedCommitId && exportSource === "single_commit") {
        commitId = $repoStore.selectedCommitId;
      }
      if (initialTab === "export" && repoPath) {
        void runExportPreview();
      }
    });
  });

  function buildExportOptions(): PatchExportOptions {
    const parsedReroll = rerollText.trim() ? Number.parseInt(rerollText.trim(), 10) : null;
    return {
      source: exportSource,
      commit_id: exportSource === "single_commit" ? commitId.trim() || "HEAD" : null,
      base_ref: exportSource === "commit_range" ? baseRef.trim() || "HEAD~1" : null,
      head_ref: exportSource === "commit_range" ? headRef.trim() || "HEAD" : null,
      subject_prefix: subjectPrefix.trim() ? subjectPrefix.trim() : null,
      reroll_count: parsedReroll !== null && Number.isFinite(parsedReroll) ? parsedReroll : null,
      cover_letter: coverLetter,
    };
  }

  async function runExportPreview() {
    if (!repoPath || exportLoading) return;
    exportLoading = true;
    exportError = null;
    exportNotice = null;
    try {
      exportPreview = await previewExportPatch(repoPath, buildExportOptions());
    } catch (err) {
      exportPreview = null;
      exportError = formatError(err);
    } finally {
      exportLoading = false;
    }
  }

  async function handleSaveSingleFile(kind: "patch" | "mailbox") {
    if (!exportPreview || !exportPreview.combined_patch || exportSaving) return;
    exportSaving = true;
    exportError = null;
    try {
      const ext = kind === "mailbox" ? ".mbox" : ".patch";
      const baseName = exportPreview.suggested_name.replace(/\.(patch|mbox)$/i, "");
      const outcome = await saveExport({
        kind,
        fileName: `${baseName}${ext}`,
        data: exportPreview.combined_patch,
      });
      if (outcome.status === "saved") {
        exportNotice = `Saved ${outcome.fileName}.`;
        toastStore.info(`Saved ${outcome.fileName}`);
      } else if (outcome.status === "requested") {
        exportNotice = `Download requested for ${outcome.fileName}.`;
      }
    } catch (err) {
      exportError = formatError(err);
      toastStore.error(exportError);
    } finally {
      exportSaving = false;
    }
  }

  async function handleExportFolder() {
    if (!repoPath || exportSaving) return;
    if (exportSource === "working_tree" || exportSource === "staged") return;
    exportSaving = true;
    exportError = null;
    exportNotice = null;
    try {
      const result = await exportPatchSeriesToFolder(repoPath, buildExportOptions());
      if (!result) return;
      exportNotice = `Wrote ${result.files.length} patch ${result.files.length === 1 ? "file" : "files"} to ${result.folder_name}.`;
      toastStore.info(exportNotice);
    } catch (err) {
      exportError = formatError(err);
      toastStore.error(exportError);
    } finally {
      exportSaving = false;
    }
  }

  async function handleOpenFiles() {
    if (!repoPath || applyLoading) return;
    applyLoading = true;
    applyError = null;
    applyNotice = null;
    try {
      const prevId = session?.session_id ?? null;
      const next = await openPatchSession(repoPath);
      if (!next) return;
      if (prevId) {
        void closePatchSession(prevId).catch(() => {});
      }
      session = next;
      const initialChecked: Record<number, boolean> = {};
      for (const item of next.patches) {
        initialChecked[item.index] = true;
      }
      checkedMap = initialChecked;
      selectedQueueIndex = next.patches[0]?.index ?? 0;
      const allHaveMailboxHeaders = next.patches.every((p) => p.has_mailbox_headers);
      if (!allHaveMailboxHeaders && applyMode === "mailbox") {
        applyMode = "working_tree";
      }
    } catch (err) {
      applyError = formatError(err);
      toastStore.error(applyError);
    } finally {
      applyLoading = false;
    }
  }

  async function handleClearSession() {
    const id = session?.session_id;
    session = null;
    checkedMap = {};
    selectedQueueIndex = 0;
    applyError = null;
    applyNotice = null;
    if (id) {
      void closePatchSession(id).catch(() => {});
    }
  }

  function setAllChecked(value: boolean) {
    if (!session) return;
    const next: Record<number, boolean> = {};
    for (const item of session.patches) {
      next[item.index] = value;
    }
    checkedMap = next;
  }

  function toggleItemChecked(index: number) {
    checkedMap = { ...checkedMap, [index]: checkedMap[index] === false };
  }

  async function handleApplySelected() {
    if (!repoPath || !session || selectedIndices.length === 0 || applyRunning) return;
    applyRunning = true;
    applyError = null;
    applyNotice = null;
    try {
      const guarded = await applyPatchSession({
        repoPath,
        sessionId: session.session_id,
        selectedIndices,
        mode: applyMode,
        threeWay,
        reject: applyMode !== "mailbox" && rejectFlag,
        signoff: applyMode === "mailbox" && signoffFlag,
      });
      const res = guarded.output;
      await repoStore.refresh(repoPath);
      if (res.stopped_on_conflict) {
        applyError = res.message || "Mailbox apply stopped on a conflict. Resolve conflicts or use Abort / Skip / Continue.";
        toastStore.error("Patch application stopped on a conflict.");
      } else {
        applyNotice = res.message;
        toastStore.info(res.message);
      }
    } catch (err) {
      applyError = formatError(err);
      toastStore.error(applyError);
      await repoStore.refresh(repoPath);
    } finally {
      applyRunning = false;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && isOpen) {
      event.preventDefault();
      onClose?.();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <div
    class="fixed inset-0 flex justify-end"
    style="z-index: {LAYERS.MODAL};"
    role="presentation"
  >
    <!-- Backdrop -->
    <button
      type="button"
      aria-label="Close patch drawer"
      class="fixed inset-0 bg-black/45 cursor-default"
      in:fade={backdropFade}
      out:fade={backdropFadeOut}
      onclick={() => onClose?.()}
    ></button>

    <!-- Slide-over Drawer -->
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-label="Patch drawer"
      in:fly={{ x: 40, duration: DURATION_MS.fast }}
      out:fly={{ x: 40, duration: EXIT_MS.fast }}
      class="relative flex h-full w-full max-w-5xl flex-col bg-surface text-textPrimary shadow-float"
    >
      <!-- Header -->
      <header class="flex items-center justify-between gap-3 bg-surface px-4 py-3 shrink-0">
        <div class="flex items-center gap-3 min-w-0">
          <div class="flex items-center gap-2 min-w-0">
            <FileCode2 size={16} class="shrink-0 text-accent" />
            <h2 class="text-sm font-semibold text-textPrimary truncate">Patches</h2>
            <span class="gp-chip text-micro font-mono truncate">{repoLabel}</span>
          </div>
          <div class="flex items-center rounded-md border border-border/65 bg-background p-0.5" role="tablist" aria-label="Patch workflow mode">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "export"}
              class="rounded px-2.5 py-1 text-meta font-medium transition-colors {activeTab === 'export' ? 'bg-surface text-textPrimary shadow-xs' : 'text-textMuted hover:text-textPrimary'}"
              onclick={() => { activeTab = "export"; if (repoPath && !exportPreview) void runExportPreview(); }}
            >
              Export
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "apply"}
              class="rounded px-2.5 py-1 text-meta font-medium transition-colors {activeTab === 'apply' ? 'bg-surface text-textPrimary shadow-xs' : 'text-textMuted hover:text-textPrimary'}"
              onclick={() => { activeTab = "apply"; }}
            >
              Apply
              {#if session && session.patches.length > 0}
                <span class="ml-1 font-mono text-micro text-textMuted">({session.patches.length})</span>
              {/if}
            </button>
          </div>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          aria-label="Close patch drawer"
          onclick={() => onClose?.()}
        >
          <X size={14} />
        </button>
      </header>

      {#if !repoPath}
        <div class="flex flex-1 items-center justify-center p-6 text-meta text-textMuted">
          Open a repository to export or apply patches.
        </div>
      {:else if activeTab === "export"}
        <!-- Export Tab -->
        <div class="flex flex-1 flex-col min-h-0">
          <div class="bg-background/60 px-4 py-3 space-y-2.5 shrink-0">
            <div class="flex flex-wrap items-center gap-2">
              <span class="gp-label">Source</span>
              <div class="flex flex-wrap items-center gap-1" role="radiogroup" aria-label="Export source">
                {#each [
                  { id: "single_commit", label: "Single commit" },
                  { id: "commit_range", label: "Commit range" },
                  { id: "working_tree", label: "Working tree" },
                  { id: "staged", label: "Staged diff" },
                ] as opt (opt.id)}
                  <button
                    type="button"
                    role="radio"
                    aria-checked={exportSource === opt.id}
                    class="gp-btn"
                    data-size="sm"
                    data-variant={exportSource === opt.id ? "primary" : undefined}
                    onclick={() => { exportSource = opt.id as PatchExportSource; void runExportPreview(); }}
                  >
                    {opt.label}
                  </button>
                {/each}
              </div>
            </div>

            <div class="flex flex-wrap items-end gap-2.5">
              {#if exportSource === "single_commit"}
                <label class="flex flex-col gap-1 min-w-44">
                  <span class="text-micro text-textMuted">Commit SHA or ref</span>
                  <input
                    type="text"
                    bind:value={commitId}
                    placeholder="HEAD"
                    class="rounded border border-border/65 bg-surface px-2 py-1 text-meta font-mono text-textPrimary outline-none focus:border-accent/65"
                  />
                </label>
              {:else if exportSource === "commit_range"}
                <label class="flex flex-col gap-1 min-w-36">
                  <span class="text-micro text-textMuted">Base ref</span>
                  <input
                    type="text"
                    bind:value={baseRef}
                    placeholder="HEAD~3"
                    class="rounded border border-border/65 bg-surface px-2 py-1 text-meta font-mono text-textPrimary outline-none focus:border-accent/65"
                  />
                </label>
                <label class="flex flex-col gap-1 min-w-36">
                  <span class="text-micro text-textMuted">Head ref</span>
                  <input
                    type="text"
                    bind:value={headRef}
                    placeholder="HEAD"
                    class="rounded border border-border/65 bg-surface px-2 py-1 text-meta font-mono text-textPrimary outline-none focus:border-accent/65"
                  />
                </label>
              {/if}

              {#if exportSource === "single_commit" || exportSource === "commit_range"}
                <label class="flex flex-col gap-1 w-36">
                  <span class="text-micro text-textMuted">Subject prefix</span>
                  <input
                    type="text"
                    bind:value={subjectPrefix}
                    placeholder="PATCH"
                    class="rounded border border-border/65 bg-surface px-2 py-1 text-meta font-mono text-textPrimary outline-none focus:border-accent/65"
                  />
                </label>
                <label class="flex flex-col gap-1 w-24">
                  <span class="text-micro text-textMuted">Reroll (-v)</span>
                  <input
                    type="number"
                    min="1"
                    max="999"
                    bind:value={rerollText}
                    placeholder="2"
                    class="rounded border border-border/65 bg-surface px-2 py-1 text-meta font-mono text-textPrimary outline-none focus:border-accent/65"
                  />
                </label>
                <div class="py-1.5">
                  <Checkbox
                    label="Include cover letter"
                    checked={coverLetter}
                    onchange={(next) => { coverLetter = next; }}
                  />
                </div>
              {/if}

              <button
                type="button"
                class="gp-btn ml-auto"
                data-size="sm"
                disabled={exportLoading}
                onclick={() => void runExportPreview()}
              >
                {#if exportLoading}
                  <Loader2 size={13} class="animate-spin" />
                {:else}
                  <RefreshCw size={13} />
                {/if}
                <span>Preview</span>
              </button>
            </div>

            {#if exportError}
              <div class="flex items-center gap-2 rounded border border-danger/35 bg-danger/10 px-2.5 py-1.5 text-meta text-danger" role="alert">
                <AlertTriangle size={14} class="shrink-0" />
                <span class="min-w-0 break-words">{exportError}</span>
              </div>
            {/if}
            {#if exportNotice}
              <div class="flex items-center gap-2 rounded border border-ok/35 bg-ok/10 px-2.5 py-1.5 text-meta text-ok" role="status">
                <CheckCircle2 size={14} class="shrink-0" />
                <span>{exportNotice}</span>
              </div>
            {/if}
          </div>

          <!-- Export preview body -->
          <div class="flex flex-1 min-h-0 gap-2 p-2 bg-background">
            <aside class="w-72 shrink-0 rounded-lg bg-surface flex flex-col min-h-0">
              <div class="flex items-center justify-between px-3 py-2 text-micro text-textMuted">
                <span class="gp-label">Generated files</span>
                {#if exportPreview}
                  <span class="font-mono">
                    {exportPreview.files.length} ·
                    <span class="text-ok">+{exportPreview.total_additions}</span>/<span class="text-danger">-{exportPreview.total_deletions}</span>
                  </span>
                {/if}
              </div>
              <div class="flex-1 overflow-y-auto space-y-1 p-1.5">
                {#if exportLoading}
                  <div class="p-3 text-meta text-textMuted flex items-center gap-2">
                    <Loader2 size={14} class="animate-spin" />
                    <span>Generating patch preview…</span>
                  </div>
                {:else if !exportPreview || exportPreview.files.length === 0}
                  <div class="p-3 text-meta text-textMuted">
                    No patch files generated yet.
                  </div>
                {:else}
                  {#each exportPreview.files as file (file.file_name)}
                    <div class="rounded bg-background/60 px-2.5 py-2 space-y-0.5">
                      <div class="font-mono text-micro text-textPrimary truncate" title={file.file_name}>
                        {file.file_name}
                      </div>
                      <div class="text-micro text-textMuted truncate" title={file.subject}>
                        {file.subject}
                      </div>
                      <div class="text-micro font-mono text-textMuted">
                        {file.files_changed} {file.files_changed === 1 ? "file" : "files"} ·
                        <span class="text-ok">+{file.additions}</span>
                        <span class="mx-0.5">/</span>
                        <span class="text-danger">-{file.deletions}</span>
                      </div>
                    </div>
                  {/each}
                {/if}
              </div>
            </aside>

            <div class="flex-1 min-w-0 overflow-y-auto rounded-lg bg-surface p-3">
              <UnifiedPatchView
                patch={exportPreview?.combined_patch ?? ""}
                truncated={exportPreview?.truncated ?? false}
                totalBytes={exportPreview?.total_bytes}
                emptyMessage="Click Preview to inspect the formatted diff before exporting."
              />
            </div>
          </div>

          <!-- Export footer -->
          <footer class="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 shrink-0 bg-surface">
            <span class="text-micro text-textMuted">
              {#if exportPreview}
                Suggested file: <code class="font-mono text-textPrimary">{exportPreview.suggested_name}</code>
              {:else}
                Configure source and preview to export.
              {/if}
            </span>
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={!exportPreview || !exportPreview.combined_patch || exportSaving}
                onclick={() => void handleSaveSingleFile("patch")}
              >
                <Download size={13} />
                <span>Save .patch</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={!exportPreview || !exportPreview.combined_patch || exportSaving}
                onclick={() => void handleSaveSingleFile("mailbox")}
              >
                <Download size={13} />
                <span>Save .mbox</span>
              </button>
              {#if exportSource === "single_commit" || exportSource === "commit_range"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  disabled={exportSaving}
                  onclick={() => void handleExportFolder()}
                >
                  <FolderOutput size={13} />
                  <span>Export series to folder…</span>
                </button>
              {/if}
            </div>
          </footer>
        </div>
      {:else}
        <!-- Apply Tab -->
        <div class="flex flex-1 flex-col min-h-0">
          {#if activeMailboxOp}
            <div class="px-4 py-2.5 bg-background/60 shrink-0" data-testid="patch-drawer-mailbox-banner">
              <OperationBanner operationState={activeMailboxOp} />
            </div>
          {/if}

          <div class="flex flex-wrap items-center justify-between gap-2 bg-background/60 px-4 py-2.5 shrink-0">
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                disabled={applyLoading}
                onclick={() => void handleOpenFiles()}
              >
                {#if applyLoading}
                  <Loader2 size={13} class="animate-spin" />
                {:else}
                  <FolderUp size={13} />
                {/if}
                <span>Open .patch / .mbox files…</span>
              </button>
              {#if session}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => setAllChecked(true)}
                >
                  Select all
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => setAllChecked(false)}
                >
                  None
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => void handleClearSession()}
                >
                  Clear
                </button>
              {/if}
            </div>
            {#if session}
              <div class="flex items-center gap-1.5 text-micro font-mono">
                <span class="gp-chip" data-tone="ok">{queueSummary.clean} clean</span>
                {#if queueSummary.threeWay > 0}
                  <span class="gp-chip" data-tone="warn">{queueSummary.threeWay} 3-way</span>
                {/if}
                {#if queueSummary.conflicts > 0}
                  <span class="gp-chip" data-tone="danger">{queueSummary.conflicts} conflict</span>
                {/if}
              </div>
            {/if}
          </div>

          {#if applyError || applyNotice}
            <div class="px-4 pt-2.5 shrink-0 space-y-1.5">
              {#if applyError}
                <div class="flex items-center gap-2 rounded border border-danger/35 bg-danger/10 px-2.5 py-1.5 text-meta text-danger" role="alert">
                  <AlertTriangle size={14} class="shrink-0" />
                  <span class="min-w-0 break-words">{applyError}</span>
                </div>
              {/if}
              {#if applyNotice}
                <div class="flex items-center gap-2 rounded border border-ok/35 bg-ok/10 px-2.5 py-1.5 text-meta text-ok" role="status">
                  <CheckCircle2 size={14} class="shrink-0" />
                  <span>{applyNotice}</span>
                </div>
              {/if}
            </div>
          {/if}

          <!-- Split queue + inline diff preview -->
          <div class="flex flex-1 min-h-0 gap-2 p-2 bg-background">
            <aside class="w-80 shrink-0 rounded-lg bg-surface flex flex-col min-h-0">
              <div class="px-3 py-2 gp-label">
                Patch queue ({selectedIndices.length}/{session?.patches.length ?? 0} selected)
              </div>
              <div class="flex-1 overflow-y-auto space-y-1 p-1.5">
                {#if !session || session.patches.length === 0}
                  <div class="p-4 text-meta text-textMuted leading-relaxed">
                    Load one or more <code class="font-mono">.patch</code> or <code class="font-mono">.mbox</code> files to inspect headers, dry-run conflict status, and diffs before applying.
                  </div>
                {:else}
                  {#each session.patches as item (item.index)}
                    <div
                      class="flex items-start gap-2 rounded px-2.5 py-2 cursor-pointer transition-colors {selectedQueueIndex === item.index ? 'bg-surfaceHover' : 'bg-background/50 hover:bg-surfaceHover/60'}"
                      role="button"
                      tabindex="0"
                      onclick={() => { selectedQueueIndex = item.index; }}
                      onkeydown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); selectedQueueIndex = item.index; } }}
                    >
                      <div class="mt-0.5 shrink-0" role="presentation" onclick={(e) => e.stopPropagation()}>
                        <Checkbox
                          ariaLabel={`Include patch ${item.index + 1}: ${item.subject}`}
                          checked={checkedMap[item.index] !== false}
                          onchange={() => toggleItemChecked(item.index)}
                        />
                      </div>
                      <div class="min-w-0 flex-1 space-y-1">
                        <div class="flex items-start justify-between gap-1.5">
                          <span class="text-meta font-medium text-textPrimary leading-snug break-words">
                            {item.subject}
                          </span>
                          <span
                            class="gp-chip shrink-0"
                            data-tone={dryRunBadgeTone(item.dry_run_status)}
                            title={item.dry_run_message}
                          >
                            {dryRunBadgeLabel(item.dry_run_status)}
                          </span>
                        </div>
                        <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-micro text-textMuted">
                          {#if item.author_name}
                            <span class="truncate max-w-36">{item.author_name}</span>
                          {/if}
                          <span class="font-mono">
                            {item.files_changed}f ·
                            <span class="text-ok">+{item.additions}</span>/<span class="text-danger">-{item.deletions}</span>
                          </span>
                        </div>
                      </div>
                    </div>
                  {/each}
                {/if}
              </div>
            </aside>

            <div class="flex-1 min-w-0 overflow-y-auto rounded-lg bg-surface p-3 space-y-3">
              {#if activePatchItem}
                <div class="rounded border border-border/65 bg-background/60 px-3 py-2 space-y-1 text-micro">
                  <div class="flex items-center justify-between gap-2">
                    <span class="text-meta font-semibold text-textPrimary break-words">{activePatchItem.subject}</span>
                    <span class="gp-chip shrink-0" data-tone={dryRunBadgeTone(activePatchItem.dry_run_status)}>
                      {dryRunBadgeLabel(activePatchItem.dry_run_status)}
                    </span>
                  </div>
                  <div class="flex flex-wrap gap-x-4 gap-y-0.5 text-textMuted">
                    {#if activePatchItem.author_name || activePatchItem.author_email}
                      <span>
                        From: {activePatchItem.author_name}{activePatchItem.author_email ? ` <${activePatchItem.author_email}>` : ""}
                      </span>
                    {/if}
                    {#if activePatchItem.date}
                      <span>Date: {activePatchItem.date}</span>
                    {/if}
                    <span class="font-mono">Source: {activePatchItem.source_name}</span>
                  </div>
                  <div class="text-textMuted">{activePatchItem.dry_run_message}</div>
                </div>
                <UnifiedPatchView
                  patch={activePatchItem.diff_preview}
                  truncated={activePatchItem.truncated}
                  totalBytes={activePatchItem.total_bytes}
                  emptyMessage="This patch has no textual diff hunks."
                />
              {:else}
                <div class="flex h-full items-center justify-center text-meta text-textMuted">
                  Select a patch from the queue to inspect its diff preview.
                </div>
              {/if}
            </div>
          </div>

          <!-- Apply footer -->
          <footer class="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 shrink-0 bg-surface">
            <div class="flex flex-wrap items-center gap-3">
              <div class="flex items-center gap-1" role="radiogroup" aria-label="Apply mode">
                {#each [
                  { id: "working_tree", label: "Working tree" },
                  { id: "index", label: "Index" },
                  { id: "mailbox", label: "Mailbox commits" },
                ] as modeOpt (modeOpt.id)}
                  <button
                    type="button"
                    role="radio"
                    aria-checked={applyMode === modeOpt.id}
                    class="gp-btn"
                    data-size="sm"
                    data-variant={applyMode === modeOpt.id ? "primary" : undefined}
                    onclick={() => { applyMode = modeOpt.id as PatchApplyMode; }}
                  >
                    {modeOpt.label}
                  </button>
                {/each}
              </div>

              <Checkbox
                label="--3way"
                checked={threeWay}
                onchange={(next) => { threeWay = next; }}
              />

              {#if applyMode === "mailbox"}
                <Checkbox
                  label="--signoff"
                  checked={signoffFlag}
                  onchange={(next) => { signoffFlag = next; }}
                />
              {:else}
                <Checkbox
                  label="--reject"
                  checked={rejectFlag}
                  onchange={(next) => { rejectFlag = next; }}
                />
              {/if}
            </div>

            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              disabled={!session || selectedIndices.length === 0 || applyRunning}
              onclick={() => void handleApplySelected()}
            >
              {#if applyRunning}
                <Loader2 size={13} class="animate-spin" />
              {:else}
                <GitCommit size={13} />
              {/if}
              <span>
                Apply {selectedIndices.length} {selectedIndices.length === 1 ? "patch" : "patches"}
              </span>
            </button>
          </footer>
        </div>
      {/if}
    </div>
  </div>
{/if}
