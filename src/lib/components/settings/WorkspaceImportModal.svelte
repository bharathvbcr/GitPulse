<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Folder, FolderGit2, Plug, RefreshCw, ShieldCheck, X } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    groupImportedRepositories,
    isFolderTrustEligible,
    openSelectedRepositories,
  } from "../../settings/workspaceImport";
  import { FOLDER_NOT_CONFIRMED, type FolderPreview } from "../../repos/trustedFolders";
  import { repoStore } from "../../stores/repoStore";
  import Checkbox from "../Checkbox.svelte";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { describeError } from "../../ui/copy/describeFailure";
  import { formatError } from "../../ui/formatError";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let error = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let selectedMap = $state<Record<string, boolean>>({});
  let openingSelected = $state(false);
  let folderPreviews = $state<Record<string, FolderPreview | null>>({});
  let trustingFolderPath = $state<string | null>(null);
  let trustMessage = $state<string | null>(null);
  let trustFailed = $state(false);

  let inspectGeneration = 0;

  const repoGroups = $derived(preview ? groupImportedRepositories(preview.repositories) : []);
  const existingRepos = $derived(preview ? preview.repositories.filter((repo) => repo.exists) : []);
  const selectedExistingPaths = $derived(
    existingRepos.filter((repo) => Boolean(selectedMap[repo.path])).map((repo) => repo.path),
  );
  const allExistingSelected = $derived(
    existingRepos.length > 0 && selectedExistingPaths.length === existingRepos.length,
  );

  async function inspectParentFolders(nextPreview: WorkspaceImportPreview) {
    const generation = ++inspectGeneration;
    const uniqueParents = Array.from(
      new Set(
        groupImportedRepositories(nextPreview.repositories)
          .map((group) => group.parentPath)
          .filter((parent): parent is string => parent !== null),
      ),
    );
    if (uniqueParents.length === 0) {
      if (generation === inspectGeneration) folderPreviews = {};
      return;
    }

    const entries = await Promise.all(
      uniqueParents.map(async (parentPath): Promise<[string, FolderPreview | null]> => {
        try {
          const inspected = await invoke<FolderPreview | null>("cmd_inspect_trusted_folder", {
            path: parentPath,
          });
          return [parentPath, inspected ?? null];
        } catch {
          return [parentPath, null];
        }
      }),
    );

    if (generation !== inspectGeneration) return;
    folderPreviews = Object.fromEntries(entries);
  }

  async function scan() {
    loading = true;
    error = null;
    trustMessage = null;
    trustFailed = false;
    try {
      const nextPreview = await previewWorkspaceImport(sourceKind || null, customPath || null);
      preview = nextPreview;
      selectedMap = {};
      void inspectParentFolders(nextPreview);
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (!isOpen) return;
    if (!preview && !loading) {
      void scan();
    } else if (preview) {
      void inspectParentFolders(preview);
    }
  });

  function toggleRepoSelection(path: string, checked: boolean) {
    selectedMap = { ...selectedMap, [path]: checked };
  }

  function toggleSelectAll() {
    if (allExistingSelected) {
      selectedMap = {};
      return;
    }
    const next: Record<string, boolean> = {};
    for (const repo of existingRepos) {
      next[repo.path] = true;
    }
    selectedMap = next;
  }

  async function openImportedRepo(path: string) {
    await repoStore.openRepo(path);
    onClose?.();
  }

  async function openSelected() {
    if (openingSelected || selectedExistingPaths.length === 0) return;
    openingSelected = true;
    try {
      await openSelectedRepositories(selectedExistingPaths, (path) => repoStore.openRepo(path));
      onClose?.();
    } finally {
      openingSelected = false;
    }
  }

  async function trustParentFolder(parentPath: string) {
    const folder = folderPreviews[parentPath];
    if (!isFolderTrustEligible(folder) || trustingFolderPath) return;
    trustingFolderPath = parentPath;
    trustMessage = null;
    trustFailed = false;
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: folder.path,
        expectedIdentity: folder.identity,
      });
      trustMessage = granted ? `Trusted ${folder.path}.` : FOLDER_NOT_CONFIRMED;
      if (granted && preview) {
        await inspectParentFolders(preview);
      }
    } catch (cause) {
      trustFailed = true;
      trustMessage = describeError(cause, "trusted folders");
    } finally {
      trustingFolderPath = null;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (isOpen && event.key === "Escape") {
      event.preventDefault();
      onClose?.();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="workspace-importer-title"
      class="gp-card w-full max-w-2xl max-h-[82vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
          Import from Cursor / VS Code / GitKraken
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>
      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        <div class="flex items-center gap-2 flex-wrap">
          <select class="gp-select" bind:value={sourceKind} aria-label="Import source">
            <option value="">All sources</option>
            <option value="cursor">Cursor</option>
            <option value="vscode">VS Code (.code-workspace)</option>
            <option value="gitkraken">GitKraken</option>
            <option value="claude">Claude Code MCP</option>
            <option value="codex">Codex MCP</option>
          </select>
          <input
            type="text"
            class="gp-field flex-1"
            placeholder="Optional .code-workspace or config path"
            bind:value={customPath}
            aria-label="Custom workspace file path"
          />
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={loading}
            onclick={() => void scan()}
            data-testid="workspace-import-scan-btn"
          >
            <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
            <span>Preview</span>
          </button>
        </div>

        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {:else if preview}
          {#if preview.warnings.length > 0}
            <div class="gp-notice text-micro" data-tone="warn">
              {preview.warnings.join(" · ")}
            </div>
          {/if}
          {#if trustMessage}
            <div
              class="gp-notice text-micro"
              data-tone={trustFailed ? "danger" : "info"}
              role={trustFailed ? "alert" : "status"}
              data-testid="workspace-import-trust-message"
            >
              {trustMessage}
            </div>
          {/if}
          <div class="text-micro text-textMuted">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          <div class="flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered Repositories ({preview.repositories.length})</h3>
              {#if existingRepos.length > 0}
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={openingSelected}
                    onclick={toggleSelectAll}
                    data-testid="workspace-import-select-all-btn"
                  >
                    {allExistingSelected ? "Clear selection" : "Select all"}
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={selectedExistingPaths.length === 0 || openingSelected}
                    onclick={() => void openSelected()}
                    data-testid="workspace-import-open-selected-btn"
                  >
                    {openingSelected
                      ? "Opening…"
                      : selectedExistingPaths.length > 0
                        ? `Open selected (${selectedExistingPaths.length})`
                        : "Open selected"}
                  </button>
                </div>
              {/if}
            </div>
            {#if preview.repositories.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <div class="flex flex-col gap-2 max-h-64 overflow-y-auto">
                {#each repoGroups as group (group.key)}
                  {@const folderPreview = group.parentPath ? folderPreviews[group.parentPath] : null}
                  <section
                    class="flex flex-col gap-1.5"
                    data-testid="imported-repo-group"
                  >
                    <div class="flex items-center justify-between gap-2 px-1">
                      <div class="min-w-0 flex items-center gap-1.5 text-micro text-textMuted">
                        <Folder size={12} class="shrink-0" />
                        <span class="font-mono truncate" title={group.label}>{group.label}</span>
                      </div>
                      {#if group.parentPath && isFolderTrustEligible(folderPreview)}
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-variant="ghost"
                          data-size="sm"
                          disabled={trustingFolderPath !== null}
                          onclick={() => void trustParentFolder(group.parentPath!)}
                          title={`Trust all repositories in ${folderPreview.path}`}
                          data-testid="workspace-import-trust-folder-btn"
                        >
                          <ShieldCheck size={11} />
                          <span>{trustingFolderPath === group.parentPath ? "Trusting…" : "Trust folder"}</span>
                        </button>
                      {:else if folderPreview?.trusted}
                        <span
                          class="gp-chip shrink-0"
                          data-tone="ok"
                          data-testid="workspace-import-folder-trusted"
                        >
                          <ShieldCheck size={10} />
                          <span>Trusted</span>
                        </span>
                      {/if}
                    </div>
                    <ul class="flex flex-col gap-1">
                      {#each group.repositories as repo (repo.path)}
                        <li
                          class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                          data-testid="imported-repo-row"
                        >
                          <div class="flex items-center gap-2 min-w-0">
                            <Checkbox
                              checked={Boolean(selectedMap[repo.path])}
                              disabled={!repo.exists || openingSelected}
                              ariaLabel={`Select ${repo.name}`}
                              testId="imported-repository-checkbox"
                              onchange={(next) => toggleRepoSelection(repo.path, next)}
                            />
                            <div class="min-w-0">
                              <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                                <FolderGit2 size={12} class="text-accent shrink-0" />
                                <span>{repo.name}</span>
                                <span class="gp-chip" data-tone="neutral">{repo.source}</span>
                              </div>
                              <div class="text-micro text-textMuted font-mono truncate">{repo.path}</div>
                            </div>
                          </div>
                          <button
                            type="button"
                            class="gp-btn shrink-0"
                            data-size="sm"
                            disabled={!repo.exists || openingSelected}
                            onclick={() => void openImportedRepo(repo.path)}
                          >
                            {repo.exists ? "Open" : "Missing"}
                          </button>
                        </li>
                      {/each}
                    </ul>
                  </section>
                {/each}
              </div>
            {/if}
          </div>

          <div class="flex flex-col gap-1.5">
            <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                {#each preview.mcp_servers as mcp (`${mcp.source}:${mcp.name}`)}
                  <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40" data-testid="imported-mcp-row">
                    <div class="min-w-0">
                      <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                        <Plug size={12} class="text-accent shrink-0" />
                        <span>{mcp.name}</span>
                        <span class="gp-chip" data-tone="neutral">{mcp.source}</span>
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {mcp.command} {mcp.args.join(" ")}
                      </div>
                    </div>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
