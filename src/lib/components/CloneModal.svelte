<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import Checkbox from "./Checkbox.svelte";
  import { invoke, ipcErrorKind } from "../ipc/invoke";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import {
    defaultCloneDir,
    rememberCloneParent,
    trustClone,
    type CloneDestinationPreview,
  } from "../repos/cloneDestination";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { LAYERS } from "../ui/layers";
  import { reportPanelError } from "../diagnostics/report";
  import Download from "@lucide/svelte/icons/download";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Check from "@lucide/svelte/icons/check";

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
  let showOptions = $state(false);
  let branch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  /** Off until asked for: trust lets the repository's own code run. */
  let trustAfterClone = $state(false);
  let destination = $state<CloneDestinationPreview | null>(null);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);
  /** The clone git is running now; null before it starts and once it has ended. */
  let runningCloneId = $state<string | null>(null);
  let isCancelling = $state(false);
  /** The person asked for the running clone to stop, whether or not it was found. */
  let cancelAsked = false;
  /** What became of a clone the person cancelled. */
  let cancelNote = $state<string | null>(null);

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

  // Fills an empty destination when the dialog opens; a typed one is kept.
  $effect(() => {
    if (!isOpen) return;
    let closed = false;
    void defaultCloneDir()
      .then((dir) => {
        if (!closed && !untrack(() => targetDir).trim()) targetDir = dir;
      })
      .catch(() => {
        // The field stays empty, as it was before there was a default.
      });
    return () => {
      closed = true;
    };
  });

  $effect(() => {
    if (!isOpen || !targetDir.trim()) {
      destination = null;
      return;
    }
    const args = { url, targetDir };
    let stale = false;
    const timer = setTimeout(() => {
      void invoke<CloneDestinationPreview>("cmd_preview_clone_destination", args)
        .catch(() => null)
        .then((preview) => {
          if (!stale) destination = preview;
        });
    }, 150);
    return () => {
      stale = true;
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
    if (!url.trim() || !targetDir.trim() || depth === "invalid") return;
    isCloning = true;
    errorMsg = null;
    cancelNote = null;
    cancelAsked = false;
    progress = null;
    // Asked again now: the preview on screen may be older than the disk, and git
    // would only fail on a taken folder after downloading everything.
    try {
      destination = await invoke<CloneDestinationPreview>("cmd_preview_clone_destination", { url, targetDir });
    } catch {
      // The clone checks the destination itself and says what is wrong with it.
      // An older preview may be for another folder, so it must not decide.
      destination = null;
    }
    if (destination?.problem) {
      errorMsg = destination.problem;
      isCloning = false;
      return;
    }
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
      runningCloneId = progressId;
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
      runningCloneId = null;
      if (cancelAsked) {
        // Not opened: the person asked for it to stop. Named, not deleted.
        cancelNote = `The clone finished before it was cancelled. It is in ${clonedPath}.`;
        return;
      }
      rememberCloneParent(clonedPath);
      let deferTrust = false;
      if (trustAfterClone) {
        // One clone's answer is not the next one's.
        trustAfterClone = false;
        progress = { phase: "Waiting for you to confirm trust…", percent: null };
        try {
          await trustClone(clonedPath);
        } catch (err: unknown) {
          // The clone stands; open it untrusted and do not ask twice.
          deferTrust = true;
          toastStore.warning(`Cloned, but not trusted: ${reportPanelError("clone", err)}`);
        }
      }
      await repoStore.openRepo(clonedPath, { deferTrust });
      onClose?.();
    } catch (err: unknown) {
      if (ipcErrorKind(err) === "remote_cancelled") cancelNote = "Clone cancelled.";
      else errorMsg = reportPanelError("clone", err);
    } finally {
      unlisten?.();
      runningCloneId = null;
      isCancelling = false;
      isCloning = false;
      progress = null;
    }
  }

  /** Asks the backend to stop the running clone; `handleClone` reports how it ended. */
  async function cancelClone() {
    const id = runningCloneId;
    if (!id || isCancelling) return;
    isCancelling = true;
    cancelAsked = true;
    errorMsg = null;
    try {
      const found = await invoke<boolean>("cmd_cancel_clone", { progressId: id });
      // Not running yet: the backend holds the request for a few seconds. The
      // button comes back so a clone that starts later can still be cancelled.
      if (!found && runningCloneId === id) isCancelling = false;
    } catch (err: unknown) {
      if (runningCloneId !== id) return;
      isCancelling = false;
      cancelAsked = false;
      errorMsg = reportPanelError("clone", err);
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
    onkeydown={(e) => isDialogEscape(e) && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-md gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="p-4 gp-section-edge flex items-center justify-between">
        <h2 id="clone-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <Download size={16} class="text-accent" />
          <span>Clone Git repository</span>
        </h2>
      </div>

      <div class="p-4 space-y-3">
        {#if errorMsg}
          <div role="alert" class="p-2 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        {#if cancelNote}
          <p role="status" class="text-meta text-textMuted break-words">{cancelNote}</p>
        {/if}

        <div>
          <label for="clone-url" class="block text-textMuted text-meta mb-1.5">Repository URL</label>
          <input
            id="clone-url"
            type="text"
            bind:value={url}
            placeholder="https://github.com/owner/name.git or git@github.com:…"
            class="gp-field w-full font-mono"
          />
        </div>

        <div>
          <label for="clone-dest" class="block text-textMuted text-meta mb-1.5">Destination directory</label>
          <div class="flex items-center gap-2">
            <input
              id="clone-dest"
              type="text"
              bind:value={targetDir}
              placeholder="/path/to/folder"
              class="gp-field flex-1 min-w-0 font-mono"
            />
            <button
              onclick={pickTargetDir}
              title="Choose directory"
              aria-label="Choose directory"
              class="gp-btn px-2.5! shrink-0"
            >
              <FolderOpen size={14} />
            </button>
          </div>
          {#if destination && !isCloning}
            <p class="mt-1 text-micro text-textMuted break-all">Clones into <span class="font-mono">{destination.resolved_path}</span></p>
            {#if destination.problem}<p role="status" class="mt-1 text-micro text-warn break-all">{destination.problem}</p>{/if}
          {/if}
        </div>

        {#if destination?.trusted_folder}
          <p class="text-meta text-textMuted break-all">In the trusted folder <span class="font-mono">{destination.trusted_folder}</span>, so this repository is trusted once it is cloned.</p>
        {:else}
          <Checkbox
            label="Trust this repository after cloning"
            description="Lets its scripts, agents and terminals run here. You confirm it once it is cloned."
            checked={trustAfterClone}
            disabled={isCloning}
            onchange={(next) => (trustAfterClone = next)}
          />
        {/if}

        <details bind:open={showOptions} class="text-meta">
          <summary class="cursor-pointer text-textMuted select-none">Settings</summary>
          <div class="mt-2 space-y-2">
            <div>
              <label for="clone-branch" class="block text-textMuted text-meta mb-1">Branch or tag (optional)</label>
              <input id="clone-branch" type="text" bind:value={branch} disabled={isCloning} placeholder="Remote default" class="gp-field w-full font-mono" />
            </div>
            <div>
              <label for="clone-depth" class="block text-textMuted text-meta mb-1">History depth (optional)</label>
              <input id="clone-depth" type="text" inputmode="numeric" bind:value={depthText} disabled={isCloning} placeholder="Full history" class="gp-field w-full font-mono" />
              {#if depth === "invalid"}<p role="alert" class="mt-1 text-micro text-warn">Enter a whole number from 1 to {MAX_CLONE_DEPTH.toLocaleString()}, or leave empty for full history.</p>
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

      <div class="p-4 gp-section-edge bg-surfaceHover/30 flex justify-end gap-2">
        {#if isCloning}
          <button onclick={cancelClone} disabled={!runningCloneId || isCancelling} class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed">{isCancelling ? "Cancelling…" : "Cancel clone"}</button>
        {:else}
          <button onclick={requestClose} class="gp-btn">Cancel</button>
        {/if}
        <button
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
