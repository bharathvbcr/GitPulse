<script lang="ts">
  /**
   * Unified Agent Readiness checklist backed by the shared backend cache.
   *
   * Strictly separates two consent stages:
   * - Stage 1 (machine-wide): `~/.local/bin` binary links and per-host MCP
   *   registration, verified by bounded shell `PATH` and `waylode-mcp` stdio
   *   `initialize` probes.
   * - Stage 2 (optional, repo-scoped): tracked repository guides, rules,
   *   skills, and hooks via `AgentIntegrationPanel` with its own preview and
   *   confirmation dialog.
   */
  import {
    AlertTriangle,
    Check,
    ChevronRight,
    Clipboard,
    RefreshCw,
    ShieldCheck,
    Terminal,
  } from "@lucide/svelte";
  import { askConfirm } from "../stores/modalStore";
  import { copyText } from "../desktop/clipboard";
  import { agentReadinessStore } from "../stores/agentReadinessStore";
  import Skeleton from "./Skeleton.svelte";
  import AgentIntegrationPanel from "./AgentIntegrationPanel.svelte";
  import {
    buildSetupPrompt,
    canConnect,
    connectConfirmText,
    connectSummary,
    type ConnectResult,
  } from "../tools/agentConnect";
  import {
    probeTone,
    readinessLabel,
    readinessSummaryText,
    readinessTone,
  } from "../tools/agentReadiness";

  interface Props {
    active?: boolean;
    repoPath?: string | null;
    compact?: boolean;
    focusHost?: string | null;
    showRepoIntegration?: boolean;
    stage2InitiallyExpanded?: boolean;
  }

  let {
    active = true,
    repoPath = null,
    compact = false,
    focusHost = null,
    showRepoIntegration = true,
    stage2InitiallyExpanded = false,
  }: Props = $props();

  let copyNote = $state<string | null>(null);
  let copiedKey = $state<string | null>(null);
  // Justified: stage2InitiallyExpanded intentionally seeds the collapsible section's initial state once.
  // svelte-ignore state_referenced_locally
  let stage2Expanded = $state(stage2InitiallyExpanded);

  const snapshot = $derived($agentReadinessStore.snapshot);
  const plan = $derived(snapshot?.connect_plan ?? null);
  const loading = $derived($agentReadinessStore.loading);
  const applying = $derived($agentReadinessStore.applying);
  const error = $derived($agentReadinessStore.error);
  const results = $derived($agentReadinessStore.lastResults);

  $effect(() => {
    if (!active) return;
    void agentReadinessStore.ensureLoaded(repoPath);
  });

  async function refresh() {
    if (loading) return;
    await agentReadinessStore.refresh(repoPath);
  }

  async function applyStage1() {
    if (!plan || applying || !canConnect(plan)) return;
    const ok = await askConfirm({
      title: "Connect your agent?",
      message: connectConfirmText(plan),
      confirmLabel: "Connect",
    });
    if (!ok) return;
    await agentReadinessStore.applyStage1(repoPath);
  }

  async function copyPrompt() {
    if (!plan) return;
    const windows = typeof navigator !== "undefined" && /Win/i.test(navigator.platform);
    copyNote = (await copyText(buildSetupPrompt(plan, windows)))
      ? "Copied. Paste it into Claude Code, Codex, Cursor, or Antigravity."
      : "Couldn't copy. Try again.";
  }

  async function copyLine(key: string, text: string) {
    if (await copyText(text)) {
      copiedKey = key;
    }
  }

  function resultFor(id: string): ConnectResult | undefined {
    return results.find((r) => r.id === id);
  }
</script>

