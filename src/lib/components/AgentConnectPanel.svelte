<script lang="ts">
  /**
   * Connect installed coding agents (Claude Code, Antigravity, Cursor, Codex,
   * OpenCode, Grok) to Waylode's MCP server and plugins — previewed first.
   *
   * Reads a side-effect-free plan (including live login-shell PATH health),
   * renders grouped per-agent status cards with inline conflict resolution and
   * Antigravity plugin sync, and writes only after explicit user confirmation.
   */
  import { TriangleAlert, CircleCheck, Circle, Clipboard, RefreshCw, Terminal } from "@lucide/svelte";
  import { describeFailureText } from "../ui/copy/describeFailure";
  import { askConfirm } from "../stores/modalStore";
  import { hostPlatform } from "../stores/platformStore";
  import { copyText } from "../desktop/clipboard";
  import {
    loadSessionAlerts,
    saveSessionAlerts,
    sessionAlerts,
  } from "../stores/sessionAlertsStore";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import Toggle from "./Toggle.svelte";
  import {
    applyAgentConnect,
    buildSetupPrompt,
    canConnect,
    connectConfirmText,
    connectSummary,
    getAgentConnectPlan,
    pendingChangeCount,
    resolveAgentConnectConflict,
    resolveConflictConfirmText,
    type ConnectAction,
    type ConnectPlan,
    type ConnectResult,
    type HostGuardCoverage,
  } from "../tools/agentConnect";

  let {
    active = true,
    initialPlan = null,
  }: {
    active?: boolean;
    /** Optional preloaded plan for SSR/harness previews. */
    initialPlan?: ConnectPlan | null;
  } = $props();

  let plan = $state<ConnectPlan | null>(null);
  let results = $state<ConnectResult[]>([]);
  let loading = $state(false);
  let applying = $state(false);
  let resolvingAgent = $state<string | null>(null);
  let togglingAgySync = $state(false);
  let claudeMcpOnly = $state(false);
  let error = $state<string | null>(null);
  let copyNote = $state<string | null>(null);
  let exportCopied = $state(false);
  let commandsNote = $state<{ id: string; text: string } | null>(null);
  let loaded = $state(false);
  let alertsLoaded = $state(false);

  const effectivePlan = $derived(plan ?? initialPlan);
  const agySyncEnabled = $derived($sessionAlerts.settings.configure_agents);

  const AGENT_ORDER = ["claude", "antigravity", "cursor", "codex", "opencode", "grok"] as const;
  const AGENT_LABELS: Record<string, string> = {
    claude: "Claude Code",
    antigravity: "Antigravity",
    cursor: "Cursor",
    codex: "Codex",
    opencode: "OpenCode",
    grok: "Grok",
  };

  interface AgentRow {
    agent: string;
    label: string;
    primary: ConnectAction | null;
    extras: ConnectAction[];
  }

  const linkActions = $derived(
    (effectivePlan?.actions ?? []).filter((a) => a.kind === "link"),
  );

  const primaryLinkStatus = $derived.by(() => {
    const mcp = linkActions.find((a) => a.id === "link:waylode-mcp");
    const hook = linkActions.find((a) => a.id === "link:waylode-hook");
    const blocked = linkActions.filter((a) => a.state === "blocked");
    const allLinked =
      mcp?.state === "done" && (hook ? hook.state === "done" : true);
    return { mcp, hook, blocked, allLinked };
  });

  const agentRows = $derived.by((): AgentRow[] => {
    const current = effectivePlan;
    if (!current) return [];
    const byAgent = new Map<string, ConnectAction[]>();
    for (const action of current.actions) {
      if (action.kind === "link" || !action.agent) continue;
      const list = byAgent.get(action.agent) ?? [];
      list.push(action);
      byAgent.set(action.agent, list);
    }
    const keys: string[] = [];
    for (const key of AGENT_ORDER) {
      if (byAgent.has(key) || current.agents_found.includes(key)) {
        keys.push(key);
      }
    }
    for (const key of byAgent.keys()) {
      if (!keys.includes(key)) keys.push(key);
    }
    return keys.map((agent) => {
      const list = byAgent.get(agent) ?? [];
      const primary =
        list.find((a) => a.id === `register:${agent}` || a.id === `detect:${agent}`) ??
        list[0] ??
        null;
      const extras = list.filter((a) => a !== primary);
      return {
        agent,
        label: AGENT_LABELS[agent] ?? primary?.title ?? agent,
        primary,
        extras,
      };
    });
  });

  const todoCount = $derived(effectivePlan ? pendingChangeCount(effectivePlan) : 0);

  async function refresh(mcpOnly = claudeMcpOnly) {
    if (loading) return;
    loading = true;
    try {
      plan = await getAgentConnectPlan(mcpOnly);
      error = null;
    } catch (cause) {
      plan = null;
      error = describeFailureText({ verb: "check", object: "the agent connection" }, cause);
    } finally {
      loading = false;
      loaded = true;
    }
  }

  const isWindows = $derived($hostPlatform.os === "windows");
  const localBinLabel = $derived(isWindows ? "%USERPROFILE%\\.local\\bin" : "~/.local/bin");

  async function ensureAlertsLoaded() {
    if (alertsLoaded) return;
    alertsLoaded = true;
    try {
      await loadSessionAlerts();
    } catch {
      // Session alerts store records its own load error; keep panel usable.
    }
  }

  async function apply() {
    const current = effectivePlan;
    if (!current || applying || !canConnect(current)) return;
    // The app's own dialog: the native confirm answers null under WKWebView.
    const ok = await askConfirm({
      title: "Connect your agent?",
      message: connectConfirmText(current, isWindows),
      confirmLabel: "Connect",
    });
    if (!ok) return;
    applying = true;
    try {
      const outcome = await applyAgentConnect(claudeMcpOnly);
      results = outcome.results;
      plan = outcome.plan;
      error = null;
    } catch (cause) {
      error = describeFailureText({ verb: "connect", object: "your agent" }, cause);
    } finally {
      applying = false;
    }
  }

  async function fixConflict(action: ConnectAction) {
    if (!action.agent || resolvingAgent) return;
    const ok = await askConfirm({
      title: `Fix ${AGENT_LABELS[action.agent] ?? action.agent} duplicate server conflict?`,
      message: resolveConflictConfirmText(action),
      confirmLabel: "Fix conflict",
    });
    if (!ok) return;
    resolvingAgent = action.agent;
    try {
      const outcome = await resolveAgentConnectConflict(action.agent);
      results = outcome.results;
      plan = outcome.plan;
      error = null;
    } catch (cause) {
      error = describeFailureText({ verb: "resolve", object: "the duplicate server conflict" }, cause);
    } finally {
      resolvingAgent = null;
    }
  }

  async function toggleAntigravitySync(next: boolean) {
    if (togglingAgySync) return;
    togglingAgySync = true;
    try {
      const current = $sessionAlerts.settings;
      await saveSessionAlerts({
        ...current,
        configure_agents: next,
      });
      await refresh();
    } catch (cause) {
      error = describeFailureText({ verb: "update", object: "Antigravity plugin sync" }, cause);
    } finally {
      togglingAgySync = false;
    }
  }

  async function setClaudeMcpOnly(next: boolean) {
    claudeMcpOnly = next;
    await refresh(next);
  }

  async function copyExportLine() {
    const line = effectivePlan?.path_status?.export_line;
    if (!line) return;
    const ok = await copyText(line);
    if (ok) {
      exportCopied = true;
      setTimeout(() => {
        exportCopied = false;
      }, 1600);
    }
  }

  async function copyPrompt() {
    const activePlan = effectivePlan;
    if (!activePlan) return;
    copyNote = (await copyText(buildSetupPrompt(activePlan, isWindows)))
      ? "Copied. Paste it into Claude Code, Codex, Cursor, or Antigravity."
      : "Couldn't copy. Try again.";
  }

  async function copyCommands(id: string, commands: string[]) {
    commandsNote = {
      id,
      text: (await copyText(commands.join("\n"))) ? "Copied. Run it in a terminal, then Rescan." : "Couldn't copy. Try again.",
    };
  }

  function resultFor(id: string): ConnectResult | undefined {
    return results.find((r) => r.id === id);
  }

  function agentResult(agent: string, actionId?: string): ConnectResult | undefined {
    return (
      results.find((r) => r.id === `resolve-conflict:${agent}`) ??
      (actionId ? resultFor(actionId) : undefined)
    );
  }

  function guardFor(agent: string | null): HostGuardCoverage | undefined {
    if (!agent || !effectivePlan?.host_guards) return undefined;
    return effectivePlan.host_guards.find((g) => g.agent === agent);
  }

  /** Guard coverage for hosts that have no agent row of their own. */
  function unlistedHostGuards(current: ConnectPlan, rows: AgentRow[]): HostGuardCoverage[] {
    const listed = new Set(rows.map((row) => row.agent));
    return (current.host_guards ?? []).filter((g) => !listed.has(g.agent));
  }

  function guardBadgeClass(guard: HostGuardCoverage): string {
    return guard.gated
      ? "shrink-0 rounded border border-ok/35 bg-ok/10 px-1.5 py-0.5 font-mono text-micro text-ok"
      : "shrink-0 rounded border border-warn/35 bg-warn/10 px-1.5 py-0.5 font-mono text-micro text-warn";
  }

  $effect(() => {
    if (active && !loaded && !initialPlan) {
      void refresh();
      void ensureAlertsLoaded();
    }
  });
