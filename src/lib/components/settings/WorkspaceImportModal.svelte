<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import Plug from "@lucide/svelte/icons/plug";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import X from "@lucide/svelte/icons/x";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    groupPlans,
    importRows,
    importRun,
    openSummary,
    waitingReason,
  } from "../../settings/workspaceImportRun";
  import Checkbox from "../Checkbox.svelte";
  import { repoStore } from "../../stores/repoStore";
  import { importSummary } from "../../workbench/workspaceImport";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { modalDismiss } from "../modalGuard";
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

  async function scan() {
    loading = true;
    error = null;
    try {
      preview = await previewWorkspaceImport(sourceKind || null, customPath || null);
      selected = new Set();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    // A failed scan waits for Preview: scanning again by itself would never stop.
    if (isOpen && !preview && !loading && !error) void scan();
  });

  let selected = $state.raw<ReadonlySet<string>>(new Set());
  let keepGroups = $state(true);
  /** Outlives this window: see workspaceImportRun.ts. */
  const run = $derived($importRun);
  const running = $derived(run.running);

  const rows = $derived(importRows(preview?.repositories ?? []));
  const available = $derived(rows.filter((row) => row.exists));
  const missing = $derived(rows.filter((row) => !row.exists));
  const chosen = $derived(available.filter((row) => selected.has(row.path)));
  const allChosen = $derived(available.length > 0 && chosen.length === available.length);
  const chosenGroups = $derived(groupPlans(chosen));

  function toggle(path: string) {
    const next = new Set(selected);
    if (!next.delete(path)) next.add(path);
    selected = next;
  }

  function toggleAll() {
    selected = new Set(allChosen ? [] : available.map((row) => row.path));
  }

  async function openChosen() {
    const result = await importRun.open(chosen, keepGroups, { openRepos: repoStore.openRepos });
    // What could not be opened stays chosen, to try again.
    if (result) selected = new Set(result.failed.map((entry) => entry.path));
  }

  const dismiss = modalDismiss(() => onClose?.());
</script>

{#if isOpen}
  <div
    role="presentation"
    onpointerdown={dismiss.onpointerdown}
    onclick={dismiss.onclick}
    onkeydown={dismiss.onkeydown}
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      tabindex="-1"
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
            <option value="github_desktop">GitHub Desktop</option>
            <option value="sublime_merge">Sublime Merge</option>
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
            disabled={loading || running}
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
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label">Discovered Repositories ({rows.length})</h3>
              {#if available.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={running}
                  onclick={toggleAll}
                  data-testid="import-select-all"
                >
                  {allChosen ? "Select none" : "Select all"}
                </button>
              {/if}
            </div>
            {#if rows.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-60 overflow-y-auto">
                {#each rows as row (row.path)}
                  <li data-testid="imported-repo-row">
                    <label class="gp-card p-2 flex items-center gap-2 bg-background/40">
                      <Checkbox
                        checked={row.exists && selected.has(row.path)}
                        disabled={!row.exists || running}
                        ariaLabel={`Open ${row.name} (${row.path})`}
                        onchange={() => toggle(row.path)}
                      />
                      <span class="min-w-0 flex-1">
                        <span class="text-xs font-medium text-textPrimary flex items-center gap-1.5 min-w-0">
                          <FolderGit2 size={12} class="text-accent shrink-0" />
                          <span class="truncate">{row.name}</span>
                          {#each row.sources as source (source)}
                            <span class="gp-chip shrink-0" data-tone="neutral">{source}</span>
                          {/each}
                          {#if !row.exists}
                            <span class="gp-chip shrink-0" data-tone="warn">Missing</span>
                          {/if}
                        </span>
                        <span class="block text-micro text-textMuted font-mono truncate" title={row.path}>{row.path}</span>
                        {#if row.groups.length > 0}
                          <span class="block text-micro text-textMuted truncate">In {row.groups.map((group) => group.name).join(", ")}</span>
                        {/if}
                      </span>
                    </label>
                  </li>
                {/each}
              </ul>
            {/if}
            {#if missing.length > 0}
              <p class="text-micro text-textMuted break-words" data-testid="import-missing">
                Missing, so skipped: {missing.map((row) => row.path).join(", ")}
              </p>
            {/if}
          </div>

          <div class="flex flex-col gap-1.5">
            <h3 class="gp-label">Discovered MCP Servers ({preview.mcp_servers.length})</h3>
            {#if preview.mcp_servers.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                {#each preview.mcp_servers as mcp (`${mcp.source}\u0000${mcp.name}\u0000${mcp.command}`)}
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
      {#if available.length > 0 || run.opened || run.error || run.waiting.length > 0}
        <footer class="flex flex-col gap-2 px-4 py-3 bg-background/40">
          <div class="flex flex-col gap-1 text-meta text-textPrimary max-h-40 overflow-y-auto" role="status" data-testid="import-result">
            {#if run.opened}
              <p>{openSummary(run.opened)}</p>
              {#each run.opened.failed as entry (entry.path)}
                <p class="text-danger break-words">Not opened: {entry.error.includes(entry.path) ? entry.error : `${entry.path}: ${entry.error}`}</p>
              {/each}
            {/if}
            {#if run.report && (run.report.created.length > 0 || run.report.skipped.length > 0 || run.report.failed.length > 0)}
              <p>{importSummary(run.report)}</p>
              {#each run.report.failed as entry (entry.name)}
                <p class="text-danger break-words">{entry.name}: {entry.error}</p>
              {/each}
            {/if}
            {#if run.error}
              <p class="text-danger break-words">{run.error}</p>
            {/if}
            {#if !running}
              {#each run.waiting as group (group.plan.id)}
                <p class="break-words">Workspace “{group.plan.name}” is not saved yet: {waitingReason(group)}.</p>
              {/each}
            {/if}
          </div>
          {#if run.waiting.length > 0 && !run.progress}
            <div class="flex items-center justify-between gap-2">
              <span class="text-micro text-textMuted">
                {#if run.waiting.some((group) => group.untrusted.length > 0)}
                  Trust each repository in its tab, or their folder in Settings → Trusted folders, then come back here.
                {/if}
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={running}
                onclick={() => void importRun.saveWaiting()}
                data-testid="import-save-workspaces"
              >
                Save workspaces
              </button>
            </div>
          {/if}
          {#if available.length > 0}
            <div class="flex items-center justify-between gap-2">
              <Checkbox
                label={`Keep groups as saved workspaces${chosenGroups.length > 0 ? ` (${chosenGroups.length})` : ""}`}
                checked={keepGroups}
                disabled={running || chosenGroups.length === 0}
                onchange={(next) => (keepGroups = next)}
              />
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={running || chosen.length === 0}
                onclick={() => void openChosen()}
                data-testid="import-open-selected"
              >
                {#if run.progress}
                  Opening {run.progress.done} of {run.progress.total}…
                {:else}
                  Open {chosen.length} {chosen.length === 1 ? "repository" : "repositories"}
                {/if}
              </button>
            </div>
          {/if}
        </footer>
      {/if}
    </div>
  </div>
{/if}
