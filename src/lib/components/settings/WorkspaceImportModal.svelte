<script lang="ts" module>
  import type {
    ImportedMcpEntry,
    ImportedRepoEntry,
    WorkspaceImportApplyReceipt,
  } from "../../settings/platformOps";

  export function mcpSelectionKey(mcp: Pick<ImportedMcpEntry, "source" | "name">): string {
    return `${mcp.source}:${mcp.name}`;
  }

  export interface BatchImportDeps {
    openRepo: (
      path: string,
      extras?: {
        group?: string | null;
        activate?: boolean;
        deferTrust?: boolean;
      },
    ) => Promise<boolean>;
    applyMcp: (servers: ImportedMcpEntry[]) => Promise<WorkspaceImportApplyReceipt>;
  }

  export interface BatchImportResult {
    openedCount: number;
    savedMcpCount: number;
    totalMcpCount: number;
    receiptMessage: string;
  }

  /**
   * Executes a multi-select workspace & MCP import batch:
   * - Persists selected MCP servers into Waylode's tools.json registry.
   * - Opens selected repositories preserving workspace `group`, activating only
   *   the first repository (`activate: index === 0`), and always passing
   *   `deferTrust: true` so untrusted repositories require human approval.
   */
  export async function runBatchWorkspaceImport(
    selectedRepos: ImportedRepoEntry[],
    selectedMcps: ImportedMcpEntry[],
    deps: BatchImportDeps,
  ): Promise<BatchImportResult> {
    let savedMcpCount = 0;
    let totalMcpCount = 0;
    if (selectedMcps.length > 0) {
      const receipt = await deps.applyMcp(selectedMcps);
      savedMcpCount = receipt.saved_count;
      totalMcpCount = receipt.total_count;
    }

    let openedCount = 0;
    for (let index = 0; index < selectedRepos.length; index += 1) {
      const repo = selectedRepos[index];
      if (!repo.exists) continue;
      const ok = await deps.openRepo(repo.path, {
        group: repo.group,
        activate: index === 0,
        deferTrust: true,
      });
      if (ok) openedCount += 1;
    }

    const parts: string[] = [];
    if (openedCount > 0) {
      parts.push(
        `Opened ${openedCount} ${openedCount === 1 ? "repository" : "repositories"}`,
      );
    }
    if (savedMcpCount > 0) {
      parts.push(
        `saved ${savedMcpCount} MCP ${savedMcpCount === 1 ? "server" : "servers"} to Waylode's registry (${totalMcpCount} total)`,
      );
    }
    const receiptMessage =
      parts.length > 0
        ? `${parts.join(" and ")}.`
        : "No repositories or MCP servers were imported.";

    return {
      openedCount,
      savedMcpCount,
      totalMcpCount,
      receiptMessage,
    };
  }
</script>

