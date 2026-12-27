<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Interactive MCP server status & recovery drawer beside the conversation.
   * Shows runtime `mcp_servers` from `system/init` and live `mavi_mcp_update`
   * control responses, exposes Reconnect, Reload Plugins, `--resume` restart
   * fallback, and terminal auth recovery, and surfaces `--strict-mcp-config`
   * and read-only `mcp-trust.json` workspace trust state without ever
   * auto-approving or auto-spawning untrusted `.mcp.json` commands.
   */
  import CircleAlert from "@lucide/svelte/icons/circle-alert";
  import KeyRound from "@lucide/svelte/icons/key-round";
  import PanelRightClose from "@lucide/svelte/icons/panel-right-close";
  import Plug from "@lucide/svelte/icons/plug";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { ThreadRecord } from "../../mavi/threads";
  import type { MaviMcpContext, MaviMcpServerInfo, ThreadState } from "../../mavi/types";

  let {
    thread,
    record,
    sessionId,
    running,
    initialContext = null,
    onClose,
    onOpenAuthTerminal,
    onRestartResume,
  }: {
    thread: ThreadState;
    record: ThreadRecord;
    sessionId: string | null;
    running: boolean;
    /** Preloaded context for deterministic tests; skipped when null. */
    initialContext?: MaviMcpContext | null;
    onClose: () => void;
    onOpenAuthTerminal?: () => void;
    onRestartResume?: () => Promise<void>;
  } = $props();

  let isRemote = $derived(record.target.kind === "ssh");
  let localRoot = $derived(record.target.kind === "local" ? record.target.root : null);

  // svelte-ignore state_referenced_locally
  let context = $state<MaviMcpContext | null>(initialContext);
  let contextLoading = $state(false);
  let contextError = $state<string | null>(null);

  let reloadingPlugins = $state(false);
  let reconnectingServer = $state<string | null>(null);
  let restarting = $state(false);
  let actionError = $state<string | null>(null);
  let requiresRestart = $state(false);

  $effect(() => {
    const sid = sessionId;
    const root = localRoot;
    const remote = isRemote;
    if (initialContext) {
      context = initialContext;
      return;
    }
    if (remote || !root) {
      context = null;
      contextError = null;
      contextLoading = false;
      return;
    }
    let cancelled = false;
    contextLoading = true;
    contextError = null;
    void maviClient
      .mcpContext(sid, root)
      .then((res) => {
        if (!cancelled) context = res;
      })
      .catch((err) => {
        if (!cancelled) contextError = err instanceof Error ? err.message : String(err);
      })
      .finally(() => {
        if (!cancelled) contextLoading = false;
      });
    return () => {
      cancelled = true;
    };
  });

  function statusToneOf(status: string): "ok" | "warn" | "danger" | "neutral" {
    const lower = status.toLowerCase();
    if (lower === "connected" || lower === "ready" || lower === "ok") return "ok";
    if (lower === "needs-auth" || lower === "needs_auth" || lower === "pending" || lower === "connecting") return "warn";
    if (lower === "failed" || lower === "error" || lower === "disconnected") return "danger";
    return "neutral";
  }

  function statusLabelOf(status: string): string {
    const lower = status.toLowerCase();
    if (lower === "needs-auth" || lower === "needs_auth") return "Needs auth";
    if (!status) return "Unknown";
    return status.charAt(0).toUpperCase() + status.slice(1);
  }

  function sourceLabelOf(server: MaviMcpServerInfo): string | null {
    if (server.source) return server.source;
    if (context?.workspaceServers.some((ws) => ws.name === server.name)) return "workspace";
    return null;
  }

  async function handleReloadPlugins() {
    if (!running || !sessionId || reloadingPlugins) return;
    reloadingPlugins = true;
    actionError = null;
    requiresRestart = false;
    try {
      const res = await maviStore.mcpAction(record.key, "reload_plugins");
      if (!res.ok) {
        requiresRestart = res.requiresRestart;
        actionError = res.message || "Couldn't reload plugins in the running session.";
      }
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
    } finally {
      reloadingPlugins = false;
    }
  }

  async function handleReconnect(serverName: string) {
    if (!running || !sessionId || reconnectingServer !== null) return;
    reconnectingServer = serverName;
    actionError = null;
    requiresRestart = false;
    try {
      const res = await maviStore.mcpAction(record.key, "reconnect", serverName);
      if (!res.ok) {
        requiresRestart = res.requiresRestart;
        actionError = res.message || `Couldn't reconnect ${serverName}.`;
      }
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
    } finally {
      reconnectingServer = null;
    }
  }

  async function handleRestartResume() {
    if (!onRestartResume || restarting) return;
    restarting = true;
    actionError = null;
    try {
      await onRestartResume();
      requiresRestart = false;
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
    } finally {
      restarting = false;
    }
  }
