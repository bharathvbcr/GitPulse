<script lang="ts">
  import { untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    Copy,
    Download,
    FolderGit2,
    KeyRound,
    Layers,
    Plug,
    RefreshCw,
    ShieldCheck,
    User,
    X,
  } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import { invoke } from "../../ipc/invoke";
  import Checkbox from "../Checkbox.svelte";
  import type { FolderList, FolderListing, FolderPreview } from "../../repos/trustedFolders";
  import {
    applyImportedMcpServers,
    previewWorkspaceImport,
    type ApplyMcpServersResult,
    type ImportedMcpEntry,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    deduplicateImportedRepos,
    deriveParentTrustFolders,
    formatAllMcpServersJson,
    formatImportSourceLabel,
    formatMcpServerJson,
    isRepoInsideTrustedFolder,
    resolveConflictSafeMcpNames,
  } from "../../settings/workspaceImportMerge";
  import { repoStore } from "../../stores/repoStore";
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
  let error = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let trustedFolders = $state<FolderListing[]>([]);
  let selectedRepoPaths = $state<string[]>([]);
  let openingSelected = $state(false);
  let trustingFolder = $state<string | null>(null);
  let trustNotice = $state<string | null>(null);
  let applyingMcpKey = $state<string | null>(null);
  let mcpStatusNotice = $state<string | null>(null);
  let mcpError = $state<string | null>(null);
  let copiedKey = $state<string | null>(null);

  const dedupedRepos = $derived(
    preview ? deduplicateImportedRepos(preview.repositories) : [],
  );
  const resolvedMcps = $derived(
    preview ? resolveConflictSafeMcpNames(preview.mcp_servers) : [],
  );
  const parentFolders = $derived(
    deriveParentTrustFolders(dedupedRepos, trustedFolders),
  );
  const existingSelectedPaths = $derived(
    selectedRepoPaths.filter((p) => dedupedRepos.some((r) => r.path === p && r.exists)),
  );

  async function refreshTrustedFolders() {
    try {
      const list = await invoke<FolderList>("cmd_list_trusted_folders");
      trustedFolders = list.folders ?? [];
    } catch {
      trustedFolders = [];
    }
  }

  async function scan() {
    loading = true;
    error = null;
    mcpStatusNotice = null;
    mcpError = null;
    trustNotice = null;
    try {
      const [nextPreview] = await Promise.all([
        previewWorkspaceImport(sourceKind || null, customPath || null),
        refreshTrustedFolders(),
      ]);
      preview = nextPreview;
      selectedRepoPaths = deduplicateImportedRepos(nextPreview.repositories)
        .filter((r) => r.exists)
        .map((r) => r.path);
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !untrack(() => preview) && !untrack(() => loading)) {
      void scan();
    }
  });

  function toggleRepoSelection(path: string) {
    if (selectedRepoPaths.includes(path)) {
      selectedRepoPaths = selectedRepoPaths.filter((p) => p !== path);
    } else {
      selectedRepoPaths = [...selectedRepoPaths, path];
    }
  }

  async function openImportedRepo(path: string) {
    await repoStore.openRepo(path);
    onClose?.();
  }

  async function openSelectedRepos() {
    if (existingSelectedPaths.length === 0 || openingSelected) return;
    openingSelected = true;
    try {
      for (const path of existingSelectedPaths) {
        await repoStore.openRepo(path);
      }
      onClose?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      openingSelected = false;
    }
  }

  async function trustParentFolder(folderPath: string) {
    if (trustingFolder) return;
    trustingFolder = folderPath;
    trustNotice = null;
    try {
      const inspected = await invoke<FolderPreview>("cmd_inspect_trusted_folder", {
        path: folderPath,
      });
      if (inspected.refused) {
        trustNotice = `${folderPath}: ${inspected.refused}`;
        return;
      }
      if (!inspected.trusted) {
        const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
          path: inspected.path,
          expectedIdentity: inspected.identity,
        });
        trustNotice = granted
          ? `Trusted parent folder ${inspected.path}.`
          : "Parent folder trust was not confirmed.";
      }
      await refreshTrustedFolders();
    } catch (err) {
      trustNotice = formatError(err);
    } finally {
      trustingFolder = null;
    }
  }

  function formatApplySummary(res: ApplyMcpServersResult): string {
    const parts: string[] = [];
    if (res.applied_count > 0) {
      parts.push(`Applied ${res.applied_count} MCP server${res.applied_count === 1 ? "" : "s"}`);
    }
    if (res.renamed_count > 0) {
      const renamedLabels = res.outcomes
        .filter((o) => o.status === "renamed")
        .map((o) => `${o.original_name} → ${o.saved_name}`);
      parts.push(`renamed on conflict (${renamedLabels.join(", ")})`);
    }
    if (res.skipped_count > 0) {
      parts.push(`${res.skipped_count} already configured`);
    }
    const summary = parts.length > 0 ? parts.join(" · ") : "No changes written";
    return `${summary} (${res.config_path})`;
  }

  async function applyMcpEntries(entries: ImportedMcpEntry[], key: string) {
    if (entries.length === 0 || applyingMcpKey) return;
    applyingMcpKey = key;
    mcpError = null;
    mcpStatusNotice = null;
    try {
      const res = await applyImportedMcpServers(entries);
      mcpStatusNotice = formatApplySummary(res);
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      applyingMcpKey = null;
    }
  }

  async function copyJson(text: string, key: string) {
    mcpError = null;
    const copied = await copyText(text);
    if (copied) {
      copiedKey = key;
      mcpStatusNotice = "Copied MCP configuration JSON to clipboard.";
    } else {
      mcpError = "Could not copy MCP configuration JSON to clipboard.";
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
      class="gp-card w-full max-w-3xl max-h-[85vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
          Import from Cursor / VS Code / GitKraken &amp; Git Clients
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        <div class="flex items-center gap-2 flex-wrap">
          <select
            class="gp-select"
            bind:value={sourceKind}
            aria-label="Import source"
            data-testid="workspace-import-source-select"
          >
            <option value="">All sources</option>
            <option value="gitkraken">GitKraken</option>
            <option value="fork">Fork</option>
            <option value="sublime_merge">Sublime Merge</option>
            <option value="lazygit">lazygit</option>
            <option value="tower">Tower</option>
            <option value="github_desktop">GitHub Desktop</option>
            <option value="cursor">Cursor</option>
            <option value="vscode">VS Code (.code-workspace)</option>
            <option value="claude">Claude Code MCP</option>
            <option value="codex">Codex MCP</option>
          </select>
          <input
            type="text"
            class="gp-field flex-1"
            placeholder="Optional .code-workspace, plist, YAML, or JSON config path"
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
            <div class="gp-notice text-micro" data-tone="warn" data-testid="workspace-import-warnings">
              {preview.warnings.join(" · ")}
            </div>
          {/if}
          <div class="text-micro text-textMuted">
            Scanned: {preview.scanned_sources.join(", ") || "default locations"}
          </div>

          {#if parentFolders.length > 0}
            <div class="flex flex-col gap-1.5" data-testid="workspace-import-trust-section">
              <h3 class="gp-label">Parent Folder Trust</h3>
              <div class="flex flex-wrap gap-1.5">
                {#each parentFolders.slice(0, 6) as folder (folder.path)}
                  <div class="gp-card px-2 py-1 flex items-center gap-2 bg-background/40">
                    <ShieldCheck
                      size={12}
                      class={folder.trusted ? "text-success shrink-0" : "text-textMuted shrink-0"}
                    />
                    <span class="text-micro font-mono text-textPrimary truncate max-w-64">
                      {folder.path}
                    </span>
                    <span class="gp-chip" data-tone={folder.trusted ? "ok" : "neutral"}>
                      {folder.trusted
                        ? "Trusted"
                        : `${folder.repoCount} ${folder.repoCount === 1 ? "repository" : "repositories"}`}
                    </span>
                    {#if !folder.trusted}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="xs"
                        disabled={trustingFolder === folder.path}
                        onclick={() => void trustParentFolder(folder.path)}
                      >
                        Trust folder
                      </button>
                    {/if}
                  </div>
                {/each}
              </div>
              {#if trustNotice}
                <div class="gp-notice text-micro" data-tone="info">{trustNotice}</div>
              {/if}
            </div>
          {/if}

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label">Discovered Repositories ({dedupedRepos.length})</h3>
              {#if existingSelectedPaths.length > 1}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="xs"
                  disabled={openingSelected}
                  onclick={() => void openSelectedRepos()}
                  data-testid="workspace-import-open-selected-btn"
                >
                  Open selected ({existingSelectedPaths.length})
                </button>
              {/if}
            </div>
            {#if dedupedRepos.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-48 overflow-y-auto">
                {#each dedupedRepos as repo (repo.path)}
                  {@const isTrusted = isRepoInsideTrustedFolder(repo.path, trustedFolders)}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-repo-row"
                  >
                    <div class="flex items-center gap-2 min-w-0">
                      <Checkbox
                        checked={selectedRepoPaths.includes(repo.path)}
                        disabled={!repo.exists}
                        onchange={() => toggleRepoSelection(repo.path)}
                        ariaLabel={`Select ${repo.name}`}
                      />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5 flex-wrap">
                          <FolderGit2 size={12} class="text-accent shrink-0" />
                          <span>{repo.name}</span>
                          {#each repo.sources as src (src)}
                            <span class="gp-chip" data-tone="neutral">
                              {formatImportSourceLabel(src)}
                            </span>
                          {/each}
                          {#each repo.groups as grp (grp)}
                            <span class="gp-chip" data-tone="accent">{grp}</span>
                          {/each}
                          {#if repo.exists}
                            <span class="gp-chip" data-tone={isTrusted ? "ok" : "warn"}>
                              {isTrusted ? "Trusted" : "Untrusted"}
                            </span>
                          {/if}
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
            {/if}
          </div>

          {#if preview.gitkraken_profiles && preview.gitkraken_profiles.length > 0}
            <div class="flex flex-col gap-1.5" data-testid="gitkraken-profiles-section">
              <div class="flex items-center justify-between gap-2">
                <h3 class="gp-label">
                  GitKraken Profiles &amp; Workspaces ({preview.gitkraken_profiles.length})
                </h3>
                <span class="text-micro text-textMuted">
                  Read-only reference — external Git &amp; SSH configs are never modified
                </span>
              </div>
              <ul class="flex flex-col gap-1.5 max-h-40 overflow-y-auto">
                {#each preview.gitkraken_profiles as profile (profile.profile_name)}
                  <li
                    class="gp-card p-2 flex flex-col gap-1 bg-background/40"
                    data-testid="gitkraken-profile-row"
                  >
                    <div class="flex items-center gap-1.5 flex-wrap text-xs font-medium text-textPrimary">
                      <Layers size={12} class="text-accent shrink-0" />
                      <span>{profile.profile_name}</span>
                      {#each profile.workspace_names as ws (ws)}
                        <span class="gp-chip" data-tone="accent">{ws}</span>
                      {/each}
                      {#if profile.use_local_ssh_agent}
                        <span class="gp-chip" data-tone="neutral">Local SSH agent</span>
                      {/if}
                    </div>
                    {#if profile.git_user_name || profile.git_user_email}
                      <div class="text-micro text-textMuted flex items-center gap-1.5">
                        <User size={11} class="shrink-0" />
                        <span>
                          {[profile.git_user_name, profile.git_user_email ? `<${profile.git_user_email}>` : null]
                            .filter(Boolean)
                            .join(" ")}
                        </span>
                      </div>
                    {/if}
                    {#if profile.ssh_key_path}
                      <div class="text-micro text-textMuted font-mono flex items-center gap-1.5 truncate">
                        <KeyRound size={11} class="shrink-0" />
                        <span class="truncate">{profile.ssh_key_path}</span>
                      </div>
                    {/if}
                  </li>
                {/each}
              </ul>
            </div>
          {/if}

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">Discovered MCP Servers ({resolvedMcps.length})</h3>
              {#if resolvedMcps.length > 0}
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="xs"
                    disabled={applyingMcpKey !== null}
                    onclick={() => void applyMcpEntries(preview.mcp_servers, "__all__")}
                    data-testid="mcp-apply-all-btn"
                  >
                    <Download size={11} />
                    <span>Apply all</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="xs"
                    onclick={() =>
                      void copyJson(formatAllMcpServersJson(preview.mcp_servers), "__all__")
                    }
                    data-testid="mcp-copy-all-btn"
                  >
                    {#if copiedKey === "__all__"}
                      <Check size={11} />
                    {:else}
                      <Copy size={11} />
                    {/if}
                    <span>Copy all MCP JSON</span>
                  </button>
                </div>
              {/if}
            </div>

            {#if mcpError}
              <div class="gp-notice text-micro" data-tone="danger" role="alert">{mcpError}</div>
            {/if}
            {#if mcpStatusNotice}
              <div
                class="gp-notice text-micro"
                data-tone="ok"
                data-testid="mcp-apply-status"
              >
                {mcpStatusNotice}
              </div>
            {/if}

            {#if resolvedMcps.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-44 overflow-y-auto">
                {#each resolvedMcps as item (`${item.entry.source}:${item.entry.name}:${item.resolvedName}`)}
                  {@const rowKey = `${item.entry.source}:${item.entry.name}`}
                  <li
                    class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                    data-testid="imported-mcp-row"
                  >
                    <div class="min-w-0">
                      <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                        <Plug size={12} class="text-accent shrink-0" />
                        <span>{item.entry.name}</span>
                        {#if item.renamed}
                          <span class="gp-chip" data-tone="warn">
                            Saves as {item.resolvedName}
                          </span>
                        {/if}
                        <span class="gp-chip" data-tone="neutral">
                          {formatImportSourceLabel(item.entry.source)}
                        </span>
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {item.entry.command} {item.entry.args.join(" ")}
                      </div>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="xs"
                        disabled={applyingMcpKey !== null}
                        onclick={() => void applyMcpEntries([item.entry], rowKey)}
                        data-testid="mcp-apply-btn"
                      >
                        <Download size={11} />
                        <span>Apply</span>
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="xs"
                        onclick={() =>
                          void copyJson(
                            formatMcpServerJson(item.entry, item.resolvedName),
                            rowKey,
                          )
                        }
                        data-testid="mcp-copy-btn"
                      >
                        {#if copiedKey === rowKey}
                          <Check size={11} />
                        {:else}
                          <Copy size={11} />
                        {/if}
                        <span>Copy JSON</span>
                      </button>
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
