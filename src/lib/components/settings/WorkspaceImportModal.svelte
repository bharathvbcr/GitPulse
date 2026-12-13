<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { FolderGit2, Info, Plug, RefreshCw, X } from "@lucide/svelte";
  import {
    applyImportedMcpServers,
    previewWorkspaceImport,
    type ImportedMcpEntry,
    type ImportedRepoEntry,
    type McpImportReceipt,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import { repoStore } from "../../stores/repoStore";
  import { listWorkspaces } from "../../workbench/client";
  import { importSummary, importTabGroups, tabGroups } from "../../workbench/workspaceImport";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";

  let {
    isOpen = false,
    onClose,
    initialPreview = null,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    initialPreview?: WorkspaceImportPreview | null;
  } = $props();

  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let error = $state<string | null>(null);
  let scannedPreview = $state<WorkspaceImportPreview | null>(null);
  let hasScanned = $state(false);
  const preview = $derived(hasScanned ? scannedPreview : initialPreview);

  let repoSelectionOverride = $state<string[] | null>(null);
  let openedRepoPaths = $state<string[]>([]);
  let openingRepos = $state(false);
  let importingGroups = $state(false);
  let workspaceNotice = $state<string | null>(null);
  let workspaceError = $state<string | null>(null);

  let mcpSelectionOverride = $state<string[] | null>(null);
  let importedMcpKeys = $state<string[]>([]);
  let importingMcp = $state(false);
  let mcpReceipt = $state<McpImportReceipt | null>(null);
  let mcpError = $state<string | null>(null);

  function mcpKey(mcp: Pick<ImportedMcpEntry, "source" | "name">): string {
    return `${mcp.source}:${mcp.name}`;
  }

  function repoSources(repo: ImportedRepoEntry): string[] {
    return repo.sources && repo.sources.length > 0 ? repo.sources : [repo.source];
  }

  const selectedRepoPaths = $derived(
    repoSelectionOverride ??
      (preview ? preview.repositories.filter((r) => r.exists).map((r) => r.path) : []),
  );
  const selectedMcpKeys = $derived(
    mcpSelectionOverride ??
      (preview
        ? preview.mcp_servers.filter((m) => !m.has_redacted_secrets).map((m) => mcpKey(m))
        : []),
  );

  async function scan() {
    loading = true;
    error = null;
    workspaceNotice = null;
    workspaceError = null;
    mcpReceipt = null;
    mcpError = null;
    try {
      const result = await previewWorkspaceImport(sourceKind || null, customPath || null);
      scannedPreview = result;
      hasScanned = true;
      repoSelectionOverride = null;
      mcpSelectionOverride = null;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  const existingRepos = $derived(preview ? preview.repositories.filter((r) => r.exists) : []);
  const selectedExistingRepos = $derived(
    existingRepos.filter((r) => selectedRepoPaths.includes(r.path)),
  );
  const importableGroups = $derived(tabGroups(existingRepos));
  const selectedMcps = $derived(
    preview ? preview.mcp_servers.filter((m) => selectedMcpKeys.includes(mcpKey(m))) : [],
  );
  const redactedOrEnvMcpCount = $derived(
    preview
      ? preview.mcp_servers.filter(
          (m) => m.has_redacted_secrets || (m.omitted_env_keys && m.omitted_env_keys.length > 0),
        ).length
      : 0,
  );

  function toggleRepoSelection(repo: ImportedRepoEntry) {
    if (!repo.exists) return;
    if (selectedRepoPaths.includes(repo.path)) {
      repoSelectionOverride = selectedRepoPaths.filter((p) => p !== repo.path);
    } else {
      repoSelectionOverride = [...selectedRepoPaths, repo.path];
    }
  }

  function toggleMcpSelection(mcp: ImportedMcpEntry) {
    const key = mcpKey(mcp);
    if (selectedMcpKeys.includes(key)) {
      mcpSelectionOverride = selectedMcpKeys.filter((k) => k !== key);
    } else {
      mcpSelectionOverride = [...selectedMcpKeys, key];
    }
  }

  async function openImportedRepo(repo: ImportedRepoEntry) {
    if (!repo.exists) return;
    workspaceError = null;
    try {
      await repoStore.openRepo(repo.path, { group: repo.group ?? undefined });
      if (!openedRepoPaths.includes(repo.path)) {
        openedRepoPaths = [...openedRepoPaths, repo.path];
      }
    } catch (err) {
      workspaceError = formatError(err);
    }
  }

  async function openSelectedRepos() {
    if (selectedExistingRepos.length === 0 || openingRepos) return;
    openingRepos = true;
    workspaceError = null;
    try {
      for (const repo of selectedExistingRepos) {
        if (!repo.exists) continue;
        await repoStore.openRepo(repo.path, { group: repo.group ?? undefined });
        if (!openedRepoPaths.includes(repo.path)) {
          openedRepoPaths = [...openedRepoPaths, repo.path];
        }
      }
    } catch (err) {
      workspaceError = formatError(err);
    } finally {
      openingRepos = false;
    }
  }

  async function importGroupsAsWorkspaces() {
    if (importableGroups.length === 0 || importingGroups) return;
    importingGroups = true;
    workspaceError = null;
    workspaceNotice = null;
    try {
      const existingPage = await listWorkspaces();
      const report = await importTabGroups(importableGroups, existingPage.items);
      workspaceNotice = importSummary(report);
    } catch (err) {
      workspaceError = formatError(err);
    } finally {
      importingGroups = false;
    }
  }

  async function importMcpEntries(entries: ImportedMcpEntry[]) {
    if (entries.length === 0 || importingMcp) return;
    importingMcp = true;
    mcpError = null;
    try {
      const receipt = await applyImportedMcpServers(entries);
      mcpReceipt = receipt;
      const nextImported = new Set(importedMcpKeys);
      for (const saved of receipt.saved) {
        nextImported.add(mcpKey(saved));
      }
      for (const skipped of receipt.skipped) {
        if (skipped.reason.toLowerCase().includes("already saved")) {
          nextImported.add(mcpKey(skipped));
        }
      }
      importedMcpKeys = [...nextImported];
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      importingMcp = false;
    }
  }

  function formatMcpReceiptSummary(receipt: McpImportReceipt): string {
    const parts: string[] = [];
    if (receipt.saved.length > 0) {
      parts.push(
        `${receipt.saved.length} MCP ${receipt.saved.length === 1 ? "server" : "servers"} saved to Waylode config.`,
      );
    }
    if (receipt.skipped.length > 0) {
      parts.push(
        `${receipt.skipped.length} ${receipt.skipped.length === 1 ? "entry" : "entries"} already imported or duplicate.`,
      );
    }
    const redactedRejected = receipt.rejected.filter((r) =>
      r.reason.toLowerCase().includes("redacted"),
    );
    const otherRejected = receipt.rejected.length - redactedRejected.length;
    if (redactedRejected.length > 0) {
      parts.push(
        `${redactedRejected.length} ${redactedRejected.length === 1 ? "entry" : "entries"} with redacted secrets requires manual environment setup.`,
      );
    }
    if (otherRejected > 0) {
      parts.push(
        `${otherRejected} ${otherRejected === 1 ? "entry" : "entries"} rejected (${receipt.rejected
          .filter((r) => !r.reason.toLowerCase().includes("redacted"))
          .map((r) => `${r.name || "unnamed"}: ${r.reason}`)
          .join("; ")}).`,
      );
    }
    if (receipt.warnings.length > 0) {
      parts.push(receipt.warnings.join(" "));
    }
    return parts.join(" ") || "No MCP servers were imported.";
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
      class="gp-card w-full max-w-[840px] max-h-[85vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40 border-b border-border/60">
        <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
          Import from Cursor / VS Code / GitKraken
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>
      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-4">
        <div class="flex flex-col gap-1.5">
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
              class="gp-field flex-1 min-w-[200px]"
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
          {#if preview}
            <div class="text-micro text-textMuted font-mono truncate">
              Scanned: {preview.scanned_sources.join(", ") || "default locations"}
            </div>
          {/if}
        </div>

        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {:else if preview}
          {#if preview.warnings.length > 0}
            <div class="gp-notice text-micro" data-tone="warn">
              {preview.warnings.join(" · ")}
            </div>
          {/if}

          <section class="flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered Repositories ({preview.repositories.length})</h3>
              {#if preview.repositories.length > 0}
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="secondary"
                    data-size="sm"
                    disabled={selectedExistingRepos.length === 0 || openingRepos}
                    onclick={() => void openSelectedRepos()}
                    data-testid="open-selected-repos-btn"
                  >
                    Open selected ({selectedExistingRepos.length})
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={importableGroups.length === 0 || importingGroups}
                    onclick={() => void importGroupsAsWorkspaces()}
                    data-testid="import-groups-btn"
                  >
                    Import groups as workspaces
                  </button>
                </div>
              {/if}
            </div>

            {#if workspaceError}
              <div class="gp-notice text-meta" data-tone="danger" role="alert">{workspaceError}</div>
            {:else if workspaceNotice}
              <div class="gp-notice text-meta" data-tone="info" data-testid="workspace-import-notice">
                {workspaceNotice}
              </div>
            {/if}

            {#if preview.repositories.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1.5 max-h-56 overflow-y-auto">
                {#each preview.repositories as repo (`${repo.source}:${repo.path}`)}
                  {@const isOpened = openedRepoPaths.includes(repo.path)}
                  {@const isSelected = selectedRepoPaths.includes(repo.path)}
                  <li
                    class="gp-card px-3 py-2 flex items-center justify-between gap-3 bg-background/40"
                    data-testid="imported-repo-row"
                  >
                    <div class="min-w-0 flex items-center gap-2 flex-1">
                      <input
                        type="checkbox"
                        class="gp-check shrink-0"
                        checked={repo.exists && isSelected}
                        disabled={!repo.exists}
                        aria-label={`Select ${repo.name}`}
                        onchange={() => toggleRepoSelection(repo)}
                        data-testid="imported-repo-checkbox"
                      />
                      <FolderGit2 size={14} class="text-accent shrink-0" />
                      <span class="text-xs font-medium text-textPrimary shrink-0">{repo.name}</span>
                      {#each repoSources(repo) as src (src)}
                        <span class="gp-chip shrink-0" data-tone="neutral">{src}</span>
                      {/each}
                      {#if repo.group}
                        <span class="gp-chip shrink-0" data-tone="info" data-testid="imported-repo-group">
                          {repo.group}
                        </span>
                      {/if}
                      <span class="text-micro text-textMuted font-mono truncate">{repo.path}</span>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      disabled={!repo.exists || isOpened}
                      onclick={() => void openImportedRepo(repo)}
                      data-testid="open-repo-row-btn"
                    >
                      {#if !repo.exists}
                        Missing
                      {:else if isOpened}
                        Opened
                      {:else}
                        Open
                      {/if}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>

          <section class="flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
              {#if preview.mcp_servers.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="secondary"
                  data-size="sm"
                  disabled={selectedMcps.length === 0 || importingMcp}
                  onclick={() => void importMcpEntries(selectedMcps)}
                  data-testid="import-selected-mcp-btn"
                >
                  Import selected MCP ({selectedMcps.length})
                </button>
              {/if}
            </div>

            {#if mcpError}
              <div class="gp-notice text-meta" data-tone="danger" role="alert">{mcpError}</div>
            {:else if mcpReceipt}
              <div
                class="gp-notice text-meta flex items-center gap-2"
                data-tone={mcpReceipt.rejected.length > 0 || mcpReceipt.warnings.length > 0 ? "warn" : "info"}
                data-testid="mcp-import-receipt"
              >
                <Info size={14} class="shrink-0" />
                <span>{formatMcpReceiptSummary(mcpReceipt)}</span>
              </div>
            {:else if redactedOrEnvMcpCount > 0}
              <div
                class="gp-notice text-micro flex items-center gap-2"
                data-tone="warn"
                data-testid="mcp-redacted-warning"
              >
                <Info size={13} class="shrink-0" />
                <span>
                  {redactedOrEnvMcpCount} MCP {redactedOrEnvMcpCount === 1 ? "entry has" : "entries have"} redacted secrets or omitted environment variables and will require manual environment setup.
                </span>
              </div>
            {/if}

            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1.5 max-h-48 overflow-y-auto">
                {#each preview.mcp_servers as mcp (`${mcp.source}:${mcp.name}`)}
                  {@const key = mcpKey(mcp)}
                  {@const isImported = importedMcpKeys.includes(key)}
                  {@const isSelected = selectedMcpKeys.includes(key)}
                  <li
                    class="gp-card px-3 py-2 flex items-center justify-between gap-3 bg-background/40"
                    data-testid="imported-mcp-row"
                  >
                    <div class="min-w-0 flex items-center gap-2 flex-1">
                      <input
                        type="checkbox"
                        class="gp-check shrink-0"
                        checked={isSelected}
                        aria-label={`Select MCP server ${mcp.name}`}
                        onchange={() => toggleMcpSelection(mcp)}
                        data-testid="imported-mcp-checkbox"
                      />
                      <Plug size={14} class="text-accent shrink-0" />
                      <span class="text-xs font-medium text-textPrimary shrink-0">{mcp.name}</span>
                      <span class="gp-chip shrink-0" data-tone="neutral">{mcp.source}</span>
                      {#if mcp.has_redacted_secrets}
                        <span class="gp-chip shrink-0" data-tone="warn">redacted</span>
                      {:else if mcp.omitted_env_keys && mcp.omitted_env_keys.length > 0}
                        <span class="gp-chip shrink-0" data-tone="warn">manual env</span>
                      {/if}
                      <span class="text-micro text-textMuted font-mono truncate">
                        {mcp.command}{mcp.args.length ? ` ${mcp.args.join(" ")}` : ""}
                      </span>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      disabled={importingMcp || isImported}
                      onclick={() => void importMcpEntries([mcp])}
                      data-testid="import-mcp-row-btn"
                    >
                      {isImported ? "Imported" : "Import"}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>
        {/if}
      </div>
    </div>
  </div>
{/if}
