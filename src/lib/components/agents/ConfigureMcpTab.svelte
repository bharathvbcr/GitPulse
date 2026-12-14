<script lang="ts">
  /**
   * Unified MCP Server manager combining:
   * - Waylode's own MCP server connection status (AgentConnectPanel)
   * - DevMap repository integration status (AgentIntegrationPanel)
   * - Unified CRUD table for MCP servers across Repository .mcp.json, Claude Code,
   *   Cursor, Codex, and Antigravity.
   *
   * Every write previews a plan separating repository (.mcp.json) changes from
   * home-directory host config changes before confirming via askConfirm.
   */
  import {
    AlertTriangle,
    Check,
    Lock,
    Pencil,
    Plus,
    Power,
    RefreshCw,
    Search,
    Server,
    ShieldCheck,
    Trash2,
    X,
  } from "@lucide/svelte";
  import {
    applyMcpMutation,
    getMcpInventory,
    previewMcpMutation,
    type ManagedMcpServer,
    type McpHost,
    type McpInventory,
    type McpServerMutation,
    type McpWritePlan,
  } from "../../agents/configureClient";
  import { askConfirm } from "../../stores/modalStore";
  import { repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import AgentConnectPanel from "../AgentConnectPanel.svelte";
  import AgentIntegrationPanel from "../AgentIntegrationPanel.svelte";
  import Skeleton from "../Skeleton.svelte";

  let { repoPath = "" }: { repoPath?: string } = $props();

  const HOST_OPTIONS: { id: McpHost; label: string; target: string }[] = [
    { id: "repo", label: "Repository", target: ".mcp.json" },
    { id: "claude", label: "Claude Code", target: "~/.claude.json" },
    { id: "cursor", label: "Cursor", target: "~/.cursor/mcp.json" },
    { id: "codex", label: "Codex", target: "~/.codex/config.toml" },
    { id: "antigravity", label: "Antigravity", target: "~/.gemini/config/mcp_config.json" },
  ];

  let inventory = $state<McpInventory | null>(null);
  let loading = $state(false);
  let applying = $state(false);
  let trusting = $state(false);
  let error = $state<string | null>(null);

  let hostFilter = $state<"all" | McpHost>("all");
  let searchQuery = $state("");

  // Add / Edit drawer state
  let formOpen = $state(false);
  let editingPreviousName = $state<string | null>(null);
  let formHost = $state<McpHost>("claude");
  let formName = $state("");
  let formCommand = $state("");
  let formArgsText = $state("");
  let formEnvText = $state("");
  let formEnabled = $state(true);

  // Pending preview plan state
  let pendingMutation = $state<McpServerMutation | null>(null);
  let pendingPlan = $state<McpWritePlan | null>(null);

  const filteredServers = $derived.by(() => {
    const list = inventory?.servers ?? [];
    const q = searchQuery.trim().toLowerCase();
    return list.filter((s) => {
      if (hostFilter !== "all" && s.host !== hostFilter) return false;
      if (!q) return true;
      return (
        s.name.toLowerCase().includes(q) ||
        s.command.toLowerCase().includes(q) ||
        s.config_path.toLowerCase().includes(q)
      );
    });
  });

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function hostLabel(host: McpHost): string {
    return HOST_OPTIONS.find((h) => h.id === host)?.label ?? host;
  }

  async function refresh(path: string) {
    loading = true;
    error = null;
    try {
      inventory = await getMcpInventory(path || null);
    } catch (cause) {
      error = failure("read", "MCP server configurations", cause);
    } finally {
      loading = false;
    }
  }

  async function grantTrust() {
    if (!repoPath || trusting) return;
    trusting = true;
    try {
      const granted = await repoStore.trustRepo(repoPath);
      if (granted) {
        await refresh(repoPath);
      }
    } catch (cause) {
      error = failure("trust", "this repository", cause);
    } finally {
      trusting = false;
    }
  }

  function openAddForm() {
    editingPreviousName = null;
    formHost = repoPath && inventory?.repo_trusted ? "repo" : "claude";
    formName = "";
    formCommand = "";
    formArgsText = "";
    formEnvText = "";
    formEnabled = true;
    formOpen = true;
    pendingPlan = null;
    pendingMutation = null;
  }

  function openEditForm(server: ManagedMcpServer) {
    editingPreviousName = server.name;
    formHost = server.host;
    formName = server.name;
    formCommand = server.command;
    formArgsText = server.args.join(" ");
    formEnvText = Object.entries(server.env)
      .map(([k, v]) => `${k}=${v}`)
      .join("\n");
    formEnabled = server.enabled;
    formOpen = true;
    pendingPlan = null;
    pendingMutation = null;
  }

  function parseEnvLines(raw: string): Record<string, string> {
    const out: Record<string, string> = {};
    for (const line of raw.split("\n")) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) continue;
      const idx = trimmed.indexOf("=");
      if (idx <= 0) continue;
      const k = trimmed.slice(0, idx).trim();
      const v = trimmed.slice(idx + 1).trim();
      if (k) out[k] = v;
    }
    return out;
  }

  async function requestPreview(mutation: McpServerMutation) {
    error = null;
    try {
      const plan = await previewMcpMutation(repoPath || null, mutation);
      pendingMutation = mutation;
      pendingPlan = plan;
    } catch (cause) {
      error = failure("preview", "MCP configuration change", cause);
    }
  }

  async function submitFormPreview() {
    const args = formArgsText
      .split(/\s+/)
      .map((s) => s.trim())
      .filter(Boolean);
    const env = parseEnvLines(formEnvText);
    await requestPreview({
      kind: "upsert",
      host: formHost,
      name: formName.trim(),
      command: formCommand.trim(),
      args,
      env,
      enabled: formEnabled,
      previous_name: editingPreviousName,
    });
  }

  async function confirmAndApplyPlan() {
    if (!pendingMutation || !pendingPlan || applying) return;
    if (pendingPlan.requires_trust && !pendingPlan.repo_trusted) {
      error = "Grant repository trust before writing .mcp.json in this repository.";
      return;
    }

    const lines: string[] = [];
    if (pendingPlan.repo_changes.length > 0) {
      lines.push("Repository changes:");
      for (const ch of pendingPlan.repo_changes) {
        lines.push(`• [${ch.action}] ${ch.path}`);
      }
    }
    if (pendingPlan.home_changes.length > 0) {
      if (lines.length > 0) lines.push("");
      lines.push("Home-directory changes (outside this repository):");
      for (const ch of pendingPlan.home_changes) {
        lines.push(`• [${ch.action}] ${ch.path}`);
      }
    }

    const ok = await askConfirm({
      title: "Apply MCP configuration change?",
      message: lines.join("\n"),
      confirmLabel: "Apply change",
    });
    if (!ok) return;

    applying = true;
    error = null;
    try {
      inventory = await applyMcpMutation(repoPath || null, pendingMutation);
      pendingMutation = null;
      pendingPlan = null;
      formOpen = false;
      toastStore.success("Updated MCP server configuration");
    } catch (cause) {
      error = failure("apply", "MCP configuration change", cause);
    } finally {
      applying = false;
    }
  }

  $effect(() => {
    const path = repoPath;
    void refresh(path);
  });