</script>

<div class="rounded-xl border border-border bg-surface/70 overflow-hidden" data-testid="agent-connect">
  <!-- Card Header -->
  <div class="flex items-center justify-between gap-2 bg-background/40 px-3.5 py-2.5">
    <h4 class="text-textPrimary text-body font-semibold">Connect your agent</h4>
    <button type="button" class="gp-btn inline-flex items-center gap-1" data-size="sm" disabled={loading} onclick={() => void refresh()}>
      <RefreshCw size={11} class={loading ? "animate-spin" : undefined} />
      Rescan
    </button>
  </div>

  <div class="space-y-2.5 p-3.5">
    <p class="text-textMuted text-micro leading-snug">
      Lets Claude Code, Codex, Cursor, Antigravity, and OpenCode start Waylode's MCP server.
      {#if isWindows}
        Places the bundled binaries in <span class="font-mono">%USERPROFILE%\.local\bin</span>
      {:else}
        Links the bundled binaries into <span class="font-mono">~/.local/bin</span>
      {/if}
      and registers the server with each agent's own command, plugin installer, or config. Previewed first; nothing is
      written until you confirm.
    </p>

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
    {/if}

    {#if loading && !effectivePlan}
      <Skeleton variant="text" count={4} />
    {:else if effectivePlan}
      <!-- Top Shell PATH & binaries health row -->
      {#if effectivePlan.path_status}
        {@const ps = effectivePlan.path_status}
        {@const pathNeedsAttention = !ps.local_bin_on_path || ps.cargo_bin_shadows || primaryLinkStatus.blocked.length > 0}
        <div
          class="rounded-lg border border-border bg-background/70 px-3 py-2 flex items-start justify-between gap-3"
          data-testid="connect-path-banner"
        >
          <div class="flex items-start gap-2 min-w-0">
            {#if pathNeedsAttention}
              <TriangleAlert size={14} class="text-warn mt-0.5 shrink-0" />
            {:else}
              <CircleCheck size={14} class="text-ok mt-0.5 shrink-0" />
            {/if}
            <div class="min-w-0 space-y-0.5">
              <p class="text-textPrimary text-meta font-medium">Shell PATH &amp; binaries</p>
              <p class="text-textMuted text-micro leading-snug">
                {#if !ps.local_bin_on_path}
                  <code class="font-mono text-warn">{localBinLabel}</code> is not on your {ps.shell} PATH.
                  {#if primaryLinkStatus.allLinked}
                    <code class="font-mono text-textPrimary">waylode-mcp</code> and <code class="font-mono text-textPrimary">waylode-hook</code> are linked, but Claude Code hooks need PATH.
                  {:else}
                    Add it to <code class="font-mono text-textPrimary">{ps.profile_path}</code> so Claude Code hooks can find <code class="font-mono text-textPrimary">waylode-hook</code>.
                  {/if}
                {:else if ps.cargo_bin_shadows && ps.cargo_shadow_warning}
                  {ps.cargo_shadow_warning}
                {:else}
                  <code class="font-mono text-textPrimary">{localBinLabel}</code> is on your {ps.shell} PATH.{#if primaryLinkStatus.allLinked} <code class="font-mono text-textPrimary">waylode-mcp</code> and <code class="font-mono text-textPrimary">waylode-hook</code> are linked.{/if}
                {/if}
              </p>
              {#if ps.cargo_bin_shadows && !ps.local_bin_on_path && ps.cargo_shadow_warning}
                <p class="text-warn text-micro leading-snug">{ps.cargo_shadow_warning}</p>
              {/if}
            </div>
          </div>
          {#if !ps.local_bin_on_path && ps.export_line}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              data-testid="copy-export-line"
              onclick={() => void copyExportLine()}
            >
              {exportCopied ? "Copied" : "Copy export line"}
            </button>
          {/if}
        </div>
      {/if}

      <!-- Any blocked binary links or cargo shadow commands -->
      {#each linkActions.filter((a) => a.state === "blocked" || a.commands.length > 0) as linkAction (linkAction.id)}
        <div class="rounded-lg border border-border bg-background/50 px-3 py-2 text-micro leading-snug" data-testid="connect-action">
          <div class="flex items-center gap-1.5">
            <TriangleAlert size={12} class="text-warn shrink-0" />
            <span class="text-textPrimary text-meta font-medium">{linkAction.title}</span>
          </div>
          <p class="text-textMuted mt-0.5">{linkAction.detail}</p>
          {#if linkAction.commands.length > 0}
            <div class="mt-1.5 flex items-start gap-1.5" data-testid="connect-commands">
              <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{linkAction.commands.join("\n")}</code>
              <button
                type="button"
                class="gp-btn shrink-0 inline-flex items-center gap-1"
                data-size="sm"
                onclick={() => void copyCommands(linkAction.id, linkAction.commands)}
              >
                <Clipboard size={10} />
                Copy
              </button>
            </div>
            {#if commandsNote?.id === linkAction.id}
              <p class="text-textMuted mt-0.5" role="status">{commandsNote.text}</p>
            {/if}
          {/if}
        </div>
      {/each}

      {#if !effectivePlan.available}
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-summary">{connectSummary(effectivePlan)}</p>
      {:else if agentRows.length === 0}
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-no-agents">
          No Claude Code, Codex, Cursor, Antigravity, OpenCode, or Grok CLI was found on this machine. Copy the setup prompt and give it to your agent instead.
        </p>
      {:else}
        <!-- Stacked Per-Agent Status Rows -->
        <ul class="space-y-1.5">
          {#each agentRows as row (row.agent)}
            {@const primary = row.primary}
            {@const res = agentResult(row.agent, primary?.id)}
            {@const isConflict = primary?.kind === "resolve_conflict" && primary?.state === "blocked"}
            {@const isGrok = row.agent === "grok"}
            {@const guard = guardFor(row.agent)}
            <li
              class="rounded-lg border border-border bg-background/60 px-3 py-2 text-micro leading-snug"
              data-testid="connect-agent-row"
              data-agent={row.agent}
            >
              <div class="flex items-start justify-between gap-3">
                <div class="flex items-start gap-2 min-w-0">
                  {#if isGrok}
                    <Terminal size={14} class="text-textMuted mt-0.5 shrink-0" />
                  {:else if primary?.state === "blocked" || (res && !res.ok) || (guard && !guard.gated)}
                    <TriangleAlert size={14} class="text-warn mt-0.5 shrink-0" />
                  {:else if primary?.state === "done"}
                    <CircleCheck size={14} class="text-ok mt-0.5 shrink-0" />
                  {:else}
                    <Circle size={14} class="text-textMuted mt-0.5 shrink-0" />
                  {/if}
                  <div class="min-w-0">
                    <div class="flex flex-wrap items-center gap-1.5">
                      <span class="text-meta font-medium {isGrok ? 'text-textMuted' : 'text-textPrimary'}">{row.label}</span>
                      {#if guard}
                        <span class={guardBadgeClass(guard)} data-testid="host-guard-badge" data-agent={guard.agent}>
                          {guard.badge}
                        </span>
                      {/if}
                      {#if isConflict}
                        <span class="text-micro font-medium text-warn">Duplicate server conflict</span>
                      {:else if primary?.kind === "plugin_install" && primary?.state === "todo"}
                        <span class="text-micro text-accent">Plugin-first</span>
                      {/if}
                    </div>
                    {#if primary}
                      <p class="text-textMuted mt-0.5 break-words">{primary.detail}</p>
                    {/if}
                    {#if guard}
                      <p class="text-textMuted mt-0.5 break-words" data-testid="host-guard-reason">{guard.reason}</p>
                    {/if}
                    {#if row.agent === "claude" && primary?.state === "todo"}
                      <div class="mt-1.5">
                        <Checkbox
                          label="Use MCP-only mode (bare claude mcp add instead of waylode@waylode plugin)"
                          checked={claudeMcpOnly}
                          disabled={loading || applying}
                          onchange={(next) => void setClaudeMcpOnly(next)}
                        />
                      </div>
                    {/if}
                  </div>
                </div>

                <!-- Right-aligned inline action (Fix conflict / Sync plugin toggle) -->
                <div class="flex items-center gap-2 shrink-0">
                  {#if isConflict && primary}
                    <button
                      type="button"
                      class="gp-btn text-warn"
                      data-size="sm"
                      data-testid="fix-conflict-btn"
                      disabled={resolvingAgent !== null || applying}
                      onclick={() => void fixConflict(primary)}
                    >
                      {resolvingAgent === row.agent ? "Fixing…" : "Fix conflict"}
                    </button>
                  {/if}
                  {#if row.agent === "antigravity"}
                    <div class="flex items-center gap-1.5">
                      <span class="text-micro text-textMuted">Sync plugin</span>
                      <Toggle
                        id="antigravity-sync-toggle"
                        ariaLabel="Sync Antigravity plugin"
                        checked={agySyncEnabled}
                        disabled={togglingAgySync}
                        onchange={(next) => void toggleAntigravitySync(next)}
                      />
                    </div>
                  {/if}
                </div>
              </div>

              {#if primary && primary.commands.length > 0}
                <div class="mt-1.5 pl-5 flex items-start gap-1.5" data-testid="connect-commands">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{primary.commands.join("\n")}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyCommands(primary.id, primary.commands)}
                  >
                    <Clipboard size={10} />
                    Copy
                  </button>
                </div>
                {#if commandsNote?.id === primary.id}
                  <p class="text-textMuted pl-5 mt-0.5" role="status">{commandsNote.text}</p>
                {/if}
              {/if}

              {#if res}
                <p class="pl-5 mt-1 {res.ok ? 'text-ok' : 'text-warn'}" data-testid="connect-result">{res.message}</p>
              {/if}

              {#each row.extras as extra (extra.id)}
                {@const extraRes = resultFor(extra.id)}
                <div class="mt-2 ml-5 rounded-md bg-surface/60 px-2.5 py-1.5">
                  <div class="flex items-center gap-1.5">
                    {#if extra.state === "blocked"}
                      <TriangleAlert size={11} class="text-warn shrink-0" />
                    {:else if extra.state === "done"}
                      <CircleCheck size={11} class="text-ok shrink-0" />
                    {:else}
                      <Circle size={11} class="text-textMuted shrink-0" />
                    {/if}
                    <span class="text-textPrimary font-medium">{extra.title}</span>
                  </div>
                  <p class="text-textMuted">{extra.detail}</p>
                  {#if extra.commands.length > 0}
                    <div class="mt-1 flex items-start gap-1.5">
                      <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{extra.commands.join("\n")}</code>
                      <button
                        type="button"
                        class="gp-btn shrink-0 inline-flex items-center gap-1"
                        data-size="sm"
                        onclick={() => void copyCommands(extra.id, extra.commands)}
                      >
                        <Clipboard size={10} />
                        Copy
                      </button>
                    </div>
                  {/if}
                  {#if extraRes}
                    <p class={extraRes.ok ? "text-ok" : "text-warn"} data-testid="connect-result">{extraRes.message}</p>
                  {/if}
                </div>
              {/each}
            </li>
          {/each}
          {#each unlistedHostGuards(effectivePlan, agentRows) as guard (guard.agent)}
            <li
              class="rounded-lg border border-border bg-background/60 px-3 py-2 text-micro leading-snug"
              data-testid="host-guard-row"
              data-agent={guard.agent}
            >
              <div class="flex items-start justify-between gap-3">
                <div class="flex items-start gap-2 min-w-0">
                  {#if guard.gated}
                    <CircleCheck size={14} class="text-ok mt-0.5 shrink-0" />
                  {:else}
                    <TriangleAlert size={14} class="text-warn mt-0.5 shrink-0" />
                  {/if}
                  <div class="min-w-0">
                    <span class="text-textPrimary text-meta font-medium">{guard.label}</span>
                    <p class="text-textMuted mt-0.5 break-words" data-testid="host-guard-reason">{guard.reason}</p>
                  </div>
                </div>
                <span class={guardBadgeClass(guard)} data-testid="host-guard-badge" data-agent={guard.agent}>
                  {guard.badge}
                </span>
              </div>
            </li>
          {/each}
        </ul>
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-summary">{connectSummary(effectivePlan)}</p>
      {/if}
    {/if}

    {#if copyNote}
      <p class="text-textMuted text-micro" role="status">{copyNote}</p>
    {/if}
  </div>

  <!-- Card Footer Bar -->
  <div class="flex flex-wrap items-center justify-between gap-2 bg-background/40 px-3.5 py-2.5">
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1"
      data-size="sm"
      disabled={!effectivePlan}
      onclick={() => void copyPrompt()}
    >
      <Clipboard size={11} />
      Copy setup prompt
    </button>
    <button
      type="button"
      class="gp-btn-primary"
      data-size="sm"
      disabled={applying || !effectivePlan || !canConnect(effectivePlan)}
      onclick={() => void apply()}
    >
      {#if applying}
        Connecting…
      {:else if todoCount > 0}
        Connect ({todoCount} change{todoCount === 1 ? "" : "s"})
      {:else}
        Connect
      {/if}
    </button>
  </div>
</div>
