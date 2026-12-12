<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { FolderGit2, Plug, RefreshCw, ShieldCheck, X } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    canTrustFolder,
    groupReposByParentFolder,
    inspectParentFolders,
    openSelectedRepos,
    type FolderInspectionState,
  } from "../../repos/localDiscovery";
  import {
    FOLDER_NOT_CONFIRMED,
    refusedFolderMessage,
    type FolderPreview,
  } from "../../repos/trustedFolders";
  import { repoStore } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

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
  let folderInspections = $state<Record<string, FolderInspectionState>>({});
  let selectedPaths = $state<Set<string>>(new Set());
  let openingSelected = $state(false);
  let trustingFolder = $state<string | null>(null);
  let trustStatus = $state<{ text: string; failed: boolean } | null>(null);
  let scanGeneration = 0;

  const groupedRepos = $derived(
    preview ? groupReposByParentFolder(preview.repositories) : [],
  );
  const existingRepoPaths = $derived(
    preview ? preview.repositories.filter((repo) => repo.exists).map((repo) => repo.path) : [],
  );
  const selectedCount = $derived(selectedPaths.size);

  async function scan() {
    const gen = ++scanGeneration;
    loading = true;
    error = null;
    trustStatus = null;
    try {
      const next = await previewWorkspaceImport(sourceKind || null, customPath || null);
      if (gen !== scanGeneration) return;
      preview = next;
      selectedPaths = new Set();
      const parentFolders = groupReposByParentFolder(
        next.repositories.filter((repo) => repo.exists),
      ).map((group) => group.parentFolder);
      const inspections =
        parentFolders.length > 0 ? await inspectParentFolders(parentFolders) : {};
      if (gen !== scanGeneration) return;
      folderInspections = inspections;
    } catch (err) {
      if (gen !== scanGeneration) return;
      error = formatError(err);
    } finally {
      if (gen === scanGeneration) {
        loading = false;
      }
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  function toggleRepo(path: string) {
    const next = new Set(selectedPaths);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    selectedPaths = next;
  }

  function selectAllExisting() {
    selectedPaths = new Set(existingRepoPaths);
  }

  function clearSelection() {
    selectedPaths = new Set();
  }

  async function trustParentFolder(parentFolder: string, folderPreview: FolderPreview) {
    if (trustingFolder) return;
    const gen = scanGeneration;
    trustingFolder = parentFolder;
    trustStatus = null;
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: folderPreview.path,
        expectedIdentity: folderPreview.identity,
      });
      if (gen !== scanGeneration) return;
      if (!granted) {
        trustStatus = { text: FOLDER_NOT_CONFIRMED, failed: false };
        return;
      }
      trustStatus = { text: `Trusted ${folderPreview.path}.`, failed: false };
      const refreshed = await inspectParentFolders([parentFolder]);
      if (gen !== scanGeneration) return;
      folderInspections = { ...folderInspections, ...refreshed };
    } catch (err) {
      if (gen !== scanGeneration) return;
      trustStatus = { text: formatError(err), failed: true };
    } finally {
      trustingFolder = null;
    }
  }

  async function openImportedRepo(path: string) {
    await repoStore.openRepo(path);
    onClose?.();
  }

  async function openSelectedImportedRepos() {
    if (openingSelected || selectedPaths.size === 0) return;
    openingSelected = true;
    error = null;
    try {
      const { opened, failed } = await openSelectedRepos([...selectedPaths], (path, extras) =>
        repoStore.openRepo(path, extras),
      );
      if (failed.length > 0) {
        const summary = failed.map((item) => `${item.path}: ${item.error}`).join(" · ");
        error =
          opened > 0
            ? `Opened ${opened} repository(ies); failed to open ${failed.length}: ${summary}`
            : `Failed to open ${failed.length} repository(ies): ${summary}`;
        return;
      }
      if (opened > 0) onClose?.();
    } finally {
      openingSelected = false;
    }
  }
</script>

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
          {#if trustStatus}
            <div
              class="gp-notice text-micro"
              data-tone={trustStatus.failed ? "danger" : "info"}
              role={trustStatus.failed ? "alert" : "status"}
            >
              {trustStatus.text}
            </div>
          {/if}
          <div class="text-micro text-textMuted">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered Repositories ({preview.repositories.length})</h3>
              {#if existingRepoPaths.length > 0}
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={selectAllExisting}
                  >
                    Select all
                  </button>
                  {#if selectedCount > 0}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={clearSelection}
                    >
                      Clear
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={selectedCount === 0 || openingSelected}
                    onclick={() => void openSelectedImportedRepos()}
                    data-testid="workspace-import-open-selected-btn"
                  >
                    {openingSelected ? "Opening…" : `Open selected (${selectedCount})`}
                  </button>
                </div>
              {/if}
            </div>
            {#if preview.repositories.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <div class="flex flex-col gap-2 max-h-64 overflow-y-auto">
                {#each groupedRepos as group (group.parentFolder)}
                  {@const inspection = folderInspections[group.parentFolder]}
                  {@const folderPreview = inspection?.status === "ready" ? inspection.preview : null}
                  <section class="flex flex-col gap-1.5 rounded-lg border border-edge bg-background/40 p-2">
                    <div class="flex items-center justify-between gap-2 flex-wrap">
                      <span
                        class="text-micro font-mono text-textMuted truncate flex-1"
                        title={group.parentFolder}
                      >
                        {group.parentFolder}
                      </span>
                      {#if folderPreview && canTrustFolder(folderPreview)}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={trustingFolder !== null}
                          onclick={() => void trustParentFolder(group.parentFolder, folderPreview)}
                          data-testid="import-trust-folder-btn"
                        >
                          <ShieldCheck size={12} />
                          <span>{trustingFolder === group.parentFolder ? "Confirming…" : "Trust folder"}</span>
                        </button>
                      {:else if folderPreview?.trusted}
                        <span class="gp-chip" data-tone="ok">Trusted folder</span>
                      {/if}
                    </div>
                    {#if folderPreview?.refused}
                      <p class="text-micro text-textMuted">
                        {refusedFolderMessage(folderPreview.path, folderPreview.refused)}
                      </p>
                    {/if}
                    <ul class="flex flex-col gap-1">
                      {#each group.repositories as repo (repo.path)}
                        <li
                          class="gp-card p-2 flex items-center justify-between gap-2 bg-surface"
                          data-testid="imported-repo-row"
                        >
                          <div class="flex items-center gap-2 min-w-0 flex-1">
                            <Checkbox
                              disabled={!repo.exists}
                              checked={selectedPaths.has(repo.path)}
                              ariaLabel={`Select ${repo.name}`}
                              onchange={() => toggleRepo(repo.path)}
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
                            class="gp-btn"
                            data-size="sm"
                            disabled={!repo.exists}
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
