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
    executeCloneAndTrust,
    findCoveringTrustedFolder,
    loadLastCloneDir,
    pickDefaultCloneDir,
    previewClonePath,
    type CloneDestinationPreview,
  } from "../repos/cloneDestination";
  import type { FolderList, FolderListing } from "../repos/trustedFolders";
  import { Download, FolderOpen, Check, X, AlertTriangle } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let url = $state("");
  let targetDir = $state("");
  let trustAfterClone = $state(true);
  let isCloning = $state(false);
  let errorMsg = $state<string | null>(null);
  let showOptions = $state(false);
  let branch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);
  let trustedFolders = $state<FolderListing[]>([]);
  let preview = $state<CloneDestinationPreview | null>(null);
  let previewSeq = 0;

  const MAX_CLONE_DEPTH = 1_000_000;
  /** Empty is a full clone; anything else must be a whole number in range. */
  let depth = $derived.by((): number | null | "invalid" => {
    const text = depthText.trim();
    if (!text) return null;
    const value = Number(text);
    return Number.isInteger(value) && value >= 1 && value <= MAX_CLONE_DEPTH ? value : "invalid";
  });

  /** Instant local fallback while the debounced backend preview settles. */
  let localResolvedPath = $derived.by(() => previewClonePath(url, targetDir, true));
  let resolvedPath = $derived.by(() => preview?.resolved_path || localResolvedPath);

  let coveringTrustedFolder = $derived.by((): string | null => {
    if (preview?.trusted_folder) return preview.trusted_folder;
    const pathForCheck = resolvedPath || targetDir.trim();
    if (!pathForCheck) return null;
    return findCoveringTrustedFolder(pathForCheck, trustedFolders)?.folder ?? null;
  });

  let destinationWarning = $derived.by((): string | null => {
    if (!preview) return null;
    if (preview.target_is_repo) {
      return "The destination directory is already a Git repository. Choose a parent folder instead.";
    }
    if (preview.is_git_repo) {
      return `A Git repository already exists at ${preview.resolved_path}.`;
    }
    if (preview.exists && url.trim()) {
      return `A directory or file already exists at ${preview.resolved_path}.`;
    }
    return null;
  });

  let destinationBlocked = $derived(
    Boolean(preview?.target_is_repo || preview?.is_git_repo),
  );

  interface CloneProgressEvent {
    id: string;
    phase: string;
    percent: number | null;
  }

  $effect(() => {
    if (!isOpen) return;
    let cancelled = false;
    errorMsg = null;
    const lastUsed = loadLastCloneDir();
    void Promise.all([
      invoke<FolderList>("cmd_list_trusted_folders").catch(() => null),
      invoke<string | null>("cmd_default_clone_dir").catch(() => null),
    ]).then(([folderList, homeDefault]) => {
      if (cancelled) return;
      const liveFolders = folderList?.folders ?? [];
      trustedFolders = liveFolders;
      if (!targetDir.trim()) {
        const prefill = pickDefaultCloneDir({
          lastUsed,
          trustedFolders: liveFolders,
          homeDefault,
        });
        if (prefill) targetDir = prefill;
      }
    });
    return () => {
      cancelled = true;
    };
  });

  $effect(() => {
    if (!isOpen) {
      preview = null;
      return;
    }
    const currentUrl = url;
    const currentTarget = targetDir;
    if (!currentTarget.trim()) {
      preview = null;
      return;
    }
    const seq = ++previewSeq;
    const timer = setTimeout(() => {
      void invoke<CloneDestinationPreview>("cmd_preview_clone_destination", {
        url: currentUrl,
        targetDir: currentTarget,
      })
        .then((result) => {
          if (seq === previewSeq) preview = result;
        })
        .catch(() => {
          if (seq === previewSeq) preview = null;
        });
    }, 120);
    return () => {
      clearTimeout(timer);
    };
  });

  async function pickTargetDir() {
    try {
      const folder = await invoke<string | null>("cmd_pick_folder");
      if (folder) targetDir = folder;
    } catch (err) {
      errorMsg = reportPanelError("clone", err);
    }
  }

  async function handleClone() {
    if (!url.trim() || !targetDir.trim() || depth === "invalid" || destinationBlocked) return;
    isCloning = true;
    errorMsg = null;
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
      await executeCloneAndTrust({
        url,
        targetDir,
        branch: branch.trim() || null,
        depth,
        recurseSubmodules,
        progressId,
        trustAfterClone,
        coveredByTrustedFolder: Boolean(coveringTrustedFolder),
        onTrustConfirming: () => {
          progress = { phase: "Confirming repository trust…", percent: null };
        },
        openRepo: (clonedPath) => repoStore.openRepo(clonedPath),
      });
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
      <div class="px-5 py-4 gp-section-edge flex items-center justify-between">
        <h2 id="clone-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <Download size={16} class="text-accent" />
          <span>Clone Git repository</span>
        </h2>
        <button
          type="button"
          aria-label="Close modal"
          onclick={requestClose}
          disabled={isCloning}
          class="w-7 h-7 rounded-lg flex items-center justify-center text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <X size={16} />
        </button>
      </div>

      <div class="p-5 space-y-4">
        {#if errorMsg}
          <div class="p-2.5 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        <div>
          <label for="clone-url" class="block text-textPrimary text-meta font-medium mb-1.5">Repository URL</label>
          <input
            id="clone-url"
            type="text"
            bind:value={url}
            disabled={isCloning}
            placeholder="https://github.com/owner/name.git or git@github.com:…"
            class="gp-field w-full font-mono"
          />
        </div>

        <div>
          <label for="clone-dest" class="block text-textPrimary text-meta font-medium mb-1.5">Destination directory</label>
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
              aria-label="Choose destination directory"
              class="gp-btn px-2.5! shrink-0 disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <FolderOpen size={14} />
            </button>
          </div>

          {#if resolvedPath}
            <div class="mt-2 px-3 py-2 rounded-xl bg-background/70 border border-edgeSoft flex items-center justify-between gap-3">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-micro font-medium text-textMuted shrink-0">Will clone into</span>
                <span class="font-mono text-meta text-textPrimary truncate" title={resolvedPath}>
                  {resolvedPath}
                </span>
              </div>
              {#if preview?.target_is_repo}
                <span class="text-micro font-medium text-danger shrink-0">Already a Git repository</span>
              {:else if preview?.is_git_repo}
                <span class="text-micro font-medium text-warn shrink-0">Repository exists</span>
              {:else if preview?.exists && url.trim()}
                <span class="text-micro font-medium text-warn shrink-0">Directory exists</span>
              {:else}
                <span class="text-micro font-medium text-ok shrink-0">Directory available</span>
              {/if}
            </div>
          {/if}

          {#if destinationWarning}
            <div class="mt-2 px-3 py-2 rounded-xl bg-warn/10 border border-warn/35 text-warn text-meta flex items-start gap-2">
              <AlertTriangle size={14} class="shrink-0 mt-0.5" />
              <span>{destinationWarning}</span>
            </div>
          {/if}
        </div>

        <div class="gp-separator"></div>

        <div class="flex items-start gap-2.5">
          <div class="pt-0.5">
            <Checkbox
              ariaLabel="Trust this repository after cloning"
              checked={coveringTrustedFolder ? true : trustAfterClone}
              disabled={isCloning || Boolean(coveringTrustedFolder)}
              onchange={(next) => (trustAfterClone = next)}
            />
          </div>
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary">Trust this repository after cloning</div>
            {#if coveringTrustedFolder}
              <p class="text-meta text-ok mt-0.5">
                Covered by trusted folder <span class="font-mono">{coveringTrustedFolder}</span>. Terminals, agents, and Git writes work immediately.
              </p>
            {:else if trustAfterClone}
              <p class="text-meta text-textMuted mt-0.5">
                Enables terminals, agents, and Git writes after native confirmation.
              </p>
            {:else}
              <p class="text-meta text-textMuted mt-0.5">
                Opens without full trust. Terminals, agents, and scripts stay blocked until you trust it.
              </p>
            {/if}
          </div>
        </div>

        <div class="gp-separator"></div>

        <details bind:open={showOptions} class="text-meta">
          <summary class="cursor-pointer text-textMuted hover:text-textPrimary transition-colors select-none">Settings</summary>
          <div class="mt-2.5 space-y-2.5">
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

      <div class="px-5 py-3 gp-section-edge bg-surfaceHover/30 flex justify-end gap-2">
        <button type="button" onclick={requestClose} disabled={isCloning} class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed">Cancel</button>
        <button
          type="button"
          onclick={handleClone}
          disabled={!url.trim() || !targetDir.trim() || isCloning || depth === "invalid" || destinationBlocked}
          class="gp-btn-primary"
        >
          <Check size={14} />
          <span>{isCloning ? "Cloning…" : "Clone repository"}</span>
        </button>
      </div>
    </div>
  </div>
{/if}
