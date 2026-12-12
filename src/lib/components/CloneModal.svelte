<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { reportPanelError } from "../diagnostics/report";
  import { describeError } from "../ui/copy/describeFailure";
  import {
    FOLDER_NOT_CONFIRMED,
    refusedFolderMessage,
    type FolderList,
    type FolderListing,
    type FolderPreview,
  } from "../repos/trustedFolders";
  import {
    activeTrustedWorkspaceFolder,
    coveringTrustedFolder,
    previewCloneDestination,
    resolveDefaultWorkspaceFolder,
  } from "../repos/workspaceFolder";
  import {
    Download,
    FolderOpen,
    Check,
    X,
    ShieldCheck,
    Shield,
    CornerDownRight,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let url = $state("");
  let targetDir = $state("");
  let isCloning = $state(false);
  let errorMsg = $state<string | null>(null);
  let noticeMsg = $state<string | null>(null);
  let showOptions = $state(false);
  let branch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);

  let trustedFolders = $state<FolderListing[]>([]);
  let trustedFoldersLoaded = $state(false);
  let trustBusy = $state(false);
  let inspectedDest = $state<FolderPreview | null>(null);
  let inspectSeq = 0;

  const MAX_CLONE_DEPTH = 1_000_000;
  /** Empty is a full clone; anything else must be a whole number in range. */
  let depth = $derived.by((): number | null | "invalid" => {
    const text = depthText.trim();
    if (!text) return null;
    const value = Number(text);
    return Number.isInteger(value) && value >= 1 && value <= MAX_CLONE_DEPTH ? value : "invalid";
  });

  let storedWorkspaceFolder = $derived($interfaceStore.defaultWorkspaceFolder);
  let trustedWorkspacePath = $derived(
    activeTrustedWorkspaceFolder(storedWorkspaceFolder, trustedFolders),
  );
  let trimmedTarget = $derived(targetDir.trim());
  let resolvedPreview = $derived(previewCloneDestination(targetDir, url));
  let coveringFolder = $derived(
    trimmedTarget
      ? coveringTrustedFolder(inspectedDest?.path ?? trimmedTarget, trustedFolders)
      : null,
  );
  let isDestinationTrusted = $derived(
    Boolean(coveringFolder) || inspectedDest?.trusted === true,
  );
  let canOfferTrustForDest = $derived(
    Boolean(
      trimmedTarget &&
        !isDestinationTrusted &&
        inspectedDest &&
        !inspectedDest.refused &&
        !inspectedDest.trusted,
    ),
  );

  interface CloneProgressEvent {
    id: string;
    phase: string;
    percent: number | null;
  }

  async function loadTrustedFolders(prefillIfEmpty: boolean) {
    try {
      const list = await invoke<FolderList>("cmd_list_trusted_folders");
      trustedFolders = list.folders;
      trustedFoldersLoaded = true;
      if (prefillIfEmpty && !targetDir.trim()) {
        const fallback = resolveDefaultWorkspaceFolder(
          $interfaceStore.defaultWorkspaceFolder,
          list.folders,
        );
        if (fallback) targetDir = fallback;
      }
    } catch {
      trustedFoldersLoaded = true;
      if (prefillIfEmpty && !targetDir.trim() && $interfaceStore.defaultWorkspaceFolder) {
        targetDir = $interfaceStore.defaultWorkspaceFolder;
      }
    }
  }

  async function inspectDestination(dir: string) {
    const seq = ++inspectSeq;
    if (!dir) {
      inspectedDest = null;
      return;
    }
    try {
      const preview = await invoke<FolderPreview>("cmd_inspect_trusted_folder", { path: dir });
      if (seq === inspectSeq) inspectedDest = preview;
    } catch {
      if (seq === inspectSeq) inspectedDest = null;
    }
  }

  $effect(() => {
    if (isOpen) {
      void loadTrustedFolders(true);
    }
  });

  $effect(() => {
    if (!isOpen) return;
    const dir = trimmedTarget;
    void inspectDestination(dir);
  });

  async function pickTargetDir() {
    try {
      const folder = await invoke<string | null>("cmd_pick_folder");
      if (folder) {
        targetDir = folder;
        noticeMsg = null;
      }
    } catch (err) {
      errorMsg = reportPanelError("clone", err);
    }
  }

  async function chooseTrustedWorkspaceFolder() {
    if (trustBusy || isCloning) return;
    trustBusy = true;
    errorMsg = null;
    noticeMsg = null;
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (!picked) return;
      const preview = await invoke<FolderPreview>("cmd_inspect_trusted_folder", { path: picked });
      if (preview.refused) {
        errorMsg = refusedFolderMessage(preview.path, preview.refused);
        return;
      }
      if (!preview.trusted) {
        const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
          path: preview.path,
          expectedIdentity: preview.identity,
        });
        if (!granted) {
          noticeMsg = FOLDER_NOT_CONFIRMED;
          return;
        }
      }
      interfaceStore.setDefaultWorkspaceFolder(preview.path);
      targetDir = preview.path;
      await loadTrustedFolders(false);
      await inspectDestination(preview.path);
    } catch (err) {
      errorMsg = describeError(err, "trusted folders");
    } finally {
      trustBusy = false;
    }
  }

  async function trustSelectedDestination() {
    if (trustBusy || isCloning || !inspectedDest || inspectedDest.refused || inspectedDest.trusted) {
      return;
    }
    trustBusy = true;
    errorMsg = null;
    noticeMsg = null;
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: inspectedDest.path,
        expectedIdentity: inspectedDest.identity,
      });
      if (!granted) {
        noticeMsg = FOLDER_NOT_CONFIRMED;
        return;
      }
      if (!$interfaceStore.defaultWorkspaceFolder) {
        interfaceStore.setDefaultWorkspaceFolder(inspectedDest.path);
      }
      await loadTrustedFolders(false);
      await inspectDestination(trimmedTarget);
    } catch (err) {
      errorMsg = describeError(err, "trusted folders");
    } finally {
      trustBusy = false;
    }
  }

  async function handleClone() {
    if (!url.trim() || !targetDir.trim() || depth === "invalid") return;
    isCloning = true;
    errorMsg = null;
    noticeMsg = null;
    progress = null;
    // The id ties progress events to this clone, not another window's.
    const progressId = `clone-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    let unlisten: UnlistenFn | null = null;
    try {
      unlisten = await listen<CloneProgressEvent>("clone-progress", (event) => {
        if (event.payload.id !== progressId) return;
        progress = { phase: event.payload.phase, percent: event.payload.percent };
      });
    } catch {
      // Progress is a courtesy; a clone without it still runs.
      unlisten = null;
    }
    try {
      const clonedPath = await invoke<string>("cmd_clone_repo", {
        url: url.trim(),
        targetDir: targetDir.trim(),
        options: {
          branch: branch.trim() || null,
          depth,
          recurse_submodules: recurseSubmodules,
        },
        progressId,
      });
      await repoStore.openRepo(clonedPath);
      onClose?.();
    } catch (err: unknown) {
      errorMsg = reportPanelError("clone", err);
    } finally {
      unlisten?.();
      isCloning = false;
      progress = null;
    }
  }

  /** Mid-clone dismissal hides progress and completes invisibly later. */
  function requestClose() {
    guardedDismiss(isCloning, onClose);
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="clone-modal-title"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && requestClose()}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-lg gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-5 py-3.5 gp-section-edge flex items-center justify-between">
        <h2 id="clone-modal-title" class="flex items-center gap-2.5 text-sm font-semibold text-textPrimary">
          <span class="w-7 h-7 rounded-lg bg-accent/10 border border-accent/35 flex items-center justify-center text-accent shrink-0">
            <Download size={15} />
          </span>
          <span>Clone Git repository</span>
        </h2>
        <button
          type="button"
          aria-label="Close modal"
          onclick={requestClose}
          disabled={isCloning}
          class="gp-icon-btn disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <X size={15} />
        </button>
      </div>

      <div class="p-5 space-y-4">
        {#if errorMsg}
          <div role="alert" class="p-2.5 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        {#if noticeMsg}
          <div role="status" class="p-2.5 bg-surfaceHover/60 border border-edge rounded-xl text-textMuted text-xs">
            {noticeMsg}
          </div>
        {/if}

        {#if trustedWorkspacePath}
          <div
            data-testid="clone-trusted-workspace-banner"
            class="flex items-center justify-between gap-3 p-3 rounded-xl bg-ok/8 border border-ok/35"
          >
            <div class="flex items-start gap-2.5 min-w-0">
              <ShieldCheck size={17} class="text-ok mt-0.5 shrink-0" />
              <div class="min-w-0 space-y-0.5">
                <div class="flex items-center gap-1.5 flex-wrap">
                  <span class="font-medium text-textPrimary">Trusted workspace folder</span>
                  <span
                    class="font-mono text-micro text-ok bg-ok/10 px-1.5 py-0.5 rounded border border-ok/35 truncate max-w-full"
                    title={trustedWorkspacePath}
                  >
                    {trustedWorkspacePath}
                  </span>
                </div>
                <p class="text-meta text-textMuted">
                  Cloned repositories inherit full trust for terminals and agents
                </p>
              </div>
            </div>
            <button
              type="button"
              data-testid="clone-change-workspace"
              onclick={chooseTrustedWorkspaceFolder}
              disabled={trustBusy || isCloning}
              class="gp-btn shrink-0"
              data-size="sm"
            >
              Change folder
            </button>
          </div>
        {:else if trustedFoldersLoaded}
          <div
            data-testid="clone-setup-workspace-banner"
            class="flex items-center justify-between gap-3 p-3 rounded-xl bg-surfaceHover/50 border border-edge"
          >
            <div class="flex items-start gap-2.5 min-w-0">
              <Shield size={17} class="text-accent mt-0.5 shrink-0" />
              <div class="min-w-0 space-y-0.5">
                <span class="block font-medium text-textPrimary">Set a trusted workspace folder</span>
                <p class="text-meta text-textMuted">
                  Approve one folder once so cloned repositories open with full trust and no extra prompts.
                </p>
              </div>
            </div>
            <button
              type="button"
              data-testid="clone-setup-workspace"
              onclick={chooseTrustedWorkspaceFolder}
              disabled={trustBusy || isCloning}
              class="gp-btn shrink-0"
              data-size="sm"
            >
              Choose folder
            </button>
          </div>
        {/if}

        <div>
          <label for="clone-url" class="block text-textMuted text-meta mb-1.5">Repository URL</label>
          <input
            id="clone-url"
            type="text"
            bind:value={url}
            disabled={isCloning}
            placeholder="https://github.com/owner/name.git or git@github.com:…"
            class="gp-field w-full font-mono"
          />
        </div>

        <div class="space-y-2">
          <div>
            <label for="clone-dest" class="block text-textMuted text-meta mb-1.5">Destination directory</label>
            <div class="flex items-center gap-2">
              <input
                id="clone-dest"
                type="text"
                bind:value={targetDir}
                disabled={isCloning}
                placeholder="/path/to/folder"
                class="gp-field flex-1 min-w-0 font-mono"
              />
              <button
                type="button"
                onclick={pickTargetDir}
                disabled={isCloning}
                title="Choose directory"
                aria-label="Choose destination folder"
                class="gp-btn px-2.5! shrink-0"
              >
                <FolderOpen size={14} />
              </button>
            </div>
          </div>

          {#if resolvedPreview}
            <div
              data-testid="clone-preview-strip"
              class="flex items-center justify-between gap-2.5 px-3 py-2 rounded-xl bg-surfaceHover/50 border border-edgeSoft"
            >
              <div class="flex items-center gap-2 min-w-0">
                <CornerDownRight size={13} class="text-textMuted shrink-0" />
                <span
                  data-testid="clone-resolved-path"
                  class="font-mono text-meta text-textMuted truncate"
                  title={resolvedPreview}
                >
                  {resolvedPreview}
                </span>
              </div>
              {#if isDestinationTrusted}
                <span
                  data-testid="clone-trust-badge"
                  class="shrink-0 inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-ok/10 border border-ok/35 text-ok text-micro font-medium"
                >
                  <span class="w-1.5 h-1.5 rounded-full bg-ok"></span>
                  Trusted automatically
                </span>
              {:else if canOfferTrustForDest}
                <button
                  type="button"
                  data-testid="clone-trust-dest"
                  onclick={trustSelectedDestination}
                  disabled={trustBusy || isCloning}
                  class="gp-btn shrink-0"
                  data-size="sm"
                >
                  Trust folder
                </button>
              {:else if inspectedDest?.refused}
                <span
                  data-testid="clone-trust-refused"
                  class="shrink-0 text-micro text-textMuted"
                  title={refusedFolderMessage(inspectedDest.path, inspectedDest.refused)}
                >
                  Cannot trust folder
                </span>
              {:else}
                <span
                  data-testid="clone-trust-per-repo"
                  class="shrink-0 text-micro text-textMuted"
                >
                  Per-repository trust
                </span>
              {/if}
            </div>
          {/if}
        </div>

        <details bind:open={showOptions} class="text-meta">
          <summary class="cursor-pointer text-textMuted hover:text-textPrimary select-none flex items-center justify-between py-1">
            <span class="font-medium">Settings</span>
            <span class="text-micro text-faint">Depth, submodules, branch</span>
          </summary>
          <div class="mt-2 p-3 rounded-xl bg-surfaceHover/40 border border-edgeSoft space-y-2.5">
            <div>
              <label for="clone-branch" class="block text-textMuted text-meta mb-1">Branch or tag (optional)</label>
              <input id="clone-branch" type="text" bind:value={branch} disabled={isCloning} placeholder="Remote default" class="gp-field w-full font-mono" />
            </div>
            <div>
              <label for="clone-depth" class="block text-textMuted text-meta mb-1">History depth (optional)</label>
              <input id="clone-depth" type="text" inputmode="numeric" bind:value={depthText} disabled={isCloning} placeholder="Full history" class="gp-field w-full font-mono" />
              {#if depth === "invalid"}<p class="mt-1 text-micro text-warn">Enter a whole number from 1 to {MAX_CLONE_DEPTH.toLocaleString()}, or leave empty for full history.</p>
              {:else if depth !== null}<p class="mt-1 text-micro text-textMuted">Shallow clone: only the last {depth} {depth === 1 ? "commit" : "commits"}.</p>{/if}
            </div>
            <label class="inline-flex items-center gap-1.5"><Checkbox ariaLabel="Also clone submodules" checked={recurseSubmodules} disabled={isCloning} onchange={(next) => (recurseSubmodules = next)} />Also clone submodules</label>
          </div>
        </details>

        {#if isCloning}
          <div role="status" aria-live="polite" class="space-y-1">
            <div class="flex justify-between text-meta text-textMuted">
              <span>{progress?.phase ?? "Starting clone…"}</span>
              {#if progress?.percent != null}<span>{progress.percent}%</span>{/if}
            </div>
            <div class="h-1.5 rounded-full bg-surfaceHover overflow-hidden">
              {#if progress?.percent != null}
                <div class="h-full w-full origin-left bg-accent transition-transform" style="transform: scaleX({progress.percent / 100})"></div>
              {:else}
                <div class="h-full w-1/3 bg-accent/60 animate-pulse"></div>
              {/if}
            </div>
          </div>
        {/if}
      </div>

      <div class="px-5 py-3.5 gp-section-edge bg-surfaceHover/30 flex justify-end gap-2">
        <button type="button" onclick={requestClose} disabled={isCloning} class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed">Cancel</button>
        <button
          type="button"
          onclick={handleClone}
          disabled={!url.trim() || !targetDir.trim() || isCloning || depth === "invalid"}
          class="gp-btn-primary"
        >
          <Check size={14} />
          <span>{isCloning ? "Cloning…" : "Clone repository"}</span>
        </button>
      </div>
    </div>
  </div>
{/if}
