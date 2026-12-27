<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Connect Claude Code and Codex to GitPulse's MCP server — previewed first.
   *
   * Same shape as `AgentIntegrationPanel`: read a plan, show every action with
   * its path or command, and write only after the user confirms the plan shown.
   * What Apply does is link two binaries into `~/.local/bin` and register the
   * server through each agent's own CLI; nothing else, and nothing the plan did
   * not list. "Copy setup prompt" is the no-click alternative: the same facts
   * as text for the user's own agent.
   */
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Check from "@lucide/svelte/icons/check";
  import Clipboard from "@lucide/svelte/icons/clipboard";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import { untrack } from "svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { askConfirm } from "../stores/modalStore";
  import { copyText } from "../desktop/clipboard";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import {
    applyAgentConnect,
    applyPluginBundle,
    buildSetupPrompt,
    canApplyPluginBundle,
    canConnect,
    connectConfirmText,
    connectSummary,
    cursorPluginNeedsUpdate,
    getAgentConnectPlan,
    getPluginBundlePlan,
    hasInstalledPlugins,
    hostGuardWord,
    pluginBundleConfirmText,
    pluginBundleSummary,
    type ConnectOptions,
    type ConnectPlan,
    type ConnectResult,
    type PluginPlan,
    type PluginStepResult,
  } from "../tools/agentConnect";

  let {
    active = true,
    revision = 0,
  }: {
    active?: boolean;
    /** Counted up by the page when it changed a setting this panel shows. */
    revision?: number;
  } = $props();

  let plan = $state<ConnectPlan | null>(null);
  let results = $state<ConnectResult[]>([]);
  let loading = $state(false);
  let applying = $state(false);
  let error = $state<string | null>(null);
  let pluginPlan = $state<PluginPlan | null>(null);
  let pluginResults = $state<PluginStepResult[]>([]);
  let pluginApplying = $state(false);
  let pluginError = $state<string | null>(null);
  let copyNote = $state<string | null>(null);
  let commandsNote = $state<{ id: string; text: string } | null>(null);
  let loaded = $state(false);
  let includePlugins = $state(false);

  function connectOptions(): ConnectOptions {
    return { include_plugins: includePlugins };
  }

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  let seenRevision = 0;
  let readAgain = false;

  async function refresh() {
    if (loading) {
      readAgain = true;
      return;
    }
    readAgain = false;
    loading = true;
    try {
      const [connectOutcome, pluginOutcome] = await Promise.allSettled([
        getAgentConnectPlan(connectOptions()),
        getPluginBundlePlan({ operation: "install" }),
      ]);
      if (connectOutcome.status === "fulfilled") {
        plan = connectOutcome.value;
        error = null;
      } else {
        plan = null;
        error = failure("check", "the agent connection", connectOutcome.reason);
      }
      if (pluginOutcome.status === "fulfilled") {
        pluginPlan = pluginOutcome.value;
        pluginError = null;
      } else {
        pluginPlan = null;
        pluginError = failure("check", "offline plugin bundles", pluginOutcome.reason);
      }
    } finally {
      loading = false;
      loaded = true;
    }
    if (readAgain) await refresh();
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
      const outcome = await applyAgentConnect(connectOptions());
      results = outcome.results;
      plan = outcome.plan;
      error = null;
    } catch (cause) {
      error = failure("connect", "your agent", cause);
    } finally {
      applying = false;
    }
  }

  async function applyPlugins(operation: "install" | "uninstall") {
    if (!pluginPlan || pluginApplying) return;
    let targetPlan: PluginPlan;
    if (operation === "install") {
      if (!canApplyPluginBundle(pluginPlan)) return;
      targetPlan = pluginPlan;
    } else {
      if (!hasInstalledPlugins(pluginPlan)) return;
      try {
        targetPlan = await getPluginBundlePlan({ operation: "uninstall" });
      } catch (cause) {
        pluginError = failure("preview", "plugin uninstall", cause);
        return;
      }
      if (!canApplyPluginBundle(targetPlan)) return;
    }
    const ok = await askConfirm({
      title: operation === "uninstall" ? "Uninstall offline plugins?" : "Install offline plugins?",
      message: pluginBundleConfirmText(targetPlan),
      confirmLabel: operation === "uninstall" ? "Uninstall" : "Install plugins",
    });
    if (!ok) return;
    pluginApplying = true;
    try {
      const outcome = await applyPluginBundle({ operation });
      pluginResults = outcome.results;
      pluginPlan =
        operation === "uninstall"
          ? await getPluginBundlePlan({ operation: "install" })
          : outcome.plan;
      pluginError = null;
      // Refresh MCP connect plan so duplicate registration cleanup is visible immediately.
      try {
        plan = await getAgentConnectPlan(connectOptions());
        error = null;
      } catch (cause) {
        error = failure("check", "the agent connection", cause);
      }
    } catch (cause) {
      pluginError = failure(operation, "offline plugin bundles", cause);
    } finally {
      pluginApplying = false;
    }
  }

  /** Writes only Cursor's plugin again, after the same preview and confirmation. */
  async function updateCursorPlugin() {
    if (pluginApplying) return;
    pluginApplying = true;
    try {
      const target = await getPluginBundlePlan({ operation: "install", agents: ["cursor"] });
      if (!canApplyPluginBundle(target)) return;
      const ok = await askConfirm({
        title: "Update the Cursor plugin?",
        message: pluginBundleConfirmText(target),
        confirmLabel: "Update",
      });
      if (!ok) return;
      const outcome = await applyPluginBundle({ operation: "install", agents: ["cursor"] });
      pluginResults = outcome.results;
      await refresh();
    } catch (cause) {
      pluginError = failure("update", "the Cursor plugin", cause);
    } finally {
      pluginApplying = false;
    }
  }

  async function copyPrompt() {
    if (!plan) return;
    copyNote = (await copyText(buildSetupPrompt(plan)))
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

  function pluginResultFor(id: string): PluginStepResult | undefined {
    return pluginResults.find((r) => r.id === id);
  }

  $effect(() => {
    if (active && !loaded) untrack(() => void refresh());
  });

  $effect(() => {
    if (revision === seenRevision) return;
    seenRevision = revision;
    untrack(() => void refresh());
  });
</script>

<div class="space-y-3" data-testid="agent-connect">
  <div class="space-y-2">
    <div class="flex items-center justify-between gap-2">
      <h4 class="text-textPrimary text-meta font-medium">Connect your agent</h4>
      <button type="button" class="gp-btn" data-size="sm" disabled={loading} onclick={() => void refresh()}>
        <RefreshCw size={10} class={loading ? "animate-spin" : undefined} />
        Rescan
      </button>
    </div>

    <p class="text-textMuted text-micro leading-snug">
      Lets Claude Code, Codex, Cursor, and Antigravity start Waylode's MCP server. Links the bundled
      binaries into <span class="font-mono">~/.local/bin</span> and registers the server with each
      agent's own command or config. Previewed first; nothing is written until you confirm.
    </p>

    <Checkbox
      testId="include-plugins-toggle"
      label="Include offline plugin bundles (Claude Code, Cursor, Antigravity, Codex)"
      checked={includePlugins}
      disabled={loading || applying}
      onchange={(next) => {
        includePlugins = next;
        void refresh();
      }}
    />

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
    {/if}

    {#if loading && !plan}
      <Skeleton variant="text" count={3} />
    {:else if plan}
      <p class="text-textMuted text-micro leading-snug" data-testid="connect-summary">{connectSummary(plan)}</p>
      {#if plan.agents_found.length === 0 && plan.available}
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-no-agents">
          No Claude Code, Codex, Cursor, or Antigravity config was found on this machine. Copy the setup prompt and give it to your agent instead.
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
    {/if}

    <div class="flex flex-wrap gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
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

  {#if plan?.host_guards?.length}
    <div class="space-y-2 pt-2" data-testid="host-guards">
      <h4 class="text-textPrimary text-meta font-medium">Command check</h4>
      <p class="text-textMuted text-micro leading-snug">
        Which agents ask Waylode before they run a shell command, as their files on this machine say.
      </p>
      <ul class="space-y-1.5">
        {#each plan.host_guards as guard (guard.agent)}
          <li class="rounded-xl bg-background/60 p-2 text-micro leading-snug" data-testid="host-guard">
            <span class="flex items-center justify-between gap-2">
              <span class="text-textPrimary text-meta font-medium">{guard.label}</span>
              <span class="text-textMuted shrink-0">{hostGuardWord(guard.state)}</span>
            </span>
            <span class="text-textMuted block break-words">{guard.reason}</span>
            {#if guard.agent === "cursor" && cursorPluginNeedsUpdate(plan, pluginPlan)}
              <button
                type="button"
                class="gp-btn mt-1"
                data-size="sm"
                disabled={pluginApplying || loading}
                onclick={() => void updateCursorPlugin()}
              >
                Update the plugin
              </button>
            {/if}
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  <div class="space-y-2 pt-2" data-testid="plugin-bundles">
    <h4 class="text-textPrimary text-meta font-medium">Offline plugin bundles</h4>
    <p class="text-textMuted text-micro leading-snug">
      Installs Waylode's bundled hooks, skills, and MCP configuration for Claude Code, Cursor,
      Antigravity, and Codex without network access.
    </p>

    {#if pluginError}
      <div class="gp-notice" data-tone="danger" role="alert">{pluginError}</div>
    {/if}

    {#if loading && !pluginPlan}
      <Skeleton variant="text" count={2} />
    {:else if pluginPlan}
      <p class="text-textMuted text-micro leading-snug" data-testid="plugin-bundle-summary">
        {pluginBundleSummary(pluginPlan)}
      </p>
      {#if pluginPlan.steps.length > 0}
        <ul class="space-y-1.5">
          {#each pluginPlan.steps as step (step.id)}
            {@const stepResult = pluginResultFor(step.id)}
            <li class="rounded-xl bg-background/60 p-2 text-micro leading-snug" data-testid="plugin-bundle-step">
              <span class="flex items-center gap-1.5">
                {#if step.state === "blocked" || (stepResult && !stepResult.ok)}
                  <AlertTriangle size={11} class="text-warn shrink-0" />
                {:else if step.state === "done"}
                  <Check size={11} class="text-ok shrink-0" />
                {/if}
                <span class="text-textPrimary text-meta font-medium">{step.title}</span>
              </span>
              <span class="text-textMuted block font-mono break-all opacity-80">{step.target}</span>
              <span class="text-textMuted block">{step.detail}</span>
              {#if step.commands.length > 0}
                <span class="mt-1 flex items-start gap-1.5" data-testid="plugin-bundle-commands">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{step.commands.join("\n")}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyCommands(`plugin:${step.id}`, step.commands)}
                  >
                    <Clipboard size={10} />
                    Copy
                  </button>
                </span>
                {#if commandsNote?.id === `plugin:${step.id}`}
                  <span class="text-textMuted block" role="status">{commandsNote.text}</span>
                {/if}
              {/if}
              {#if stepResult}
                <span class={stepResult.ok ? "text-ok block" : "text-warn block"} data-testid="plugin-bundle-result">
                  {stepResult.message}
                </span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    {/if}

    <div class="flex flex-wrap gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={pluginApplying || !pluginPlan || !canApplyPluginBundle(pluginPlan)}
        onclick={() => void applyPlugins("install")}
      >
        {pluginApplying ? "Applying…" : "Install plugins"}
      </button>
      {#if pluginPlan && hasInstalledPlugins(pluginPlan)}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={pluginApplying}
          onclick={() => void applyPlugins("uninstall")}
        >
          Uninstall plugins
        </button>
      {/if}
    </div>
  </div>
</div>