<div class="space-y-3" data-testid="agent-readiness" data-compact={compact ? "true" : "false"}>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex items-center gap-2 min-w-0">
      <h4 class="text-textPrimary text-meta font-medium">Agent readiness</h4>
      {#if snapshot}
        <span
          class="gp-chip text-micro"
          data-tone={readinessTone(snapshot.overall)}
          data-testid="readiness-overall-badge"
        >
          {readinessLabel(snapshot.overall)}
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="readiness-rescan"
      disabled={loading}
      onclick={() => void refresh()}
    >
      <RefreshCw size={10} class={loading ? "animate-spin" : undefined} />
      Rescan
    </button>
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="readiness-error">{error}</div>
  {/if}

  {#if loading && !snapshot}
    <Skeleton variant="text" count={3} />
  {:else if snapshot && plan}
    <p class="text-textMuted text-micro leading-snug" data-testid="readiness-summary">
      {readinessSummaryText(snapshot)}
    </p>

    <!-- Detected Host CLIs -->
    <div class="space-y-1.5" data-testid="readiness-hosts">
      <div class="flex items-center justify-between gap-2">
        <span class="gp-label">Detected agent CLIs</span>
        <span class="text-micro text-textMuted">
          {snapshot.hosts.filter((h) => h.installed).length}/{snapshot.hosts.length} installed
        </span>
      </div>
      <ul class="grid gap-1.5 {compact ? 'grid-cols-1' : 'sm:grid-cols-2'}">
        {#each snapshot.hosts as host (host.key)}
          {@const isFocused = focusHost !== null && (focusHost === host.key || focusHost === host.launcher_kind)}
          <li
            class="rounded-xl bg-background/60 p-2 text-micro leading-snug {isFocused ? 'border border-edge' : ''}"
            data-testid="readiness-host-{host.key}"
            data-focused={isFocused ? "true" : "false"}
          >
            <div class="flex items-center justify-between gap-1.5">
              <span class="text-textPrimary text-meta font-medium truncate">{host.label}</span>
              <div class="flex items-center gap-1 shrink-0">
                {#if host.mcp_registered}
                  <span class="gp-chip text-micro" data-tone="ok">MCP</span>
                {/if}
                <span class="gp-chip text-micro" data-tone={host.installed ? "ok" : "warn"}>
                  {host.installed ? "Installed" : "Not installed"}
                </span>
              </div>
            </div>
            {#if host.installed && host.resolved_path}
              <span class="text-textMuted block font-mono break-all opacity-80 mt-0.5">{host.resolved_path}</span>
            {:else if !host.installed}
              <div class="mt-1 flex items-start gap-1.5">
                <code class="text-textMuted block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{host.install_hint}</code>
                <button
                  type="button"
                  class="gp-btn shrink-0 inline-flex items-center gap-1"
                  data-size="sm"
                  onclick={() => void copyLine(`host:${host.key}`, host.install_hint)}
                >
                  <Clipboard size={10} />
                  {copiedKey === `host:${host.key}` ? "Copied" : "Copy"}
                </button>
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    </div>

    <!-- Bounded Verification Probes -->
    <div class="space-y-1.5" data-testid="readiness-probes">
      <span class="gp-label flex items-center gap-1">
        <ShieldCheck size={11} class="shrink-0" />
        Verification checks
      </span>
      <ul class="space-y-1.5">
        <li class="rounded-xl bg-background/60 p-2 text-micro leading-snug" data-testid="readiness-probe-path">
          <div class="flex items-center justify-between gap-2">
            <span class="text-textPrimary text-meta font-medium flex items-center gap-1.5">
              <Terminal size={11} class="shrink-0 text-textMuted" />
              {snapshot.probes.path_probe.summary}
            </span>
            <span class="gp-chip text-micro shrink-0" data-tone={probeTone(snapshot.probes.path_probe.status)}>
              {snapshot.probes.path_probe.status}
            </span>
          </div>
          <p class="text-textMuted mt-0.5">{snapshot.probes.path_probe.detail}</p>
          {#if snapshot.probes.path_probe.remediation_commands.length > 0}
            <div class="mt-1.5 space-y-1" data-testid="readiness-path-remediation">
              {#each snapshot.probes.path_probe.remediation_commands as cmd, i (`path:${i}`)}
                <div class="flex items-start gap-1.5">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{cmd}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyLine(`path:${i}`, cmd)}
                  >
                    <Clipboard size={10} />
                    {copiedKey === `path:${i}` ? "Copied" : "Copy"}
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </li>

        <li class="rounded-xl bg-background/60 p-2 text-micro leading-snug" data-testid="readiness-probe-mcp">
          <div class="flex items-center justify-between gap-2">
            <span class="text-textPrimary text-meta font-medium">{snapshot.probes.mcp_probe.summary}</span>
            <span class="gp-chip text-micro shrink-0" data-tone={probeTone(snapshot.probes.mcp_probe.status)}>
              {snapshot.probes.mcp_probe.status}
            </span>
          </div>
          <p class="text-textMuted mt-0.5">{snapshot.probes.mcp_probe.detail}</p>
          {#if snapshot.probes.mcp_probe.remediation_commands.length > 0}
            <div class="mt-1.5 space-y-1" data-testid="readiness-mcp-remediation">
              {#each snapshot.probes.mcp_probe.remediation_commands as cmd, i (`mcp:${i}`)}
                <div class="flex items-start gap-1.5">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{cmd}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyLine(`mcp:${i}`, cmd)}
                  >
                    <Clipboard size={10} />
                    {copiedKey === `mcp:${i}` ? "Copied" : "Copy"}
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </li>
      </ul>
    </div>

    <!-- Stage 1: Machine-wide links and MCP registration -->
    <div class="space-y-2" data-testid="agent-connect">
      <div class="space-y-0.5" data-testid="readiness-stage-1">
        <span class="gp-label">Stage 1 · Machine-wide links &amp; MCP registration</span>
        <p class="text-textMuted text-micro leading-snug" data-testid="connect-summary">
          {connectSummary(plan)}
        </p>
      </div>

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
                <span class="mt-1 flex items-start gap-1.5" data-testid="connect-commands">
                  <code class="text-textPrimary block min-w-0 flex-1 font-mono break-all whitespace-pre-wrap">{action.commands.join("\n")}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    onclick={() => void copyLine(`action:${action.id}`, action.commands.join("\n"))}
                  >
                    <Clipboard size={10} />
                    {copiedKey === `action:${action.id}` ? "Copied" : "Copy"}
                  </button>
                </span>
              {/if}
              {#if result}
                <span class={result.ok ? "text-ok block" : "text-warn block"} data-testid="connect-result">{result.message}</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}

      <div class="flex flex-wrap gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="readiness-stage1-apply"
          disabled={applying || !plan || !canConnect(plan)}
          onclick={() => void applyStage1()}
        >
          {applying ? "Connecting…" : "Connect"}
        </button>
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1"
          data-size="sm"
          data-testid="readiness-copy-prompt"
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

    <!-- Stage 2: Optional repository-scoped integration (separate preview & confirmation) -->
    {#if showRepoIntegration}
      <div class="rounded-xl border border-edge bg-background/40 p-2.5 space-y-2" data-testid="readiness-stage-2">
        <button
          type="button"
          class="flex w-full items-center justify-between gap-2 text-left"
          aria-expanded={stage2Expanded}
          data-testid="readiness-stage2-toggle"
          onclick={() => { stage2Expanded = !stage2Expanded; }}
        >
          <span class="min-w-0">
            <span class="gp-label block">Stage 2 · Optional repository guides &amp; rules</span>
            <span class="text-textMuted block text-micro leading-snug">
              Writes tracked repository files (shown in git status). Separate preview and confirmation.
            </span>
          </span>
          <ChevronRight
            size={12}
            class="text-textMuted shrink-0 transition-transform {stage2Expanded ? 'rotate-90' : ''}"
          />
        </button>

        {#if stage2Expanded}
          <div class="pt-1">
            {#if repoPath}
              <AgentIntegrationPanel {repoPath} />
            {:else}
              <p class="text-textMuted text-micro">
                Open a repository to preview optional tracked guides, rules, hooks, and skills.
              </p>
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  {/if}
</div>
