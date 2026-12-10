<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import type { GitHubRepoItem, GitHubRepoListReport } from "../github/types";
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
    Download,
    FolderOpen,
    Check,
    Search,
    Lock,
    Globe,
    RefreshCw,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let sourceMode = $state<"url" | "github">("url");
  let url = $state("");
  let targetDir = $state("");
  let saveAsDefault = $state(false);
  let isCloning = $state(false);
  let errorMsg = $state<string | null>(null);
  let showOptions = $state(false);
  let branch = $state("");
  let depthText = $state("");
  let recurseSubmodules = $state(false);
  let progress = $state<{ phase: string; percent: number | null } | null>(null);

  let ghLoading = $state(false);
  let ghLoaded = $state(false);
  let ghReport = $state<GitHubRepoListReport | null>(null);
  let ghFilter = $state("");
  let selectedRepo = $state<string | null>(null);
  let ghRequestSeq = 0;
  let wasOpen = false;

  const MAX_CLONE_DEPTH = 1_000_000;
  /** Empty is a full clone; anything else must be a whole number in range. */
  let depth = $derived.by((): number | null | "invalid" => {
    const text = depthText.trim();
    if (!text) return null;
    const value = Number(text);
    return Number.isInteger(value) && value >= 1 && value <= MAX_CLONE_DEPTH ? value : "invalid";
  });

  let filteredRepos = $derived.by((): GitHubRepoItem[] => {
    const repos = ghReport?.repos ?? [];
    const query = ghFilter.trim().toLowerCase();
    if (!query) return repos;
    return repos.filter(
      (repo) =>
        repo.name_with_owner.toLowerCase().includes(query) ||
        repo.description.toLowerCase().includes(query),
    );
  });

  interface CloneProgressEvent {
    id: string;
    phase: string;
    percent: number | null;
  }

  $effect(() => {
    if (isOpen && !wasOpen) {
      targetDir = $interfaceStore.defaultCloneDir;
      saveAsDefault = false;
      errorMsg = null;
      ghRequestSeq += 1;
      ghLoading = false;
      ghLoaded = false;
      ghReport = null;
      ghFilter = "";
      selectedRepo = null;
    }
    wasOpen = isOpen;
  });

  $effect(() => {
    if (isOpen && sourceMode === "github" && !ghLoaded && !ghLoading) {
      void loadGitHubRepos();
    }
  });

  async function loadGitHubRepos() {
    const seq = ++ghRequestSeq;
    ghLoading = true;
    ghLoaded = true;
    try {
      const report = await invoke<GitHubRepoListReport>("cmd_github_list_repos");
      if (seq === ghRequestSeq) ghReport = report;
    } catch (err) {
      if (seq === ghRequestSeq) {
        ghReport = {
          cli_present: true,
          repos: [],
          error: reportPanelError("clone", err),
        };
      }
    } finally {
      if (seq === ghRequestSeq) ghLoading = false;
    }
  }

  function selectGitHubRepo(repo: GitHubRepoItem) {
    selectedRepo = repo.name_with_owner;
    url = repo.url || repo.ssh_url;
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
      const destination = targetDir.trim();
      const clonedPath = await invoke<string>("cmd_clone_repo", {
        url: url.trim(),
        targetDir: destination,
        options: {
          branch: branch.trim() || null,
          depth,
          recurse_submodules: recurseSubmodules,
        },
        progressId,
      });
      if (saveAsDefault && destination) {
        interfaceStore.setDefaultCloneDir(destination);
      }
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
          <div class="p-2 bg-danger/10 border border-danger/35 rounded-xl text-danger text-xs">
            {errorMsg}
          </div>
        {/if}

        <div
          role="group"
          aria-label="Repository source"
          class="grid grid-cols-2 gap-1 p-1 rounded-xl bg-surfaceHover/60 border border-border/35"
        >
          <button
            type="button"
            disabled={isCloning}
            aria-pressed={sourceMode === "url"}
            onclick={() => (sourceMode = "url")}
            class="px-3 py-1.5 rounded-lg text-xs font-medium transition-colors {sourceMode === 'url'
              ? 'bg-surface text-textPrimary shadow-xs'
              : 'text-textMuted hover:text-textPrimary'}"
          >
            URL
          </button>
          <button
            type="button"
            disabled={isCloning}
            aria-pressed={sourceMode === "github"}
            onclick={() => (sourceMode = "github")}
            class="px-3 py-1.5 rounded-lg text-xs font-medium transition-colors {sourceMode === 'github'
              ? 'bg-surface text-textPrimary shadow-xs'
              : 'text-textMuted hover:text-textPrimary'}"
          >
            GitHub
          </button>
        </div>

        {#if sourceMode === "url"}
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
        {:else}
          <div class="space-y-2">
            <div class="flex items-center gap-2">
              <div class="relative flex-1 min-w-0">
                <Search size={13} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
                <input
                  id="clone-gh-filter"
                  type="text"
                  aria-label="Filter GitHub repositories"
                  bind:value={ghFilter}
                  disabled={isCloning || ghLoading}
                  placeholder="Filter by name or description…"
                  class="gp-field w-full pl-8!"
                />
              </div>
              <button
                type="button"
                onclick={() => void loadGitHubRepos()}
                disabled={isCloning || ghLoading}
                title="Refresh GitHub repositories"
                class="gp-btn px-2.5! shrink-0"
              >
                <RefreshCw size={13} class={ghLoading ? "animate-spin" : ""} />
              </button>
            </div>

            {#if ghLoading}
              <div class="p-3 rounded-xl border border-border/35 bg-surfaceHover/30 text-textMuted text-meta">
                Loading GitHub repositories…
              </div>
            {:else if ghReport && !ghReport.cli_present}
              <div class="p-3 rounded-xl border border-border/65 bg-surfaceHover/30 space-y-1 text-meta">
                <p class="font-medium text-textPrimary">GitHub CLI not found</p>
                <p class="text-textMuted">
                  Install <span class="font-mono">gh</span> and run <span class="font-mono">gh auth login</span> to browse repositories here, or switch to the URL tab to clone directly.
                </p>
              </div>
            {:else if ghReport?.error}
              <div class="p-3 rounded-xl border border-warn/35 bg-warn/10 space-y-1 text-meta">
                <p class="font-medium text-textPrimary">Couldn't load GitHub repositories</p>
                <p class="text-textMuted break-words">{ghReport.error}</p>
                <p class="text-textMuted">
                  Run <span class="font-mono">gh auth login</span> if you are not signed in, or switch to the URL tab.
                </p>
              </div>
            {:else if (ghReport?.repos.length ?? 0) === 0}
              <div class="p-3 rounded-xl border border-border/35 bg-surfaceHover/30 text-textMuted text-meta">
                No GitHub repositories found for this account.
              </div>
            {:else if filteredRepos.length === 0}
              <div class="p-3 rounded-xl border border-border/35 bg-surfaceHover/30 text-textMuted text-meta">
                No matching repositories.
              </div>
            {:else}
              <div
                role="listbox"
                aria-label="GitHub repositories"
                class="max-h-48 overflow-y-auto rounded-xl border border-border/65 p-1 flex flex-col gap-0.5 bg-surface/60"
              >
                {#each filteredRepos as repo (repo.name_with_owner)}
                  {@const isSelected = selectedRepo === repo.name_with_owner && url === (repo.url || repo.ssh_url)}
                  <button
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    disabled={isCloning}
                    onclick={() => selectGitHubRepo(repo)}
                    class="w-full text-left px-2.5 py-2 rounded-lg flex flex-col gap-0.5 transition-colors {isSelected
                      ? 'bg-accent/15 text-textPrimary'
                      : 'hover:bg-surfaceHover/60 text-textPrimary'}"
                  >
                    <div class="flex items-center justify-between gap-2 min-w-0">
                      <span class="font-mono text-xs font-medium truncate">{repo.name_with_owner}</span>
                      <span class="inline-flex items-center gap-1 text-micro text-textMuted shrink-0">
                        {#if repo.is_private}
                          <Lock size={11} />
                          <span>Private</span>
                        {:else}
                          <Globe size={11} />
                          <span>Public</span>
                        {/if}
                      </span>
                    </div>
                    {#if repo.description}
                      <p class="text-micro text-textMuted truncate">{repo.description}</p>
                    {/if}
                  </button>
                {/each}
              </div>
            {/if}

            {#if selectedRepo && url}
              <p class="text-micro text-textMuted font-mono truncate" title={url}>
                Selected: {url}
              </p>
            {/if}
          </div>
        {/if}

        <div>
          <div class="flex items-center justify-between gap-2 mb-1.5">
            <label for="clone-dest" class="block text-textMuted text-meta">Destination directory</label>
            <label class="inline-flex items-center gap-1.5 text-meta text-textMuted cursor-pointer">
              <Checkbox
                ariaLabel="Save as default"
                checked={saveAsDefault}
                disabled={isCloning}
                onchange={(next) => (saveAsDefault = next)}
              />
              <span>Save as default</span>
            </label>
          </div>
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
        <button onclick={requestClose} disabled={isCloning} class="gp-btn disabled:opacity-40 disabled:cursor-not-allowed">Cancel</button>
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
