<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import { repoStore } from "../stores/repoStore";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { reportPanelError } from "../diagnostics/report";
  import {
    canSubmitWorkspaceSetup,
    completeWorkspaceTrustAdmission,
    describeFolderCheck,
    describePreflightBadge,
    isAlreadyTrusted,
    shouldTransitionOpenToInit,
    type WorkspaceSetupMode,
    type WorkspaceTargetInspection,
  } from "../repos/workspaceSetup";
  import {
    AlertTriangle,
    CheckCircle2,
    ChevronRight,
    Folder,
    FolderOpen,
    Info,
    Link2,
    ShieldCheck,
    X,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    initialMode = "open",
    onClose,
  }: {
    isOpen?: boolean;
    initialMode?: WorkspaceSetupMode;
    onClose?: () => void;
  } = $props();

  let mode = $state<WorkspaceSetupMode>("open");
  let localPath = $state("");
  let cloneUrl = $state("");
  let cloneDestDir = $state("");
  let initialBranch = $state("");
  let cloneBranch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  let showAdvanced = $state(false);

  let trustOnComplete = $state(true);
  let trustParentFolder = $state(false);
  let transitionedFromOpen = $state(false);
  let autoSwitchedPath = $state<string | null>(null);

  let isBusy = $state(false);
  let busyLabel = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);

  let inspecting = $state(false);
  let inspection = $state<WorkspaceTargetInspection | null>(null);
  let inspectSeq = 0;

  const MAX_CLONE_DEPTH = 1_000_000;
  /** Empty is a full clone; anything else must be a whole number in range. */
  let depth = $derived.by((): number | null | "invalid" => {
    const text = depthText.trim();
    if (!text) return null;
    const value = Number(text);
    return Number.isInteger(value) && value >= 1 && value <= MAX_CLONE_DEPTH ? value : "invalid";
  });

  interface CloneProgressEvent {
    id: string;
    phase: string;
    percent: number | null;
  }

  let activePath = $derived(mode === "clone" ? cloneDestDir : localPath);
  let badge = $derived(describePreflightBadge(inspection, inspecting));
  let folderCheck = $derived(describeFolderCheck(mode, inspection));
  let alreadyTrusted = $derived(isAlreadyTrusted(inspection?.trust));
  let canOfferParentTrust = $derived(
    Boolean(
      !alreadyTrusted &&
      trustOnComplete &&
      inspection?.trust.can_trust_parent_folder &&
      inspection.trust.parent_folder,
    ),
  );
  let canSubmit = $derived(
    canSubmitWorkspaceSetup({
      mode,
      path: activePath,
      url: cloneUrl,
      depthInvalid: depth === "invalid",
      isBusy,
      inspecting,
      inspection,
    }),
  );

  let primaryLabel = $derived.by(() => {
    if (isBusy && busyLabel) return busyLabel;
    if (mode === "open") return "Open repository";
    if (mode === "init") return "Initialize and open";
    return "Clone and open";
  });

  let footerHint = $derived.by(() => {
    if (mode === "clone") {
      return "Switching to Open local also supports initializing non-Git folders";
    }
    if (mode === "open") {
      return "Picking a folder without .git will offer to initialize it inline";
    }
    return "Creates a new Git repository and opens it as a workspace tab";
  });

  // Reset transient state and sync mode whenever the modal opens.
  $effect(() => {
    if (!isOpen) return;
    mode = initialMode;
    errorMsg = null;
    progress = null;
    transitionedFromOpen = false;
    autoSwitchedPath = null;
    showAdvanced = false;
    trustParentFolder = false;
  });

  // Live preflight inspection whenever inputs or mode change while open.
  $effect(() => {
    if (!isOpen) return;
    const currentMode = mode;
    const currentPath = currentMode === "clone" ? cloneDestDir : localPath;
    const currentUrl = currentMode === "clone" ? cloneUrl : "";
    const seq = ++inspectSeq;
    const timer = setTimeout(() => {
      void runPreflight(currentMode, currentPath, currentUrl, seq);
    }, 120);
    return () => clearTimeout(timer);
  });

  async function runPreflight(
    targetMode: WorkspaceSetupMode,
    path: string,
    url: string,
    seq: number,
  ) {
    inspecting = true;
    try {
      const result = await invoke<WorkspaceTargetInspection>("cmd_inspect_workspace_target", {
        mode: targetMode,
        path: path.trim() || null,
        url: targetMode === "clone" ? url.trim() || null : null,
      });
      if (seq !== inspectSeq) return;
      if (targetMode === "clone" && !cloneDestDir.trim() && result.default_parent_dir) {
        cloneDestDir = result.default_parent_dir;
      }
      if (
        shouldTransitionOpenToInit(targetMode, result) &&
        result.resolved_path &&
        autoSwitchedPath !== result.resolved_path
      ) {
        autoSwitchedPath = result.resolved_path;
        localPath = result.resolved_path;
        transitionedFromOpen = true;
        mode = "init";
        return;
      }
      inspection = result;
      if (!result.trust.can_trust_parent_folder) {
        trustParentFolder = false;
      }
    } catch (err) {
      if (seq !== inspectSeq) return;
      errorMsg = reportPanelError("clone", err);
    } finally {
      if (seq === inspectSeq) {
        inspecting = false;
      }
    }
  }

  function selectMode(next: WorkspaceSetupMode) {
    if (isBusy || mode === next) return;
    mode = next;
    errorMsg = null;
    showAdvanced = false;
    if (next !== "init") {
      transitionedFromOpen = false;
    }
  }

  async function pickFolder() {
    if (isBusy) return;
    try {
      const folder = await invoke<string | null>("cmd_pick_folder");
      if (!folder) return;
      errorMsg = null;
      if (mode === "clone") {
        cloneDestDir = folder;
      } else {
        autoSwitchedPath = null;
        transitionedFromOpen = false;
        localPath = folder;
      }
    } catch (err) {
      errorMsg = reportPanelError("clone", err);
    }
  }

  async function handleSubmit() {
    if (!canSubmit) return;
    isBusy = true;
    errorMsg = null;
    progress = null;

    if (mode === "open") {
      busyLabel = "Opening…";
      try {
        const target = inspection?.resolved_path ?? localPath.trim();
        const trust = await completeWorkspaceTrustAdmission({
          repoPath: target,
          trustOnComplete: alreadyTrusted ? false : trustOnComplete,
          trustParentFolder,
          parentFolder: inspection?.trust.parent_folder ?? null,
        });
        const opened = await repoStore.openRepo(target, {
          deferTrust: !alreadyTrusted && !trust.trusted,
        });
        if (opened) {
          onClose?.();
        }
      } catch (err: unknown) {
        errorMsg = reportPanelError("clone", err);
      } finally {
        isBusy = false;
        busyLabel = null;
      }
      return;
    }

    if (mode === "init") {
      busyLabel = "Initializing…";
      try {
        const target = inspection?.resolved_path ?? localPath.trim();
        const initializedPath = await invoke<string>("cmd_init_repo", {
          path: target,
          initialBranch: initialBranch.trim() || null,
        });
        const trust = await completeWorkspaceTrustAdmission({
          repoPath: initializedPath,
          trustOnComplete,
          trustParentFolder,
          parentFolder: inspection?.trust.parent_folder ?? null,
        });
        await repoStore.openRepo(initializedPath, {
          deferTrust: !trust.trusted,
        });
        onClose?.();
      } catch (err: unknown) {
        errorMsg = reportPanelError("clone", err);
      } finally {
        isBusy = false;
        busyLabel = null;
      }
      return;
    }

    // Clone mode
    busyLabel = "Cloning…";
    const progressId = `clone-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    let unlisten: UnlistenFn | null = null;
    try {
      unlisten = await listen<CloneProgressEvent>("clone-progress", (event) => {
        if (event.payload.id !== progressId) return;
        progress = { phase: event.payload.phase, percent: event.payload.percent };
      });
    } catch {
      unlisten = null;
    }
    try {
      const clonedPath = await invoke<string>("cmd_clone_repo", {
        url: cloneUrl.trim(),
        targetDir: cloneDestDir.trim(),
        options: {
          branch: cloneBranch.trim() || null,
          depth: depth === "invalid" ? null : depth,
          recurse_submodules: recurseSubmodules,
        },
        progressId,
      });
      const trust = await completeWorkspaceTrustAdmission({
        repoPath: clonedPath,
        trustOnComplete,
        trustParentFolder,
        parentFolder: inspection?.trust.parent_folder ?? null,
      });
      await repoStore.openRepo(clonedPath, {
        deferTrust: !trust.trusted,
      });
      onClose?.();
    } catch (err: unknown) {
      errorMsg = reportPanelError("clone", err);
    } finally {
      unlisten?.();
      isBusy = false;
      busyLabel = null;
      progress = null;
    }
  }

  /** Mid-operation dismissal hides progress and completes invisibly later. */
  function requestClose() {
    guardedDismiss(isBusy, onClose);
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="workspace-setup-title"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && requestClose()}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-xl gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <!-- Header -->
      <div class="px-5 pt-5 pb-3 flex items-center justify-between gap-3">
        <h2 id="workspace-setup-title" class="text-base font-semibold text-textPrimary">
          Set up workspace
        </h2>
        <button
          type="button"
          onclick={requestClose}
          disabled={isBusy}
          aria-label="Close modal"
          class="gp-icon-btn"
        >
          <X size={15} />
        </button>
      </div>

      <!-- Three-Segment Mode Switcher -->
      <div class="px-5 pb-4">
        <div
          class="gp-segmented gp-liquid-tabs grid grid-cols-3 w-full"
          role="tablist"
          aria-label="Workspace setup mode"
        >
          <button
            type="button"
            role="tab"
            aria-selected={mode === "open"}
            disabled={isBusy}
            onclick={() => selectMode("open")}
            class="gp-seg-btn justify-center"
            data-active={mode === "open"}
          >
            Open local
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "init"}
            disabled={isBusy}
            onclick={() => selectMode("init")}
            class="gp-seg-btn justify-center"
            data-active={mode === "init"}
          >
            Initialize new
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "clone"}
            disabled={isBusy}
            onclick={() => selectMode("clone")}
            class="gp-seg-btn justify-center"
            data-active={mode === "clone"}
          >
            Clone remote
          </button>
        </div>
      </div>

      <!-- Main Body -->
      <div class="px-5 pb-4 space-y-3.5">
        {#if errorMsg}
          <div
            role="alert"
            class="p-2.5 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs flex items-start gap-2"
          >
            <AlertTriangle size={14} class="shrink-0 mt-0.5" />
            <span class="min-w-0 break-words">{errorMsg}</span>
          </div>
        {/if}

        {#if transitionedFromOpen && mode === "init"}
          <div
            role="status"
            class="p-2.5 bg-accent/10 border border-accent/35 rounded-xl text-textPrimary text-xs flex items-start gap-2"
          >
            <Info size={14} class="text-accent shrink-0 mt-0.5" />
            <span>No Git repository found in this folder — ready to initialize it with Git.</span>
          </div>
        {/if}

        {#if mode === "clone"}
          <!-- Repository URL -->
          <div class="space-y-1.5">
            <label for="workspace-clone-url" class="block text-meta font-medium text-textPrimary">
              Repository URL
            </label>
            <div class="relative flex items-center">
              <Link2 size={14} class="text-textMuted absolute left-3 pointer-events-none" />
              <input
                id="workspace-clone-url"
                type="text"
                bind:value={cloneUrl}
                disabled={isBusy}
                spellcheck="false"
                placeholder="https://github.com/owner/name.git or git@github.com:…"
                class="gp-field w-full pl-8! font-mono"
              />
            </div>
          </div>

          <!-- Destination folder -->
          <div class="space-y-1.5">
            <label for="workspace-clone-dest" class="block text-meta font-medium text-textPrimary">
              Destination folder
            </label>
            <div class="flex items-center gap-2">
              <div class="relative flex-1 min-w-0 flex items-center">
                <Folder size={14} class="text-textMuted absolute left-3 pointer-events-none" />
                <input
                  id="workspace-clone-dest"
                  type="text"
                  bind:value={cloneDestDir}
                  disabled={isBusy}
                  spellcheck="false"
                  placeholder="/path/to/repos"
                  class="gp-field w-full pl-8! font-mono"
                />
              </div>
              <button
                type="button"
                onclick={pickFolder}
                disabled={isBusy}
                class="gp-btn shrink-0"
                data-size="md"
              >
                <FolderOpen size={14} />
                <span>Choose…</span>
              </button>
            </div>
          </div>
        {:else}
          <!-- Local folder (Open / Init) -->
          <div class="space-y-1.5">
            <label for="workspace-local-path" class="block text-meta font-medium text-textPrimary">
              {mode === "open" ? "Repository folder" : "Target folder"}
            </label>
            <div class="flex items-center gap-2">
              <div class="relative flex-1 min-w-0 flex items-center">
                <Folder size={14} class="text-textMuted absolute left-3 pointer-events-none" />
                <input
                  id="workspace-local-path"
                  type="text"
                  bind:value={localPath}
                  disabled={isBusy}
                  spellcheck="false"
                  placeholder="/path/to/repository"
                  class="gp-field w-full pl-8! font-mono"
                />
              </div>
              <button
                type="button"
                onclick={pickFolder}
                disabled={isBusy}
                class="gp-btn shrink-0"
                data-size="md"
              >
                <FolderOpen size={14} />
                <span>Choose…</span>
              </button>
            </div>
          </div>
        {/if}

        <!-- Preflight summary inset panel -->
        <div class="bg-surfaceHover/40 border border-edge/65 rounded-xl overflow-hidden">
          <div class="px-3.5 py-2 flex items-center justify-between gap-2 bg-surface/60">
            <span class="text-micro font-medium text-textMuted">Preflight summary</span>
            <span
              class="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full text-micro font-medium
                {badge.tone === 'ok' ? 'bg-ok/15 text-ok' : ''}
                {badge.tone === 'warn' ? 'bg-warn/15 text-warn' : ''}
                {badge.tone === 'danger' ? 'bg-danger/15 text-danger' : ''}
                {badge.tone === 'muted' ? 'bg-surfaceHover text-textMuted' : ''}"
            >
              <span
                class="w-1.5 h-1.5 rounded-full
                  {badge.tone === 'ok' ? 'bg-ok' : ''}
                  {badge.tone === 'warn' ? 'bg-warn' : ''}
                  {badge.tone === 'danger' ? 'bg-danger' : ''}
                  {badge.tone === 'muted' ? 'bg-textMuted' : ''}"
              ></span>
              {badge.label}
            </span>
          </div>

          <div class="px-3.5 py-2.5 space-y-2">
            <!-- Row 1: Resolved path -->
            <div class="flex items-center justify-between gap-4">
              <span class="text-meta text-textMuted shrink-0">Resolved path</span>
              <span
                class="font-mono text-meta text-textPrimary truncate"
                title={inspection?.resolved_path ?? ""}
              >
                {inspection?.resolved_path ?? "—"}
              </span>
            </div>

            <!-- Row 2: Folder check -->
            <div class="flex items-center justify-between gap-4">
              <span class="text-meta text-textMuted shrink-0">Folder check</span>
              <span
                class="inline-flex items-center gap-1.5 text-meta truncate
                  {folderCheck.tone === 'ok' ? 'text-ok' : ''}
                  {folderCheck.tone === 'warn' ? 'text-warn' : ''}
                  {folderCheck.tone === 'danger' ? 'text-danger' : ''}
                  {folderCheck.tone === 'muted' ? 'text-textMuted' : ''}"
              >
                {#if folderCheck.tone === "ok"}
                  <CheckCircle2 size={14} class="shrink-0" />
                {:else if folderCheck.tone === "danger" || folderCheck.tone === "warn"}
                  <AlertTriangle size={14} class="shrink-0" />
                {/if}
                <span class="truncate">{folderCheck.message}</span>
              </span>
            </div>

            <!-- Row 3: Trust admission -->
            <div class="space-y-2">
              <div class="flex items-center justify-between gap-4">
                <span class="text-meta text-textMuted shrink-0">Trust admission</span>
                {#if alreadyTrusted}
                  <span class="inline-flex items-center gap-1.5 text-meta text-ok truncate">
                    <ShieldCheck size={14} class="shrink-0" />
                    <span class="truncate">{inspection?.trust.summary}</span>
                  </span>
                {:else}
                  <div class="flex items-center gap-2.5 min-w-0">
                    <span class="text-meta text-textPrimary truncate">
                      {trustOnComplete
                        ? "Will prompt once for native trust confirmation"
                        : "Open without full trust"}
                    </span>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={trustOnComplete}
                      aria-label="Toggle native trust confirmation"
                      disabled={isBusy}
                      onclick={() => (trustOnComplete = !trustOnComplete)}
                      class="relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border border-transparent transition-colors
                        {trustOnComplete ? 'bg-accent' : 'bg-surfaceHover border-edge/65'}"
                    >
                      <span
                        class="pointer-events-none inline-block h-3.5 w-3.5 rounded-full bg-surface shadow-xs transition-transform
                          {trustOnComplete ? 'translate-x-4' : 'translate-x-0.5'}"
                      ></span>
                    </button>
                  </div>
                {/if}
              </div>

              {#if canOfferParentTrust && inspection?.trust.parent_folder}
                <label class="flex items-center gap-2 text-micro text-textMuted pl-0.5 cursor-pointer">
                  <Checkbox
                    ariaLabel="Trust parent folder for future repositories"
                    checked={trustParentFolder}
                    disabled={isBusy}
                    onchange={(next) => (trustParentFolder = next)}
                  />
                  <span class="truncate">
                    Trust parent folder ({inspection.trust.parent_folder.path}) for future repositories
                  </span>
                </label>
              {/if}
            </div>
          </div>
        </div>

        <!-- Collapsed Advanced options disclosure (Init & Clone) -->
        {#if mode === "clone" || mode === "init"}
          <div class="border border-edge/65 rounded-xl bg-surface/40 overflow-hidden">
            <button
              type="button"
              aria-expanded={showAdvanced}
              disabled={isBusy}
              onclick={() => (showAdvanced = !showAdvanced)}
              class="w-full px-3.5 py-2.5 flex items-center justify-between text-left hover:bg-surfaceHover/50 transition-colors"
            >
              <div class="flex items-center gap-1.5">
                <ChevronRight
                  size={14}
                  class="text-textMuted transition-transform {showAdvanced ? 'rotate-90' : ''}"
                />
                <span class="text-meta font-medium text-textPrimary">Advanced options</span>
              </div>
              <span class="text-micro text-textMuted">
                {mode === "clone" ? "Branch, shallow depth, submodules" : "Initial branch name"}
              </span>
            </button>

            {#if showAdvanced}
              <div class="px-3.5 pb-3 pt-1 space-y-3">
                {#if mode === "clone"}
                  <div class="grid grid-cols-2 gap-3">
                    <div class="space-y-1">
                      <label for="workspace-clone-branch" class="block text-micro text-textMuted">
                        Checkout branch
                      </label>
                      <input
                        id="workspace-clone-branch"
                        type="text"
                        bind:value={cloneBranch}
                        disabled={isBusy}
                        placeholder="Remote default"
                        class="gp-field w-full font-mono"
                      />
                    </div>
                    <div class="space-y-1">
                      <label for="workspace-clone-depth" class="block text-micro text-textMuted">
                        Shallow clone depth
                      </label>
                      <input
                        id="workspace-clone-depth"
                        type="text"
                        inputmode="numeric"
                        bind:value={depthText}
                        disabled={isBusy}
                        placeholder="Full history"
                        class="gp-field w-full font-mono"
                      />
                    </div>
                  </div>
                  {#if depth === "invalid"}
                    <p class="text-micro text-warn">
                      Enter a whole number from 1 to {MAX_CLONE_DEPTH.toLocaleString()}, or leave empty for full history.
                    </p>
                  {:else if depth !== null}
                    <p class="text-micro text-textMuted">
                      Shallow clone: only the last {depth} {depth === 1 ? "commit" : "commits"}.
                    </p>
                  {/if}
                  <label class="inline-flex items-center gap-2 text-meta text-textPrimary cursor-pointer">
                    <Checkbox
                      ariaLabel="Recursively initialize submodules"
                      checked={recurseSubmodules}
                      disabled={isBusy}
                      onchange={(next) => (recurseSubmodules = next)}
                    />
                    <span>Recursively initialize submodules</span>
                  </label>
                {:else}
                  <div class="space-y-1">
                    <label for="workspace-init-branch" class="block text-micro text-textMuted">
                      Initial branch name (optional)
                    </label>
                    <input
                      id="workspace-init-branch"
                      type="text"
                      bind:value={initialBranch}
                      disabled={isBusy}
                      placeholder="Default (main)"
                      class="gp-field w-full font-mono"
                    />
                  </div>
                {/if}
              </div>
            {/if}
          </div>
        {/if}

        <!-- Clone Progress -->
        {#if isBusy && mode === "clone"}
          <div role="status" aria-live="polite" class="space-y-1">
            <div class="flex justify-between text-meta text-textMuted">
              <span>{progress?.phase ?? "Starting clone…"}</span>
              {#if progress?.percent != null}<span>{progress.percent}%</span>{/if}
            </div>
            <div class="h-1.5 rounded-full bg-surfaceHover overflow-hidden">
              {#if progress?.percent != null}
                <div
                  class="h-full w-full origin-left bg-accent transition-transform"
                  style="transform: scaleX({progress.percent / 100})"
                ></div>
              {:else}
                <div class="h-full w-1/3 bg-accent/60 animate-pulse"></div>
              {/if}
            </div>
          </div>
        {/if}
      </div>

      <!-- Footer -->
      <div class="px-5 py-3.5 bg-surfaceHover/35 flex items-center justify-between gap-4">
        <p class="text-micro text-textMuted min-w-0">
          {footerHint}
        </p>
        <div class="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onclick={requestClose}
            disabled={isBusy}
            class="gp-btn"
            data-size="md"
          >
            Cancel
          </button>
          <button
            type="button"
            onclick={handleSubmit}
            disabled={!canSubmit}
            class="gp-btn-primary"
            data-size="md"
          >
            <span>{primaryLabel}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}
