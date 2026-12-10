<script lang="ts">
  import { onMount } from "svelte";
  import { Download, Pencil, Plug, Plus, RefreshCw, Save, Trash2 } from "@lucide/svelte";
  import {
    formatEnvLines,
    listMcpServers,
    mcpServersRevision,
    notifyMcpServersChanged,
    parseEnvLines,
    saveMcpServers,
    type McpServerEntry,
  } from "../../settings/agentHub";
  import { displayName } from "../../repos/paths";
  import { formatError } from "../../ui/formatError";

  let {
    active = false,
    repoPath = null,
    onOpenImporter,
  }: {
    active?: boolean;
    repoPath?: string | null;
    onOpenImporter?: () => void;
  } = $props();

  let servers = $state<McpServerEntry[]>([]);
  let configPath = $state<string>("");
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loadedRepo = $state<string | null>(null);
  let lastRevision = $state(-1);

  let editingName = $state<string | null>(null);
  let draftName = $state("");
  let draftCommand = $state("");
  let draftArgs = $state("");
  let draftEnv = $state("");

  async function load(path: string) {
    loading = true;
    error = null;
    try {
      const cfg = await listMcpServers(path);
      servers = cfg.servers;
      configPath = cfg.path;
      loadedRepo = path;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    if (active && repoPath) void load(repoPath);
  });

  $effect(() => {
    const rev = $mcpServersRevision;
    if (active && repoPath && (repoPath !== loadedRepo || rev !== lastRevision) && !loading) {
      lastRevision = rev;
      void load(repoPath);
    }
  });

  function startEdit(entry: McpServerEntry) {
    editingName = entry.name;
    draftName = entry.name;
    draftCommand = entry.command;
    draftArgs = entry.args.join(" ");
    draftEnv = formatEnvLines(entry.env);
    error = null;
    notice = null;
  }

  function resetDraft() {
    editingName = null;
    draftName = "";
    draftCommand = "";
    draftArgs = "";
    draftEnv = "";
  }

  function handleUpsert(event: SubmitEvent) {
    event.preventDefault();
    const name = draftName.trim();
    const command = draftCommand.trim();
    if (!name) {
      error = "MCP server name is required.";
      return;
    }
    if (!command) {
      error = "MCP server command is required.";
      return;
    }
    const nextEntry: McpServerEntry = {
      name,
      command,
      args: draftArgs.trim() ? draftArgs.trim().split(/\s+/) : [],
      env: parseEnvLines(draftEnv),
    };
    const duplicate = servers.some(
      (s) => s.name === name && s.name !== editingName,
    );
    if (duplicate) {
      error = `An MCP server named "${name}" already exists.`;
      return;
    }
    error = null;
    notice = null;
    if (editingName) {
      servers = servers.map((s) => (s.name === editingName ? nextEntry : s));
    } else {
      servers = [...servers, nextEntry].sort((a, b) => a.name.localeCompare(b.name));
    }
    resetDraft();
  }

  function removeServer(name: string) {
    servers = servers.filter((s) => s.name !== name);
    if (editingName === name) resetDraft();
  }

  async function handleSave() {
    if (!repoPath || saving) return;
    saving = true;
    error = null;
    notice = null;
    try {
      const saved = await saveMcpServers(repoPath, servers);
      servers = saved.servers;
      configPath = saved.path;
      notifyMcpServersChanged();
      notice = `Saved ${saved.servers.length} server(s) to .mcp.json.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-3" data-testid="mcp-servers-editor">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <Plug size={12} class="text-accent" />
        <span>Third-party MCP servers (<code class="font-mono">.mcp.json</code>)</span>
      </h4>
      <p class="text-micro text-textMuted">
        Manage repository MCP servers in
        {#if repoPath}<span class="font-mono">{displayName(repoPath)}/.mcp.json</span>{:else}the open repository's <code class="font-mono">.mcp.json</code>{/if}
        or import discovered servers from Cursor, Claude Code, or Codex.
      </p>
    </div>
    <div class="flex items-center gap-1.5">
      {#if onOpenImporter}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={!repoPath}
          onclick={onOpenImporter}
          data-testid="mcp-open-importer-btn"
        >
          <Download size={11} />
          <span>Discover &amp; Import…</span>
        </button>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || !repoPath}
        onclick={() => repoPath && void load(repoPath)}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Reload</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={saving || !repoPath}
        onclick={() => void handleSave()}
        data-testid="mcp-servers-save-btn"
      >
        <Save size={11} />
        <span>{saving ? "Saving…" : "Save .mcp.json"}</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if !repoPath}
    <p class="text-micro text-textMuted">Open a repository to edit its <code class="font-mono">.mcp.json</code> servers.</p>
  {:else}
    {#if configPath}
      <div class="text-micro text-textMuted font-mono truncate">{configPath}</div>
    {/if}

    {#if servers.length > 0}
      <ul class="flex flex-col gap-1.5" data-testid="mcp-servers-list">
        {#each servers as server (server.name)}
          <li
            class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
            data-testid="mcp-server-row"
          >
            <div class="min-w-0">
              <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                <span>{server.name}</span>
                {#if Object.keys(server.env).length > 0}
                  <span class="gp-chip" data-tone="neutral">
                    {Object.keys(server.env).length} env
                  </span>
                {/if}
              </div>
              <div class="text-micro font-mono text-textMuted truncate">
                {server.command} {server.args.join(" ")}
              </div>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label={`Edit ${server.name}`}
                onclick={() => startEdit(server)}
              >
                <Pencil size={12} />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                data-tone="danger"
                aria-label={`Remove ${server.name}`}
                onclick={() => removeServer(server.name)}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="text-micro text-textMuted">No third-party MCP servers configured in <code class="font-mono">.mcp.json</code>.</p>
    {/if}

    <form class="flex flex-col gap-2 pt-1" onsubmit={handleUpsert}>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <input
          type="text"
          class="gp-field"
          placeholder="Server name (e.g. filesystem)"
          bind:value={draftName}
          aria-label="MCP server name"
          data-testid="mcp-server-name-input"
        />
        <input
          type="text"
          class="gp-field"
          placeholder="Command (e.g. npx)"
          bind:value={draftCommand}
          aria-label="MCP server command"
          data-testid="mcp-server-command-input"
        />
      </div>
      <input
        type="text"
        class="gp-field"
        placeholder="Arguments (space-separated, e.g. -y @modelcontextprotocol/server-filesystem .)"
        bind:value={draftArgs}
        aria-label="MCP server arguments"
        data-testid="mcp-server-args-input"
      />
      <textarea
        class="gp-field-multi font-mono text-micro min-h-14 resize-y"
        placeholder="Optional env vars (KEY=VALUE, one per line)"
        bind:value={draftEnv}
        aria-label="MCP server environment variables"
      ></textarea>
      <div class="flex items-center gap-2">
        <button type="submit" class="gp-btn" data-size="sm" data-testid="mcp-server-add-btn">
          <Plus size={11} />
          <span>{editingName ? `Update ${editingName}` : "Add server"}</span>
        </button>
        {#if editingName}
          <button type="button" class="gp-btn" data-size="sm" onclick={resetDraft}>
            Cancel
          </button>
        {/if}
      </div>
    </form>
  {/if}
</div>
