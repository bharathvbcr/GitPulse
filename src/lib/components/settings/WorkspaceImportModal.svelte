<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { FolderGit2, Plug, RefreshCw, X } from "@lucide/svelte";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import { repoStore } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { isDialogEscape } from "../../keyboard/dialogEscape";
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

  async function scan() {
    loading = true;
    error = null;
    try {
      preview = await previewWorkspaceImport(sourceKind || null, customPath || null);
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
  function requestClose() {
    if (loading) return;
    onClose?.();
  }

  let pressedOnScrim = false;
  function onScrimPointerDown(event: PointerEvent) {
    pressedOnScrim = event.target === event.currentTarget;
  }
  function onScrimClick(event: MouseEvent) {
    const hit = pressedOnScrim && event.target === event.currentTarget;
    pressedOnScrim = false;
    if (hit) requestClose();
  }
  function onDialogKeydown(event: KeyboardEvent) {
    if (loading || !isDialogEscape(event)) return;
    event.preventDefault();
    event.stopPropagation();
    requestClose();
  }
</script>

{#if isOpen}
  <!-- Justified: the scrim is a pointer-only dismiss target; Escape is handled
       on the inner role="dialog" card. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    role="presentation"
    onpointerdown={onScrimPointerDown}
    onclick={onScrimClick}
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
      tabindex="-1"
      onkeydown={onDialogKeydown}
      class="gp-card w-full max-w-2xl max-h-[82vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
          Import from Cursor / VS Code / GitKraken
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" disabled={loading} onclick={requestClose}>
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