</script>

<div class="flex flex-col gap-4 p-4" data-testid="agents-configure-mcp">
  {#if repoPath && inventory && !inventory.repo_trusted}
    <div
      class="gp-notice flex flex-wrap items-center justify-between gap-3"
      data-tone="warn"
      data-testid="mcp-untrusted-banner"
      role="status"
    >
      <div class="flex items-start gap-2 min-w-0">
        <Lock size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
        <div class="text-micro leading-snug">
          <strong class="font-medium text-textPrimary">Repository <span class="font-mono">.mcp.json</span> is read-only.</strong>
          Grant repository trust before writing repository MCP settings or running host integration.
        </div>
      </div>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1.5 shrink-0"
        data-size="sm"
        disabled={trusting}
        onclick={() => void grantTrust()}
      >
        <ShieldCheck size={12} aria-hidden="true" />
        <span>{trusting ? "Trusting…" : "Trust repository"}</span>
      </button>
    </div>
  {/if}

  {#if error}
    <div class="gp-notice flex items-center gap-2" data-tone="danger" role="alert">
      <AlertTriangle size={13} class="shrink-0" aria-hidden="true" />
      <span>{error}</span>
    </div>
  {/if}

  <!-- Waylode & DevMap Integration Status -->
  <div class="grid grid-cols-1 lg:grid-cols-2 gap-4 items-start">
    <section class="gp-card p-4">
      <AgentConnectPanel active={true} />
    </section>
    <section class="gp-card p-4">
      {#if repoPath && inventory?.repo_trusted}
        <AgentIntegrationPanel {repoPath} />
      {:else}
        <div class="space-y-1.5">
          <h4 class="text-textPrimary text-meta font-medium">DevMap host integration</h4>
          <p class="text-textMuted text-micro leading-snug">
            {repoPath
              ? "Grant repository trust above to preview or apply DevMap repository guides and host MCP registration."
              : "Select a repository to check DevMap host integration status."}
          </p>
        </div>
      {/if}
    </section>
  </div>

  <!-- Unified MCP Servers Table -->
  <section class="gp-card p-4 flex flex-col gap-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h3 class="text-meta font-medium text-textPrimary flex items-center gap-1.5">
          <Server size={14} class="text-accent" aria-hidden="true" />
          <span>Configured MCP servers</span>
        </h3>
        <p class="text-micro text-textMuted">
          Unified view across repository <span class="font-mono">.mcp.json</span>, Claude Code, Cursor, Codex, and Antigravity. Every write is previewed before applying.
        </p>
      </div>
      <div class="flex items-center gap-2">
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1"
          data-size="sm"
          disabled={loading}
          onclick={() => void refresh(repoPath)}
        >
          <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1"
          data-variant="primary"
          data-size="sm"
          data-testid="mcp-add-server-btn"
          onclick={openAddForm}
        >
          <Plus size={12} aria-hidden="true" />
          <span>Add server</span>
        </button>
      </div>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <div class="relative min-w-56 flex-1 max-w-72">
        <Search size={12} class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted" />
        <input
          type="text"
          class="gp-field w-full pl-7 text-micro"
          placeholder="Filter servers by name or command…"
          bind:value={searchQuery}
        />
      </div>
      <div class="gp-segmented" role="group" aria-label="Filter MCP servers by host">
        <button
          type="button"
          class="gp-seg-btn"
          data-active={hostFilter === "all"}
          onclick={() => (hostFilter = "all")}
        >
          All
        </button>
        {#each HOST_OPTIONS as opt (opt.id)}
          <button
            type="button"
            class="gp-seg-btn"
            data-active={hostFilter === opt.id}
            onclick={() => (hostFilter = opt.id)}
          >
            {opt.label}
          </button>
        {/each}
      </div>
    </div>

    <!-- Add / Edit Form -->
    {#if formOpen}
      <div class="rounded-xl border border-border bg-background/70 p-3.5 flex flex-col gap-3" data-testid="mcp-server-form">
        <div class="flex items-center justify-between">
          <h4 class="text-meta font-medium text-textPrimary">
            {editingPreviousName ? `Edit MCP server "${editingPreviousName}"` : "Add MCP server"}
          </h4>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close server form"
            onclick={() => {
              formOpen = false;
              pendingPlan = null;
              pendingMutation = null;
            }}
          >
            <X size={13} />
          </button>
        </div>

        <div class="flex flex-wrap gap-1.5" role="group" aria-label="Target host">
          {#each HOST_OPTIONS as opt (opt.id)}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant={formHost === opt.id ? "primary" : "ghost"}
              disabled={opt.id === "repo" && (!repoPath || !(inventory?.repo_trusted ?? false))}
              onclick={() => (formHost = opt.id)}
            >
              {opt.label} <span class="font-mono opacity-75">({opt.target})</span>
            </button>
          {/each}
        </div>

        <div class="grid grid-cols-1 md:grid-cols-2 gap-2.5">
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            <span>Server name</span>
            <input
              type="text"
              class="gp-field font-mono text-micro"
              placeholder="context7"
              bind:value={formName}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            <span>Command</span>
            <input
              type="text"
              class="gp-field font-mono text-micro"
              placeholder="npx"
              bind:value={formCommand}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted md:col-span-2">
            <span>Arguments (space-separated)</span>
            <input
              type="text"
              class="gp-field font-mono text-micro"
              placeholder="-y @upstash/context7-mcp"
              bind:value={formArgsText}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted md:col-span-2">
            <span>Environment variables (optional, KEY=VALUE per line)</span>
            <textarea
              class="gp-field-multi font-mono text-micro min-h-16"
              placeholder="API_MODE=local"
              bind:value={formEnvText}
            ></textarea>
          </label>
        </div>

        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={() => {
              formOpen = false;
              pendingPlan = null;
              pendingMutation = null;
            }}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="mcp-preview-write-btn"
            disabled={!formName.trim() || !formCommand.trim()}
            onclick={() => void submitFormPreview()}
          >
            Preview write plan
          </button>
        </div>
      </div>
    {/if}

    <!-- Separated Repository vs Home-Directory Write Preview -->
    {#if pendingPlan && pendingMutation}
      <div
        class="rounded-xl border border-accent/35 bg-accent/5 p-3.5 flex flex-col gap-3"
        data-testid="mcp-write-plan-preview"
      >
        <div class="flex items-center justify-between gap-2">
          <h4 class="text-meta font-medium text-textPrimary">Review planned configuration write</h4>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Dismiss preview"
            onclick={() => {
              pendingPlan = null;
              pendingMutation = null;
            }}
          >
            <X size={13} />
          </button>
        </div>

        {#if pendingPlan.repo_changes.length > 0}
          <div class="flex flex-col gap-1.5" data-testid="mcp-plan-repo-changes">
            <div class="flex items-center gap-2">
              <span class="gp-chip" data-size="inline" data-tone="accent">Repository write</span>
              <span class="text-micro text-textMuted">Tracked inside this repository</span>
            </div>
            {#each pendingPlan.repo_changes as ch (ch.path)}
              <div class="rounded-lg border border-border bg-background/80 p-2.5 text-micro">
                <div class="font-mono text-textPrimary break-all">{ch.path} ({ch.action})</div>
                {#if ch.after_snippet}
                  <pre class="mt-1.5 overflow-x-auto font-mono text-ok whitespace-pre-wrap">{ch.after_snippet}</pre>
                {:else if ch.before_snippet}
                  <pre class="mt-1.5 overflow-x-auto font-mono text-danger whitespace-pre-wrap">{ch.before_snippet}</pre>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        {#if pendingPlan.home_changes.length > 0}
          <div class="flex flex-col gap-1.5" data-testid="mcp-plan-home-changes">
            <div class="flex items-center gap-2">
              <span class="gp-chip" data-size="inline" data-tone="warn">Home-directory write</span>
              <span class="text-micro text-textMuted">Outside this repository — affects this host globally</span>
            </div>
            {#each pendingPlan.home_changes as ch (ch.path)}
              <div class="rounded-lg border border-border bg-background/80 p-2.5 text-micro">
                <div class="font-mono text-textPrimary break-all">{ch.path} ({ch.action})</div>
                {#if ch.after_snippet}
                  <pre class="mt-1.5 overflow-x-auto font-mono text-ok whitespace-pre-wrap">{ch.after_snippet}</pre>
                {:else if ch.before_snippet}
                  <pre class="mt-1.5 overflow-x-auto font-mono text-danger whitespace-pre-wrap">{ch.before_snippet}</pre>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={() => {
              pendingPlan = null;
              pendingMutation = null;
            }}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-variant="primary"
            data-size="sm"
            data-testid="mcp-apply-plan-btn"
            disabled={applying || (pendingPlan.requires_trust && !pendingPlan.repo_trusted)}
            onclick={() => void confirmAndApplyPlan()}
          >
            <Check size={11} aria-hidden="true" />
            <span>{applying ? "Applying…" : "Confirm & apply"}</span>
          </button>
        </div>
      </div>
    {/if}

    {#if loading && !inventory}
      <Skeleton variant="text" count={4} />
    {:else if filteredServers.length === 0}
      <div class="rounded-lg border border-border/35 p-4 text-center text-micro text-textMuted">
        No MCP servers found for this filter. Use <strong>Add server</strong> to register one.
      </div>
    {:else}
      <div class="overflow-x-auto">
        <table class="w-full text-left border-collapse text-micro" data-testid="mcp-servers-table">
          <thead>
            <tr class="text-textMuted">
              <th class="py-2 pr-3 font-medium">Server</th>
              <th class="py-2 pr-3 font-medium">Host &amp; scope</th>
              <th class="py-2 pr-3 font-medium">Command</th>
              <th class="py-2 pr-3 font-medium">Status</th>
              <th class="py-2 text-right font-medium">Actions</th>
            </tr>
          </thead>
          <tbody>
            {#each filteredServers as srv (srv.id)}
              <tr class="align-top odd:bg-background/40">
                <td class="py-2 pr-3 font-mono text-textPrimary font-medium whitespace-nowrap">
                  {srv.name}
                </td>
                <td class="py-2 pr-3">
                  <div class="flex flex-wrap items-center gap-1">
                    <span class="gp-chip" data-size="inline" data-tone="neutral">
                      {hostLabel(srv.host)}
                    </span>
                    <span
                      class="gp-chip"
                      data-size="inline"
                      data-tone={srv.scope === "repository" ? "accent" : "warn"}
                    >
                      {srv.scope === "repository" ? "Repository" : "Home"}
                    </span>
                  </div>
                  <div class="font-mono text-textMuted break-all mt-0.5 opacity-80">
                    {srv.config_path}
                  </div>
                </td>
                <td class="py-2 pr-3 font-mono text-textMuted break-all">
                  {srv.command}{srv.args.length > 0 ? ` ${srv.args.join(" ")}` : ""}
                </td>
                <td class="py-2 pr-3 whitespace-nowrap">
                  <span
                    class="gp-chip"
                    data-size="inline"
                    data-tone={srv.enabled ? "ok" : "neutral"}
                  >
                    {srv.enabled ? "Enabled" : "Disabled"}
                  </span>
                </td>
                <td class="py-2 text-right whitespace-nowrap">
                  <div class="inline-flex items-center gap-1">
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title={srv.enabled ? "Disable server" : "Enable server"}
                      aria-label={srv.enabled ? `Disable ${srv.name}` : `Enable ${srv.name}`}
                      disabled={srv.read_only}
                      onclick={() =>
                        void requestPreview({
                          kind: "set_enabled",
                          host: srv.host,
                          name: srv.name,
                          enabled: !srv.enabled,
                        })}
                    >
                      <Power size={12} />
                    </button>
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title="Edit server"
                      aria-label={`Edit ${srv.name}`}
                      disabled={srv.read_only}
                      onclick={() => openEditForm(srv)}
                    >
                      <Pencil size={12} />
                    </button>
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title="Remove server"
                      aria-label={`Remove ${srv.name}`}
                      disabled={srv.read_only}
                      onclick={() =>
                        void requestPreview({
                          kind: "remove",
                          host: srv.host,
                          name: srv.name,
                        })}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}

    {#if (inventory?.warnings.length ?? 0) > 0}
      <div class="gp-notice text-micro" data-tone="warn">
        {#each inventory?.warnings ?? [] as warning (warning)}
          <div>{warning}</div>
        {/each}
      </div>
    {/if}
  </section>
</div>
