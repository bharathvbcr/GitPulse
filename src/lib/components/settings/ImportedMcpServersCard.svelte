<script lang="ts">
  import { onMount } from "svelte";
  import { Plug, RefreshCw, Trash2 } from "@lucide/svelte";
  import {
    listImportedMcpServers,
    saveImportedMcpServers,
    type ImportedMcpServer,
  } from "../../settings/platformOps";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let servers = $state<ImportedMcpServer[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let loaded = false;

  async function load() {
    loading = true;
    error = null;
    try {
      servers = await listImportedMcpServers();
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (active && !loaded && !loading) void load();
  });

  onMount(() => {
    if (active && !loaded && !loading) void load();
    const onUpdated = () => {
      void load();
    };
    window.addEventListener("waylode:imported-mcp-updated", onUpdated);
    return () => {
      window.removeEventListener("waylode:imported-mcp-updated", onUpdated);
    };
  });

  async function removeServer(id: string) {
    saving = true;
    error = null;
    try {
      const remaining = servers.filter((srv) => srv.id !== id);
      servers = await saveImportedMcpServers(remaining);
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-2 pt-2" data-testid="imported-mcp-servers-card">
  <div class="flex items-center justify-between gap-2">
    <div>
      <h5 class="gp-label flex items-center gap-1.5">
        <Plug size={12} class="text-accent" />
        <span>Waylode-managed MCP Registry ({servers.length})</span>
      </h5>
      <p class="text-micro text-textMuted">
        Imported MCP servers stored in <code class="font-mono">tools.json</code> and forwarded to new ACP sessions.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading || saving}
      onclick={() => void load()}
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}

  {#if servers.length === 0}
    <p class="text-micro text-textMuted">
      No imported MCP servers yet. Use the Workspace &amp; MCP Importer to register servers from other tools.
    </p>
  {:else}
    <ul class="flex flex-col gap-1.5">
      {#each servers as srv (srv.id)}
        <li
          class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
          data-testid="managed-mcp-row"
        >
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
              <Plug size={12} class="text-accent shrink-0" />
              <span class="truncate">{srv.name}</span>
              <span class="gp-chip" data-tone="neutral">{srv.source}</span>
            </div>
            <div class="text-micro font-mono text-textMuted truncate">
              {srv.command} {srv.args.join(" ")}
            </div>
          </div>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            data-tone="danger"
            disabled={saving}
            aria-label={`Remove ${srv.name}`}
            onclick={() => void removeServer(srv.id)}
            data-testid="remove-managed-mcp-btn"
          >
            <Trash2 size={12} />
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</div>
