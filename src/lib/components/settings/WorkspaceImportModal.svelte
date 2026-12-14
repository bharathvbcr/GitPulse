<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, FolderGit2, Plug, RefreshCw, X } from "@lucide/svelte";
  import {
    listImportedMcpServers,
    previewWorkspaceImport,
    saveImportedMcpServers,
    type ImportedMcpEntry,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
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
  let savingMcp = $state(false);
  let error = $state<string | null>(null);
  let mcpNotice = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let savedMcpKeys = $state<Set<string>>(new Set());
  let selectedMcpKeys = $state<Set<string>>(new Set());

  function mcpKey(entry: Pick<ImportedMcpEntry, "source" | "name">): string {
    return `${entry.source}:${entry.name}`;
  }

  async function scan() {
    loading = true;
    error = null;
    mcpNotice = null;
    try {
      const [nextPreview, persisted] = await Promise.all([
        previewWorkspaceImport(sourceKind || null, customPath || null),
        listImportedMcpServers().catch(() => [] as ImportedMcpEntry[]),
      ]);
      preview = nextPreview;
      savedMcpKeys = new Set(persisted.map(mcpKey));
      selectedMcpKeys = new Set(
        nextPreview.mcp_servers
          .map(mcpKey)
          .filter((key) => !savedMcpKeys.has(key)),
      );
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  async function openImportedRepo(path: string) {
    await repoStore.openRepo(path);
    onClose?.();
  }

  function toggleMcp(key: string) {
    const next = new Set(selectedMcpKeys);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    selectedMcpKeys = next;
  }

  const selectedMcpServers = $derived(
    (preview?.mcp_servers ?? []).filter((entry) => selectedMcpKeys.has(mcpKey(entry))),
  );

  async function handleImportMcp() {
    if (selectedMcpServers.length === 0) return;
    savingMcp = true;
    error = null;
    mcpNotice = null;
    try {
      const receipt = await saveImportedMcpServers(selectedMcpServers);
      savedMcpKeys = new Set(receipt.servers.map(mcpKey));
      selectedMcpKeys = new Set();
      mcpNotice = `Imported ${receipt.saved_count} MCP ${receipt.saved_count === 1 ? "server" : "servers"} locally (${receipt.total_count} saved).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      savingMcp = false;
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
          <div class="text-micro text-textMuted">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          <div class="flex flex-col gap-1.5">
            <h3 class="gp-label">Discovered Repositories ({preview.repositories.length})</h3>
            {#if preview.repositories.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-48 overflow-y-auto">
                {#each preview.repositories as repo (repo.path)}
                  <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40" data-testid="imported-repo-row">
                    <div class="min-w-0">
                      <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                        <FolderGit2 size={12} class="text-accent shrink-0" />
                        <span>{repo.name}</span>
                        <span class="gp-chip" data-tone="neutral">{repo.source}</span>
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">{repo.path}</div>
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
            {/if}
          </div>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
              {#if preview.mcp_servers.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={savingMcp || selectedMcpServers.length === 0}
                  onclick={() => void handleImportMcp()}
                  data-testid="workspace-import-mcp-save-btn"
                >
                  <Plug size={11} />
                  <span>
                    {savingMcp
                      ? "Importing…"
                      : `Import ${selectedMcpServers.length} MCP ${selectedMcpServers.length === 1 ? "server" : "servers"}`}
                  </span>
                </button>
              {/if}
            </div>
            {#if mcpNotice}
              <div class="gp-notice text-micro" data-tone="ok" role="status" data-testid="workspace-import-mcp-notice">
                {mcpNotice}
              </div>
            {/if}
            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                {#each preview.mcp_servers as mcp (mcpKey(mcp))}
                  {@const key = mcpKey(mcp)}
                  {@const alreadySaved = savedMcpKeys.has(key)}
                  <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40" data-testid="imported-mcp-row">
                    <div class="flex items-center gap-2 min-w-0">
                      <Checkbox
                        checked={selectedMcpKeys.has(key)}
                        ariaLabel={`Select MCP server ${mcp.name}`}
                        onchange={() => toggleMcp(key)}
                      />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                          <Plug size={12} class="text-accent shrink-0" />
                          <span>{mcp.name}</span>
                          <span class="gp-chip" data-tone="neutral">{mcp.source}</span>
                          {#if alreadySaved}
                            <span class="gp-chip" data-tone="ok">
                              <Check size={10} />
                              <span>Imported</span>
                            </span>
                          {/if}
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
    </div>
  </div>
{/if}