<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, FolderGit2, Plug, RefreshCw, X } from "@lucide/svelte";
  import {
    applyWorkspaceImport,
    previewWorkspaceImport,
    type ImportedRepoEntry,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import { repoStore } from "../../stores/repoStore";
  import Checkbox from "../Checkbox.svelte";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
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
  let importing = $state(false);
  let error = $state<string | null>(null);
  let receipt = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let selectedRepoPaths = $state<Record<string, boolean>>({});
  let selectedMcpKeys = $state<Record<string, boolean>>({});

  const selectableRepos = $derived(
    (preview?.repositories ?? []).filter((repo) => repo.exists),
  );
  const selectedRepos = $derived(
    selectableRepos.filter((repo) => Boolean(selectedRepoPaths[repo.path])),
  );
  const selectedMcps = $derived(
    (preview?.mcp_servers ?? []).filter((mcp) =>
      Boolean(selectedMcpKeys[mcpSelectionKey(mcp)]),
    ),
  );
  const hasSelection = $derived(selectedRepos.length > 0 || selectedMcps.length > 0);

  async function scan() {
    loading = true;
    error = null;
    receipt = null;
    try {
      const next = await previewWorkspaceImport(sourceKind || null, customPath || null);
      preview = next;
      selectedRepoPaths = {};
      selectedMcpKeys = {};
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  function toggleRepo(path: string, next: boolean) {
    selectedRepoPaths = { ...selectedRepoPaths, [path]: next };
  }

  function toggleMcp(key: string, next: boolean) {
    selectedMcpKeys = { ...selectedMcpKeys, [key]: next };
  }

  function setAllRepos(checked: boolean) {
    const next: Record<string, boolean> = {};
    if (checked) {
      for (const repo of selectableRepos) {
        next[repo.path] = true;
      }
    }
    selectedRepoPaths = next;
  }

  function setAllMcps(checked: boolean) {
    const next: Record<string, boolean> = {};
    if (checked && preview) {
      for (const mcp of preview.mcp_servers) {
        next[mcpSelectionKey(mcp)] = true;
      }
    }
    selectedMcpKeys = next;
  }

  async function openImportedRepo(repo: ImportedRepoEntry) {
    error = null;
    try {
      await repoStore.openRepo(repo.path, {
        group: repo.group,
        activate: true,
        deferTrust: true,
      });
    } catch (err) {
      error = formatError(err);
    }
  }

  async function importSelected() {
    if (!hasSelection || importing) return;
    importing = true;
    error = null;
    receipt = null;
    try {
      const result = await runBatchWorkspaceImport(selectedRepos, selectedMcps, {
        openRepo: (path, extras) => repoStore.openRepo(path, extras),
        applyMcp: (servers) => applyWorkspaceImport(servers),
      });
      receipt = result.receiptMessage;
      if (result.savedMcpCount > 0 && typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent("waylode:imported-mcp-updated"));
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      importing = false;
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
          Import from Cursor / VS Code / GitKraken / Conductor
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
            <option value="conductor">Conductor</option>
            <option value="claude">Claude Code MCP</option>
            <option value="codex">Codex MCP</option>
          </select>
          <input
            type="text"
            class="gp-field flex-1"
            placeholder="Optional .code-workspace, Conductor, or config path"
            bind:value={customPath}
            aria-label="Custom workspace file path"
          />
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={loading || importing}
            onclick={() => void scan()}
            data-testid="workspace-import-scan-btn"
          >
            <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
            <span>Preview</span>
          </button>
        </div>

        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if receipt}
          <div
            class="gp-notice text-meta"
            data-tone="ok"
            role="status"
            data-testid="workspace-import-receipt"
          >
            {receipt}
          </div>
        {/if}

        {#if preview}
          {#if preview.warnings.length > 0}
            <div class="gp-notice text-micro" data-tone="warn">
              {preview.warnings.join(" · ")}
            </div>
          {/if}
          <div class="text-micro text-textMuted">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label">Discovered Repositories ({preview.repositories.length})</h3>
              {#if selectableRepos.length > 0}
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={() => setAllRepos(selectedRepos.length < selectableRepos.length)}
                  >
                    {selectedRepos.length === selectableRepos.length ? "Clear" : "Select all"}
                  </button>
                </div>
              {/if}
            </div>
            {#if preview.repositories.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-48 overflow-y-auto">
                {#each preview.repositories as repo (repo.path)}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-repo-row"
                  >
                    <div class="flex items-center gap-2 min-w-0">
                      <Checkbox
                        ariaLabel={`Select repository ${repo.name}`}
                        checked={Boolean(selectedRepoPaths[repo.path])}
                        disabled={!repo.exists || importing}
                        testId="imported-repository-checkbox"
                        onchange={(next) => toggleRepo(repo.path, next)}
                      />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                          <FolderGit2 size={12} class="text-accent shrink-0" />
                          <span class="truncate">{repo.name}</span>
                          <span class="gp-chip" data-tone="neutral">{repo.source}</span>
                          {#if repo.group}
                            <span
                              class="gp-chip"
                              data-tone="accent"
                              data-testid="imported-repo-group"
                            >
                              {repo.group}
                            </span>
                          {/if}
                        </div>
                        <div class="text-micro text-textMuted font-mono truncate">{repo.path}</div>
                      </div>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      disabled={!repo.exists || importing}
                      onclick={() => void openImportedRepo(repo)}
                    >
                      {repo.exists ? "Open" : "Missing"}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
              {#if preview.mcp_servers.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() =>
                    setAllMcps(selectedMcps.length < (preview?.mcp_servers.length ?? 0))}
                >
                  {selectedMcps.length === preview.mcp_servers.length ? "Clear" : "Select all"}
                </button>
              {/if}
            </div>
            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                {#each preview.mcp_servers as mcp (mcpSelectionKey(mcp))}
                  {@const key = mcpSelectionKey(mcp)}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-mcp-row"
                  >
                    <div class="flex items-center gap-2 min-w-0">
                      <Checkbox
                        ariaLabel={`Select MCP server ${mcp.name}`}
                        checked={Boolean(selectedMcpKeys[key])}
                        disabled={importing}
                        testId="imported-mcp-checkbox"
                        onchange={(next) => toggleMcp(key, next)}
                      />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                          <Plug size={12} class="text-accent shrink-0" />
                          <span class="truncate">{mcp.name}</span>
                          <span class="gp-chip" data-tone="neutral">{mcp.source}</span>
                        </div>
                        <div class="text-micro text-textMuted font-mono truncate">
                          {mcp.command} {mcp.args.join(" ")}
                        </div>
                      </div>
                    </div>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {/if}
      </div>
      <footer class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="text-micro text-textMuted">
          {#if hasSelection}
            {selectedRepos.length} {selectedRepos.length === 1 ? "repository" : "repositories"} ·
            {selectedMcps.length} MCP {selectedMcps.length === 1 ? "server" : "servers"} selected
          {:else}
            Select repositories or MCP servers to import
          {/if}
        </div>
        <div class="flex items-center gap-2">
          <button type="button" class="gp-btn" data-size="sm" onclick={onClose}>
            Close
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={!hasSelection || importing}
            onclick={() => void importSelected()}
            data-testid="workspace-import-apply-btn"
          >
            <Check size={12} />
            <span>{importing ? "Importing…" : "Import selected"}</span>
          </button>
        </div>
      </footer>
    </div>
  </div>
{/if}
