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
  import { clonePolicyStore } from "../security/clonePolicyStore";
  import type { CloneOutcome } from "../security/types";
  import { Download, FolderOpen, Check, ShieldAlert, Trash2, ShieldCheck } from "@lucide/svelte";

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
  let isConfirming = $state(false);
  let errorMsg = $state<string | null>(null);
  let showOptions = $state(false);
  let branch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  let skipLfsSmudge = $state(true);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);
  let stagedInspection = $state<CloneOutcome | null>(null);
  const inspectionFindings = $derived(
    stagedInspection?.findings?.length
      ? stagedInspection.findings
      : stagedInspection?.summary
        ? [stagedInspection.summary]
        : [],
  );

  $effect(() => {
    if (isOpen && !isCloning && !stagedInspection) {
      skipLfsSmudge = $clonePolicyStore.skipLfsSmudgeDefault;
      if ($clonePolicyStore.blockSubmodulesByDefault) {
        recurseSubmodules = false;
      }
    }
  });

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
    progress = null;
    stagedInspection = null;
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
      const outcome = await invoke<CloneOutcome>("cmd_clone_repo", {
        url: url.trim(),
        targetDir: targetDir.trim(),
        options: {
          branch: branch.trim() || null,
          depth,
          recurse_submodules: recurseSubmodules,
          skip_lfs_smudge: skipLfsSmudge,
        },
        progressId,
      });
      if (outcome.status === "needs_confirmation" && outcome.staging_id) {
        stagedInspection = outcome;
        return;
      }
      await repoStore.openRepo(outcome.path);
      onClose?.();
    } catch (err: unknown) {
      errorMsg = reportPanelError("clone", err);
    } finally {
      unlisten?.();
      isCloning = false;
      progress = null;
    }
  }

  async function confirmStagedClone(recordAlwaysAsk: boolean) {
    const pending = stagedInspection;
    if (!pending?.staging_id || isConfirming) return;
    isConfirming = true;
    errorMsg = null;
    try {
      const publishedPath = await invoke<string>("cmd_confirm_staged_clone", {
        stagingId: pending.staging_id,
        recordAlwaysAsk,
      });
      stagedInspection = null;
      await repoStore.openRepo(publishedPath);
      onClose?.();
    } catch (err: unknown) {
      stagedInspection = null;
      errorMsg = reportPanelError("clone", err);
    } finally {
      isConfirming = false;
    }
  }

  async function abortStagedClone(closeAfter = false) {
    const pending = stagedInspection;
    stagedInspection = null;
    if (pending?.staging_id) {
      try {
        await invoke("cmd_abort_staged_clone", { stagingId: pending.staging_id });
      } catch (err: unknown) {
        errorMsg = reportPanelError("clone", err);
      }
    }
    if (closeAfter) onClose?.();
  }

  /** Mid-clone dismissal hides progress and completes invisibly later. */
  function requestClose() {
    if (stagedInspection) {
      void abortStagedClone(true);
      return;
    }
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
      class="w-full max-w-md gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="p-4 gp-section-edge flex items-center justify-between">
        <h2 id="clone-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          {#if stagedInspection}
            <ShieldAlert size={16} class="text-warn" />
            <span>Inspect staged repository</span>
          {:else}
            <Download size={16} class="text-accent" />
            <span>Clone Git repository</span>
          {/if}
        </h2>
      </div>

      <div class="p-4 space-y-3">
        {#if errorMsg}
          <div class="p-2 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        {#if stagedInspection}
          <div class="space-y-3" data-testid="clone-inspection-gate">
            <div class="gp-notice" data-tone="warn" role="alert">
              <ShieldAlert size={14} class="shrink-0" />
              <div>
                <p class="font-medium text-textPrimary">
                  Checkout paused before running hooks or filters
                </p>
                <p class="text-micro text-textMuted mt-0.5">
                  GitPulse cloned metadata into staging with <span class="font-mono">--no-checkout</span> and <span class="font-mono">GIT_LFS_SKIP_SMUDGE=1</span>. Review these findings before checking out <span class="font-mono">{stagedInspection.path}</span>:
                </p>
              </div>
            </div>

            <ul class="space-y-1.5 text-xs text-textPrimary bg-surfaceHover/40 rounded-xl p-3 border border-edge" data-testid="clone-inspection-findings">
              {#each inspectionFindings as finding (finding)}
                <li class="flex items-start gap-2">
                  <span class="text-warn shrink-0">•</span>
                  <span class="break-words">{finding}</span>
                </li>
              {/each}
            </ul>

            {#if stagedInspection.in_trusted_folder}
              <p class="text-micro text-warn" data-testid="clone-trusted-folder-warning">
                Destination is inside a Trusted Folder. Trusted Folders never bypass the staging clone inspection gate.
              </p>
            {/if}

            <p class="text-micro text-textMuted">
              Proceeding opens a native system confirmation dialog before checking out the working tree.
            </p>
          </div>
        {:else}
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
                class="gp-btn px-2.5! shrink-0"
              >
                <FolderOpen size={14} />
              </button>
            </div>
          </div>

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
                {#if depth === "invalid"}<p class="mt-1 text-micro text-warn">Enter a whole number from 1 to {MAX_CLONE_DEPTH.toLocaleString()}, or leave empty for full history.</p>
                {:else if depth !== null}<p class="mt-1 text-micro text-textMuted">Shallow clone: only the last {depth} {depth === 1 ? "commit" : "commits"}.</p>{/if}
              </div>
              <label class="inline-flex items-center gap-1.5"><Checkbox ariaLabel="Skip Git LFS smudge during checkout" checked={skipLfsSmudge} disabled={isCloning} onchange={(next) => (skipLfsSmudge = next)} />Skip Git LFS smudge during checkout</label>
              <label class="inline-flex items-center gap-1.5"><Checkbox ariaLabel="Also clone submodules" checked={recurseSubmodules} disabled={isCloning} onchange={(next) => (recurseSubmodules = next)} />Also clone submodules</label>
            </div>
          </details>

          {#if isCloning}
            <div role="status" aria-live="polite" class="space-y-1">
              <div class="flex justify-between text-meta text-textMuted">
                <span>{progress?.phase ?? "Staging clone for security inspection…"}</span>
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
        {/if}
      </div>

      <div class="p-4 gp-section-edge bg-surfaceHover/30 flex flex-wrap justify-end gap-2">
        {#if stagedInspection}
          <button
            type="button"
            onclick={() => abortStagedClone(false)}
            disabled={isConfirming}
            class="gp-btn"
            data-testid="clone-gate-abort"
          >
            <Trash2 size={13} />
            <span>Delete staged clone</span>
          </button>
          <button
            type="button"
            onclick={() => confirmStagedClone(true)}
            disabled={isConfirming}
            class="gp-btn"
            data-testid="clone-gate-confirm-always-ask"
          >
            <span>Checkout (Always ask)</span>
          </button>
          <button
            type="button"
            onclick={() => confirmStagedClone(false)}
            disabled={isConfirming}
            class="gp-btn-primary"
            data-testid="clone-gate-confirm-trust"
          >
            <ShieldCheck size={14} />
            <span>{isConfirming ? "Confirming…" : "Confirm & trust"}</span>
          </button>
        {:else}
          <button onclick={requestClose} disabled={isCloning} class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed">Cancel</button>
          <button
            onclick={handleClone}
            disabled={!url.trim() || !targetDir.trim() || isCloning || depth === "invalid"}
            class="gp-btn-primary"
          >
            <Check size={14} />
            <span>{isCloning ? "Cloning…" : "Clone repository"}</span>
          </button>
        {/if}
      </div>
    </div>
  </div>
{/if}
