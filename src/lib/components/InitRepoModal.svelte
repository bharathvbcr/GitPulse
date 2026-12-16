<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import type { InitRepoResult } from "../repos/storeTypes";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { reportPanelError } from "../diagnostics/report";
  import { osDisplayName } from "../ui/platformCopy";
  import { FolderGit2, FolderOpen, Check } from "@lucide/svelte";

  const GITIGNORE_TEMPLATES = [
    { value: "none", label: "None" },
    { value: "general", label: "General (OS, editors, logs)" },
    { value: "node", label: "Node.js / TypeScript" },
    { value: "rust", label: "Rust" },
    { value: "python", label: "Python" },
    { value: "go", label: "Go" },
    { value: "macos", label: osDisplayName("macos") },
  ] as const;

  let {
    isOpen = false,
    initialPath = null,
    onClose,
  }: {
    isOpen?: boolean;
    initialPath?: string | null;
    onClose?: () => void;
  } = $props();

  let targetDir = $state("");
  let defaultBranch = $state("main");
  let gitignoreTemplate = $state<string>("none");
  let initialCommit = $state(false);
  let isInitializing = $state(false);
  let errorMsg = $state<string | null>(null);

  let wasOpen = false;
  $effect(() => {
    if (isOpen && !wasOpen) {
      errorMsg = null;
      if (initialPath && initialPath.trim()) {
        targetDir = initialPath.trim();
      }
    }
    wasOpen = isOpen;
  });

  async function pickTargetDir() {
    try {
      const folder = await invoke<string | null>("cmd_pick_folder");
      if (folder) {
        targetDir = folder;
        errorMsg = null;
      }
    } catch (err) {
      errorMsg = reportPanelError("init-repo", err);
    }
  }

  async function handleInit() {
    const trimmedPath = targetDir.trim();
    if (!trimmedPath || isInitializing) return;
    isInitializing = true;
    errorMsg = null;
    try {
      const result = await invoke<InitRepoResult>("cmd_init_repo", {
        path: trimmedPath,
        defaultBranch: defaultBranch.trim() || null,
        gitignoreTemplate: gitignoreTemplate === "none" ? null : gitignoreTemplate,
        initialCommit,
      });
      await repoStore.openRepo(result.repo.path);
      if (result.initial_commit_skipped_reason) {
        toastStore.warning(result.initial_commit_skipped_reason);
      }
      if (result.gitignore_skipped_reason) {
        toastStore.info(result.gitignore_skipped_reason);
      }
      onClose?.();
    } catch (err: unknown) {
      errorMsg = reportPanelError("init-repo", err);
    } finally {
      isInitializing = false;
    }
  }

  function requestClose() {
    guardedDismiss(isInitializing, onClose);
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="init-repo-modal-title"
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
        <h2 id="init-repo-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <FolderGit2 size={16} class="text-accent" />
          <span>Initialize Git repository</span>
        </h2>
      </div>

      <div class="p-4 space-y-3">
        {#if errorMsg}
          <div role="alert" class="p-2.5 bg-danger/10 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        <div>
          <label for="init-repo-dir" class="block text-textMuted text-meta mb-1.5">Folder path</label>
          <div class="flex items-center gap-2">
            <input
              id="init-repo-dir"
              type="text"
              bind:value={targetDir}
              disabled={isInitializing}
              placeholder="/path/to/repository"
              class="gp-field flex-1 min-w-0 font-mono"
            />
            <button
              type="button"
              onclick={pickTargetDir}
              disabled={isInitializing}
              title="Choose folder"
              aria-label="Choose folder"
              class="gp-btn px-2.5! shrink-0"
            >
              <FolderOpen size={14} />
            </button>
          </div>
        </div>

        <div>
          <label for="init-repo-branch" class="block text-textMuted text-meta mb-1.5">Default branch name</label>
          <input
            id="init-repo-branch"
            type="text"
            bind:value={defaultBranch}
            disabled={isInitializing}
            placeholder="main"
            class="gp-field w-full font-mono"
          />
        </div>

        <div>
          <label for="init-repo-gitignore" class="block text-textMuted text-meta mb-1.5">.gitignore template (optional)</label>
          <select
            id="init-repo-gitignore"
            bind:value={gitignoreTemplate}
            disabled={isInitializing}
            class="gp-select w-full"
          >
            {#each GITIGNORE_TEMPLATES as tpl}
              <option value={tpl.value}>{tpl.label}</option>
            {/each}
          </select>
          <p class="mt-1 text-micro text-textMuted">Existing .gitignore files are never overwritten.</p>
        </div>

        <label class="inline-flex items-center gap-2 pt-1 text-textPrimary cursor-pointer">
          <Checkbox
            ariaLabel="Create initial commit"
            checked={initialCommit}
            disabled={isInitializing}
            onchange={(next) => (initialCommit = next)}
          />
          <span>Create initial commit</span>
        </label>
      </div>

      <div class="p-4 gp-section-edge bg-surfaceHover/30 flex justify-end gap-2">
        <button
          type="button"
          onclick={requestClose}
          disabled={isInitializing}
          class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed"
        >
          Cancel
        </button>
        <button
          type="button"
          onclick={handleInit}
          disabled={!targetDir.trim() || isInitializing}
          class="gp-btn-primary"
        >
          <Check size={14} />
          <span>{isInitializing ? "Initializing…" : "Initialize repository"}</span>
        </button>
      </div>
    </div>
  </div>
{/if}
