<script lang="ts">
  /**
   * Connect Claude Code, Codex, Cursor, Antigravity, and Grok to Waylode's
   * MCP server and pre-execution safety guards — previewed first.
   *
   * Shows the 5-host Guard Coverage Matrix (MCP status, active guard tier, and
   * covered protections) above the Setup & Binary Links section and actionable
   * connect plan. Nothing is written until the user confirms the plan shown.
   */
  import { AlertTriangle, Check, CheckCircle2, Clipboard, Minus, RefreshCw } from "@lucide/svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { askConfirm } from "../stores/modalStore";
  import { copyText } from "../desktop/clipboard";
  import Skeleton from "./Skeleton.svelte";
  import {
    applyAgentConnect,
    buildSetupPrompt,
    canConnect,
    connectConfirmText,
    connectSummary,
    formatHostProtections,
    getAgentConnectPlan,
    guardCoverageSummary,
    guardTierLabel,
    hostMcpLabel,
    type ConnectPlan,
    type ConnectResult,
  } from "../tools/agentConnect";

  let { active = true }: { active?: boolean } = $props();

  let plan = $state<ConnectPlan | null>(null);
  let results = $state<ConnectResult[]>([]);
  let loading = $state(false);
  let applying = $state(false);
  let error = $state<string | null>(null);
  let copyNote = $state<string | null>(null);
  let commandsNote = $state<{ id: string; text: string } | null>(null);
  let loaded = $state(false);

  const matrix = $derived(plan?.guard_matrix ?? []);
  const detectedHostCount = $derived(matrix.filter((row) => row.detected).length);

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  async function refresh() {
    if (loading) return;
    loading = true;
    try {
      plan = await getAgentConnectPlan();
      error = null;
    } catch (cause) {
      plan = null;
      error = failure("check", "the agent connection", cause);
    } finally {
      loading = false;
      loaded = true;
    }
  }

  async function apply() {
    if (!plan || applying || !canConnect(plan)) return;
    // The app's own dialog: the native confirm answers null under WKWebView.
    const ok = await askConfirm({
      title: "Connect your agent?",
      message: connectConfirmText(plan),
      confirmLabel: "Connect",
    });
    if (!ok) return;
    applying = true;
    try {
      const outcome = await applyAgentConnect();
      results = outcome.results;
      plan = outcome.plan;
      error = null;
    } catch (cause) {
      error = failure("connect", "your agent", cause);
    } finally {
      applying = false;
    }
  }

  async function copyPrompt() {
    if (!plan) return;
    const windows = typeof navigator !== "undefined" && /Win/i.test(navigator.platform);
    copyNote = (await copyText(buildSetupPrompt(plan, windows)))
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

  $effect(() => {
    if (active && !loaded) void refresh();
  });
</script>

<div class="space-y-3" data-testid="agent-connect">
  <!-- Card Header -->
  <div class="flex items-start justify-between gap-2">
    <div class="space-y-0.5">
      <h4 class="text-textPrimary text-meta font-semibold">Connect your agent</h4>
      {#if plan}
        <p class="text-textMuted text-micro leading-snug" data-testid="guard-coverage-summary">
          {guardCoverageSummary(plan)}
        </p>
      {:else}
        <p class="text-textMuted text-micro leading-snug">
          Lets Claude Code, Codex, Cursor, Antigravity, and Grok use Waylode's MCP server and pre-execution safety guards.
        </p>
      {/if}
    </div>
    <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={loading} onclick={() => void refresh()}>
      <RefreshCw size={10} class={loading ? "animate-spin" : undefined} />
      Rescan
    </button>
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
  {/if}

  {#if loading && !plan}
    <Skeleton variant="text" count={3} />
  {:else if plan}
    <!-- Part 1: Guard Coverage Matrix -->
    {#if matrix.length > 0}
      <div class="space-y-1.5" data-testid="guard-coverage-matrix">
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted text-micro font-medium">Guard Coverage Matrix</span>
          <span class="text-textMuted font-mono text-micro opacity-80" data-testid="guard-hosts-detected">
            {detectedHostCount} of {matrix.length} hosts detected
          </span>
        </div>
        <div class="border-edge bg-background/50 overflow-x-auto rounded-lg border">
          <table class="w-full border-separate border-spacing-0 text-left">
            <thead>
              <tr class="bg-surface/80">
                <th class="text-textMuted px-2.5 py-1.5 text-micro font-medium">Agent Host</th>
                <th class="text-textMuted px-2.5 py-1.5 text-micro font-medium">MCP</th>
                <th class="text-textMuted px-2.5 py-1.5 text-micro font-medium">Guard Tier</th>
                <th class="text-textMuted px-2.5 py-1.5 text-micro font-medium">Active Protections</th>
              </tr>
            </thead>
            <tbody>
              {#each matrix as row, idx (row.host)}
                <tr
                  class="hover:bg-surface/70 transition-colors"
                  class:bg-surface={idx % 2 === 1}
                  data-testid={`guard-row-${row.host}`}
                >
                  <td class="text-textPrimary px-2.5 py-2 text-micro font-medium whitespace-nowrap">
                    {row.label}
                  </td>
                  <td class="px-2.5 py-2 whitespace-nowrap">
                    <span class="inline-flex items-center gap-1 text-micro">
                      {#if row.mcp_status === "connected"}
                        <CheckCircle2 size={12} class="text-ok shrink-0" />
                        <span class="text-textPrimary">{hostMcpLabel(row.mcp_status)}</span>
                      {:else if row.mcp_status === "not_applicable"}
                        <Minus size={12} class="text-textMuted shrink-0 opacity-70" />
                        <span class="text-textMuted">{hostMcpLabel(row.mcp_status)}</span>
                      {:else if row.mcp_status === "blocked"}
                        <AlertTriangle size={12} class="text-warn shrink-0" />
                        <span class="text-warn">{hostMcpLabel(row.mcp_status)}</span>
                      {:else}
                        <AlertTriangle size={12} class="text-textMuted shrink-0 opacity-80" />
                        <span class="text-textMuted">{hostMcpLabel(row.mcp_status)}</span>
                      {/if}
                    </span>
                  </td>
                  <td class="px-2.5 py-2 whitespace-nowrap">
                    <span
                      class="inline-flex items-center rounded-md border px-1.5 py-0.5 font-mono text-micro"
                      class:border-ok={row.guard_tier === "full_hook"}
                      class:text-ok={row.guard_tier === "full_hook"}
                      class:bg-ok-soft={row.guard_tier === "full_hook"}
                      class:border-accent={row.guard_tier === "command_shim"}
                      class:text-accent={row.guard_tier === "command_shim"}
                      class:border-warn={row.guard_tier === "ungated"}
                      class:text-warn={row.guard_tier === "ungated"}
                      data-testid={`guard-tier-${row.host}`}
                    >
                      {guardTierLabel(row.guard_tier)}
                    </span>
                  </td>
                  <td class="text-textMuted px-2.5 py-2 text-micro leading-snug">
                    {formatHostProtections(row)}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </div>
    {/if}

    <!-- Part 2: Setup & Binary Links -->
    <div class="space-y-2 pt-1" data-testid="setup-binary-links">
      <span class="text-textMuted block text-micro font-medium">Setup &amp; Binary Links</span>
      <div class="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
        <div class="border-edge bg-background/60 flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5">
          <span class="text-textMuted text-micro shrink-0">MCP Binary</span>
          <code class="text-textPrimary truncate font-mono text-micro" title={plan.mcp_path || "~/.local/bin/waylode-mcp"}>
            ~/.local/bin/waylode-mcp
          </code>
        </div>
        <div class="border-edge bg-background/60 flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5">
          <span class="text-textMuted text-micro shrink-0">Hook Binary</span>
          <code class="text-textPrimary truncate font-mono text-micro" title={plan.hook_path || "~/.local/bin/waylode-hook"}>
            ~/.local/bin/waylode-hook
          </code>
        </div>
      </div>

      <div
        class="border-edge bg-background/60 flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5"
        data-testid="guard-bin-status"
      >
        <div class="flex items-center gap-1.5 min-w-0">
          <span
            class="h-1.5 w-1.5 shrink-0 rounded-full"
            class:bg-ok={plan.guard_bin_active}
            class:bg-warn={!plan.guard_bin_active}
          ></span>
          <code class="text-textMuted truncate font-mono text-micro">
            guard-bin PATH shim active for non-hooked PTYs
          </code>
        </div>
        <span
          class="font-mono text-micro shrink-0"
          class:text-ok={plan.guard_bin_active}
          class:text-warn={!plan.guard_bin_active}
        >
          {plan.guard_bin_active ? "Active" : "Inactive"}
        </span>
      </div>

      <p class="text-textMuted text-micro leading-snug" data-testid="connect-summary">{connectSummary(plan)}</p>
      {#if plan.agents_found.length === 0 && plan.available}
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-no-agents">
          No Claude Code, Codex, Cursor, Antigravity, or Grok config was found on this machine. Copy the setup prompt and give it to your agent instead.
        </p>
      {/if}
      {#if plan.actions.length > 0}
        <ul class="space-y-1.5">
          {#each plan.actions as action (action.id)}
            {@const result = resultFor(action.id)}
            <li class="rounded-xl bg-background/60 p-2 text-micro leading-snug" data-testid="connect-action">
              <span class="flex items-center gap-1.5">
                {#if action.state === "blocked" || (result && !result.ok)}
                  <AlertTriangle size={11} class="text-warn shrink-0" />
                {:else if action.state === "done"}
                  <Check size={11} class="text-ok shrink-0" />
                {/if}
                <span class="text-textPrimary text-meta font-medium">{action.title}</span>
              </span>
              <span class="text-textMuted block font-mono break-all opacity-80">{action.target}</span>
              <span class="text-textMuted block">{action.detail}</span>
              {#if action.commands.length > 0}
                <!-- Lines for the user to run; Connect never runs them. -->
                <span class="mt-1 flex items-start gap-1.5" data-testid="connect-commands">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{action.commands.join("\n")}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyCommands(action.id, action.commands)}
                  >
                    <Clipboard size={10} />
                    Copy
                  </button>
                </span>
                {#if commandsNote?.id === action.id}
                  <span class="text-textMuted block" role="status">{commandsNote.text}</span>
                {/if}
              {/if}
              {#if result}
                <span class={result.ok ? "text-ok block" : "text-warn block"} data-testid="connect-result">{result.message}</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}

  <div class="flex flex-wrap gap-1.5">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant="primary"
      disabled={applying || !plan || !canConnect(plan)}
      onclick={() => void apply()}
    >
      {applying ? "Connecting…" : "Connect"}
    </button>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1"
      data-size="sm"
      disabled={!plan}
      onclick={() => void copyPrompt()}
    >
      <Clipboard size={10} />
      Copy setup prompt
    </button>
  </div>
  {#if copyNote}
    <p class="text-textMuted text-micro" role="status">{copyNote}</p>
  {/if}
</div>
