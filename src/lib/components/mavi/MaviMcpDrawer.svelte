<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The MCP servers of the thread in use, beside its conversation: what its
   * agent reported, and what the repository declares. Reconnecting a server
   * and reloading plugins start programs, so both are off until turned on in
   * Settings; the host checks that too.
   */
  import CircleAlert from "@lucide/svelte/icons/circle-alert";
  import KeyRound from "@lucide/svelte/icons/key-round";
  import PanelRightClose from "@lucide/svelte/icons/panel-right-close";
  import Plug from "@lucide/svelte/icons/plug";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { ThreadRecord } from "../../mavi/threads";
  import type { MaviMcpAction, MaviMcpContext, MaviMcpServer, ThreadState } from "../../mavi/types";

  let {
    thread,
    record,
    sessionId,
    running,
    initialContext = null,
    onClose,
    onOpenShell,
    onRestart,
    restartBlocked = null,
  }: {
    thread: ThreadState;
    record: ThreadRecord;
    sessionId: string | null;
    running: boolean;
    /** Context for tests, in place of the host's. */
    initialContext?: MaviMcpContext | null;
    onClose: () => void;
    onOpenShell?: () => void;
    /** Ends the agent and resumes its conversation; says why when it could not. */
    onRestart?: () => Promise<{ ok: true } | { ok: false; reason: string }>;
    /** Why the agent cannot be restarted now. */
    restartBlocked?: string | null;
  } = $props();

  let isRemote = $derived(record.target.kind === "ssh");
  let localRoot = $derived(record.target.kind === "local" ? record.target.root : null);

  // Justified: only the first value is wanted; the drawer reads the context itself when it opens.
  // svelte-ignore state_referenced_locally
  let context = $state<MaviMcpContext | null>(initialContext);
  let contextLoading = $state(false);
  let contextError = $state<string | null>(null);

  let reloadingPlugins = $state(false);
  let reconnectingServer = $state<string | null>(null);
  let togglingImportedServer = $state<string | null>(null);
  let restarting = $state(false);
  let actionError = $state<string | null>(null);
  let actionNote = $state<string | null>(null);
  let requiresRestart = $state(false);

  let actionsAllowed = $derived(context?.actionsAllowed === true);
  let importedServers = $derived(context?.importedServers ?? []);
  let canAct = $derived(actionsAllowed && running && !!sessionId && !restarting);

  $effect(() => {
    const root = localRoot;
    if (initialContext) return;
    let cancelled = false;
    contextLoading = true;
    contextError = null;
    void maviClient
      .mcpContext(root)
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

  function sourceLabelOf(server: MaviMcpServer): string | null {
    if (server.source) return server.source;
    if (context?.workspaceServers.some((ws) => ws.name === server.name)) return "workspace";
    return null;
  }

  /** One the agent reported as running or failed; the host refuses the others. */
  function canReconnect(server: MaviMcpServer): boolean {
    return ["connected", "failed", "needs-auth"].includes(server.status);
  }

  async function act(action: MaviMcpAction, serverName?: string): Promise<boolean> {
    actionError = null;
    actionNote = null;
    requiresRestart = false;
    try {
      const res = await maviStore.mcpAction(record.key, action, serverName);
      if (res.ok) {
        actionNote = res.message;
        requiresRestart = res.requiresRestart;
        return true;
      } else {
        requiresRestart = res.requiresRestart;
        actionError = res.message;
        return false;
      }
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
      return false;
    }
  }

  async function handleReloadPlugins() {
    if (!canAct || reloadingPlugins) return;
    reloadingPlugins = true;
    await act("reload_plugins");
    reloadingPlugins = false;
  }

  async function handleReconnect(serverName: string) {
    if (!canAct || reconnectingServer !== null) return;
    reconnectingServer = serverName;
    await act("reconnect", serverName);
    reconnectingServer = null;
  }

  async function handleToggleImported(serverName: string, nextEnabled: boolean) {
    if (!canAct || togglingImportedServer !== null) return;
    togglingImportedServer = serverName;
    const ok = await act(nextEnabled ? "enable_imported" : "disable_imported", serverName);
    if (ok && context?.importedServers) {
      context = {
        ...context,
        importedServers: context.importedServers.map((entry) =>
          entry.name === serverName ? { ...entry, enabled: nextEnabled } : entry,
        ),
      };
    }
    togglingImportedServer = null;
  }

  async function handleRestart() {
    if (!onRestart || restarting || restartBlocked) return;
    restarting = true;
    try {
      const result = await onRestart();
      requiresRestart = !result.ok;
      actionError = result.ok ? null : result.reason;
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
      disabled={!canAct || reloadingPlugins}
      title={!actionsAllowed
        ? "Off. Turn it on in Settings → Agents."
        : running
          ? "Load this thread's plugins from disk again"
          : "Resume this thread to reload its plugins"}
      data-testid="mavi-mcp-reload-plugins"
      onclick={() => void handleReloadPlugins()}
    >
      <RefreshCw size={11} class={reloadingPlugins ? "animate-spin" : ""} aria-hidden="true" />
      <span>Reload plugins</span>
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
        <span>Remote SSH thread: only what its agent reported is shown.</span>
      </div>
    {/if}

    {#if context && !actionsAllowed}
      <p class="text-micro text-textMuted" data-testid="mavi-mcp-actions-off">
        Reconnecting a server and reloading plugins start their programs, so both are off. Turn them on in
        <strong>Settings → Agents → Reconnect MCP servers from Manvi</strong>.
      </p>
    {/if}

    {#if actionNote}
      <div class="gp-notice text-meta" data-tone="info" role="status" data-testid="mavi-mcp-action-note">
        <div class="min-w-0 flex-1 flex flex-col gap-2">
          <span class="break-words">{actionNote}</span>
          {#if requiresRestart && onRestart && !actionError}
            <div>
              <button
                type="button"
                class="gp-btn"
                data-variant="secondary"
                data-size="sm"
                disabled={restarting || !!restartBlocked}
                title={restartBlocked ?? "Ends this thread's agent and resumes its conversation"}
                data-testid="mavi-mcp-restart"
                onclick={() => void handleRestart()}
              >
                <RotateCcw size={11} class={restarting ? "animate-spin" : ""} aria-hidden="true" />
                <span>{restarting ? "Restarting…" : "Restart the agent"}</span>
              </button>
            </div>
          {/if}
        </div>
      </div>
    {/if}

    {#if actionError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="mavi-mcp-action-error">
        <CircleAlert size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
        <div class="min-w-0 flex-1 flex flex-col gap-2">
          <span class="break-words">{actionError}</span>
          {#if requiresRestart && onRestart}
            <div>
              <button
                type="button"
                class="gp-btn"
                data-variant="secondary"
                data-size="sm"
                disabled={restarting || !!restartBlocked}
                title={restartBlocked ?? "Ends this thread's agent and resumes its conversation"}
                data-testid="mavi-mcp-restart"
                onclick={() => void handleRestart()}
              >
                <RotateCcw size={11} class={restarting ? "animate-spin" : ""} aria-hidden="true" />
                <span>{restarting ? "Restarting…" : "Restart the agent"}</span>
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
                  disabled={!canAct || !canReconnect(server) || reconnectingServer !== null}
                  data-testid={`mavi-mcp-reconnect-${server.name}`}
                  onclick={() => void handleReconnect(server.name)}
                >
                  <RefreshCw size={11} class={reconnectingServer === server.name ? "animate-spin" : ""} aria-hidden="true" />
                  <span>{reconnectingServer === server.name ? "Reconnecting…" : "Reconnect"}</span>
                </button>
                {#if needsAuth && onOpenShell}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="secondary"
                    data-size="sm"
                    data-testid={`mavi-mcp-auth-${server.name}`}
                    onclick={onOpenShell}
                  >
                    <KeyRound size={11} aria-hidden="true" />
                    <span>Sign in from a shell</span>
                  </button>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    {#if !isRemote}
      <section class="flex flex-col gap-2" aria-label="Servers this repository declares">
        <h3 class="gp-label">Declared by this repository</h3>
        {#if contextLoading}
          <p class="text-micro text-textMuted">Reading its MCP configuration…</p>
        {:else if contextError}
          <p class="text-micro text-danger" role="alert">{contextError}</p>
        {:else if context && context.workspaceServers.length > 0}
          <p class="text-micro text-textMuted">
            Only listed. Whether one may run is decided by the agent, not here.
          </p>
          <ul class="flex flex-col gap-1.5">
            {#each context.workspaceServers as ws (ws.name)}
              <li class="gp-card px-2.5 py-2 flex items-center gap-2 min-w-0" data-testid={`mavi-mcp-declared-${ws.name}`}>
                <div class="min-w-0 flex-1">
                  <div class="text-xs font-mono text-textPrimary truncate">{ws.name}</div>
                  {#if ws.transport}
                    <div class="text-micro text-textMuted">{ws.configFile} · {ws.transport}</div>
                  {/if}
                </div>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="text-micro text-textMuted">None in <code>.mcp.json</code> or <code>mcp.json</code>.</p>
        {/if}
      </section>
    {/if}

    {#if !isRemote && importedServers.length > 0}
      <section class="flex flex-col gap-2" aria-label="Imported MCP servers" data-testid="mavi-mcp-imported-section">
        <div class="flex items-center justify-between gap-2">
          <h3 class="gp-label">Imported from other tools</h3>
          <span class="gp-chip" data-kind="count" data-tone="neutral">{importedServers.length}</span>
        </div>
        <p class="text-micro text-textMuted">
          Off by default. Enable a server here to pass it to local Claude Code sessions on the next start or restart.
        </p>
        <ul class="flex flex-col gap-1.5">
          {#each importedServers as srv (srv.name)}
            <li class="gp-card px-2.5 py-2 flex flex-col gap-1.5 min-w-0" data-testid={`mavi-mcp-imported-${srv.name}`}>
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-xs font-mono font-medium text-textPrimary truncate min-w-0 flex-1">{srv.name}</span>
                <span class="gp-chip shrink-0" data-kind="label" data-tone="neutral">{srv.source}</span>
                <span class="gp-chip shrink-0" data-tone={srv.enabled ? "ok" : "neutral"}>
                  {srv.enabled ? "Enabled" : "Disabled"}
                </span>
              </div>
              <div class="text-micro text-textMuted font-mono truncate">
                {srv.command}{srv.args.length > 0 ? ` ${srv.args.join(" ")}` : ""}
              </div>
              <div class="flex items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant={srv.enabled ? "ghost" : "secondary"}
                  data-size="sm"
                  disabled={!canAct || togglingImportedServer !== null}
                  title={!actionsAllowed
                    ? "Off. Turn it on in Settings → Agents."
                    : running
                      ? srv.enabled
                        ? "Stop passing this imported server to future local sessions"
                        : "Pass this imported server to local Claude Code sessions"
                      : "Resume this thread to change imported MCP servers"}
                  data-testid={`mavi-mcp-toggle-imported-${srv.name}`}
                  onclick={() => void handleToggleImported(srv.name, !srv.enabled)}
                >
                  <span>
                    {togglingImportedServer === srv.name
                      ? "Saving…"
                      : srv.enabled
                        ? "Disable"
                        : "Enable"}
                  </span>
                </button>
              </div>
            </li>
          {/each}
        </ul>
      </section>
    {/if}

    {#if onOpenShell && !isRemote}
      <div class="pt-1">
        <button
          type="button"
          class="gp-btn w-full justify-center"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-mcp-open-terminal"
          onclick={onOpenShell}
        >
          <SquareTerminal size={12} aria-hidden="true" />
          <span>Open a shell in this thread's worktree</span>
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