</script>

<aside class="mavi-mcp-drawer flex flex-col min-h-0 h-full" aria-label="MCP servers" data-testid="mavi-mcp-drawer">
  <header class="mavi-mcp-head flex items-center gap-2">
    <Plug size={13} class="text-textMuted shrink-0" aria-hidden="true" />
    <span class="text-xs font-medium text-textPrimary">MCP Servers</span>
    <span class="gp-chip" data-kind="count" data-tone="neutral">{thread.mcpServers.length}</span>
    <span class="ml-auto"></span>
    <button
      type="button"
      class="gp-btn shrink-0"
      data-variant="ghost"
      data-size="sm"
      disabled={!running || !sessionId || reloadingPlugins}
      title={running ? "Refresh plugins and MCP servers" : "Resume this thread to refresh plugins"}
      data-testid="mavi-mcp-reload-plugins"
      onclick={() => void handleReloadPlugins()}
    >
      <RefreshCw size={11} class={reloadingPlugins ? "animate-spin" : ""} aria-hidden="true" />
      <span>Refresh plugins</span>
    </button>
    <button
      type="button"
      class="gp-icon-btn shrink-0"
      aria-label="Hide MCP servers"
      title="Hide MCP servers"
      data-testid="mavi-mcp-close"
      onclick={onClose}
    >
      <PanelRightClose size={14} aria-hidden="true" />
    </button>
  </header>

  <div class="flex-1 min-h-0 overflow-y-auto mavi-mcp-body px-3 py-3 flex flex-col gap-3">
    {#if isRemote}
      <div class="gp-notice text-meta" data-tone="unknown" data-testid="mavi-mcp-remote-notice">
        <span>Remote SSH thread: local workspace `.mcp.json` and `mcp-trust.json` scans are skipped. Status reflects runtime session metadata only.</span>
      </div>
    {/if}

    {#if context?.strictMcpConfig}
      <div class="gp-notice text-meta" data-tone="warn" data-testid="mavi-mcp-strict-notice">
        <ShieldAlert size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
        <div class="min-w-0 flex-1">
          <div class="font-medium text-textPrimary">Strict MCP policy active (<code>--strict-mcp-config</code>)</div>
          <p class="text-micro text-textMuted mt-0.5">
            Only explicitly managed MCP servers are loaded for this session; unmanaged user or workspace servers are excluded.
          </p>
        </div>
      </div>
    {/if}

    {#if actionError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="mavi-mcp-action-error">
        <CircleAlert size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
        <div class="min-w-0 flex-1 flex flex-col gap-2">
          <span class="break-words">{actionError}</span>
          {#if requiresRestart && onRestartResume}
            <div>
              <button
                type="button"
                class="gp-btn"
                data-variant="secondary"
                data-size="sm"
                disabled={restarting}
                data-testid="mavi-mcp-restart-resume"
                onclick={() => void handleRestartResume()}
              >
                <RotateCcw size={11} class={restarting ? "animate-spin" : ""} aria-hidden="true" />
                <span>{restarting ? "Restarting…" : "Restart session (--resume)"}</span>
              </button>
            </div>
          {/if}
        </div>
      </div>
    {/if}

    <section class="flex flex-col gap-2" aria-label="Runtime MCP servers">
      <div class="flex items-center justify-between gap-2">
        <h3 class="gp-label">Session servers</h3>
        {#if thread.plugins.length > 0}
          <span class="text-micro text-textMuted">{thread.plugins.length} {thread.plugins.length === 1 ? "plugin" : "plugins"}</span>
        {/if}
      </div>

      {#if thread.mcpServers.length === 0}
        <p class="text-xs text-textMuted py-3 text-center" data-testid="mavi-mcp-empty">
          No MCP servers reported by this session.
        </p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each thread.mcpServers as server (server.name)}
            {@const tone = statusToneOf(server.status)}
            {@const source = sourceLabelOf(server)}
            {@const needsAuth = server.status.toLowerCase() === "needs-auth" || server.status.toLowerCase() === "needs_auth"}
            <li class="gp-card p-2.5 flex flex-col gap-2" data-testid={`mavi-mcp-server-${server.name}`}>
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-xs font-medium text-textPrimary truncate min-w-0 flex-1 font-mono">{server.name}</span>
                {#if source}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="neutral">{source}</span>
                {/if}
                <span class="gp-chip shrink-0" data-tone={tone} data-status={server.status}>
                  {statusLabelOf(server.status)}
                </span>
              </div>

              {#if server.error}
                <p class="text-micro text-danger break-words" role="alert" data-testid={`mavi-mcp-error-${server.name}`}>
                  {server.error}
                </p>
              {/if}

              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={!running || !sessionId || reconnectingServer !== null}
                  data-testid={`mavi-mcp-reconnect-${server.name}`}
                  onclick={() => void handleReconnect(server.name)}
                >
                  <RefreshCw size={11} class={reconnectingServer === server.name ? "animate-spin" : ""} aria-hidden="true" />
                  <span>{reconnectingServer === server.name ? "Reconnecting…" : "Reconnect"}</span>
                </button>
                {#if needsAuth && onOpenAuthTerminal}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="secondary"
                    data-size="sm"
                    data-testid={`mavi-mcp-auth-${server.name}`}
                    onclick={onOpenAuthTerminal}
                  >
                    <KeyRound size={11} aria-hidden="true" />
                    <span>Open auth in terminal</span>
                  </button>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    {#if !isRemote}
      <section class="flex flex-col gap-2" aria-label="Workspace MCP trust">
        <h3 class="gp-label">Workspace .mcp.json trust</h3>
        {#if contextLoading}
          <p class="text-micro text-textMuted">Checking workspace MCP configuration…</p>
        {:else if contextError}
          <p class="text-micro text-danger" role="alert">{contextError}</p>
        {:else if context && context.workspaceServers.length > 0}
          <p class="text-micro text-textMuted">
            Read-only status from <code>mcp-trust.json</code>. Untrusted workspace servers are never auto-approved or started here.
          </p>
          <ul class="flex flex-col gap-1.5">
            {#each context.workspaceServers as ws (ws.name)}
              <li class="gp-card px-2.5 py-2 flex items-center gap-2 min-w-0" data-testid={`mavi-mcp-trust-${ws.name}`}>
                {#if ws.authorized}
                  <ShieldCheck size={13} class="text-ok shrink-0" aria-hidden="true" />
                {:else}
                  <ShieldAlert size={13} class="text-warn shrink-0" aria-hidden="true" />
                {/if}
                <div class="min-w-0 flex-1">
                  <div class="text-xs font-mono text-textPrimary truncate">{ws.name}</div>
                  {#if ws.transport}
                    <div class="text-micro text-textMuted">{ws.configFile} · {ws.transport}</div>
                  {/if}
                </div>
                <span class="gp-chip shrink-0" data-tone={ws.authorized ? "ok" : "warn"}>
                  {ws.authorized ? "Authorized" : "Not authorized in mcp-trust.json"}
                </span>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="text-micro text-textMuted">No workspace <code>.mcp.json</code> servers detected in this repository.</p>
        {/if}
      </section>
    {/if}

    {#if onOpenAuthTerminal && !isRemote}
      <div class="pt-1">
        <button
          type="button"
          class="gp-btn w-full justify-center"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-mcp-open-terminal"
          onclick={onOpenAuthTerminal}
        >
          <SquareTerminal size={12} aria-hidden="true" />
          <span>Open shell for MCP auth / diagnostics</span>
        </button>
      </div>
    {/if}
  </div>
</aside>

<style>
  .mavi-mcp-drawer {
    background: rgb(var(--c-surface) / 0.5);
  }
  .mavi-mcp-head {
    min-height: 44px;
    padding: 6px 10px 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-mcp-body {
    padding-bottom: 16px;
  }
</style>
