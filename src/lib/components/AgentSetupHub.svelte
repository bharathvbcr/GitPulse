<script lang="ts">
  /**
   * Unified Agent Setup Hub — declarative multi-agent reconciliation matrix.
   *
   * Replaces AgentConnectPanel, AgentIntegrationPanel, and the manual MCP JSON
   * copy strip in SettingsModal with one source of truth across all 6 launchers
   * (Claude Code, Antigravity, Cursor, Codex, OpenCode, Grok).
   *
   * Strictly separates Global machine changes from tracked Repository changes
   * in every expanded diff drawer and confirmation dialog, and never auto-edits
   * user shell rc files.
   */
  import {
    AlertTriangle,
    Check,
    ChevronDown,
    ChevronRight,
    Clipboard,
    Copy,
    Plug,
    RefreshCw,
  } from "@lucide/svelte";
  import { copyText } from "../desktop/clipboard";
  import type { McpInfo } from "../insights/client";
  const FIRST_AGENT_TOOL = "waylode_insights";
  import { displayName } from "../repos/paths";
  import { askConfirm } from "../stores/modalStore";
  import { describeFailure } from "../ui/copy/describeFailure";
  import {
    buildAgentSelection,
    buildGroupedConfirmText,
    buildHostMcpConfig,
    buildHubSetupPrompt,
    buildSyncAllSelections,
    canSyncAll,
    ORCHESTRATOR_SCHEMA_VERSION,
    reconcileAgentHub,
    scanAgentHub,
    type AgentHubRow,
    type AgentHubScan,
    type AgentId,
    type ReconcileOperationResult,
  } from "../tools/agentHub";
  import Skeleton from "./Skeleton.svelte";

  let {
    active = true,
    repoPath = null,
    mcpInfo = null,
    mcpError = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
    mcpInfo?: McpInfo | null;
    mcpError?: string | null;
  } = $props();

  let scan = $state<AgentHubScan | null>(null);
  let results = $state<ReconcileOperationResult[]>([]);
  let loading = $state(false);
  let reconciling = $state(false);
  let error = $state<string | null>(null);
  let loaded = $state(false);
  let lastRepoPath = $state<string | null>(null);
  let expandedAgent = $state<AgentId | null>(null);
  let manifestsDrawerOpen = $state(false);

  // Per-agent layer opt-in toggles (both default to true; users can uncheck repo
  // integration or global changes before applying only approved layers).
  let includeGlobal = $state<Partial<Record<AgentId, boolean>>>({});
  let includeRepo = $state<Partial<Record<AgentId, boolean>>>({});

  let copiedKey = $state<string>("");
  let copyTimer: ReturnType<typeof setTimeout> | null = null;

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  async function flashCopy(key: string, text: string) {
    if (!text) return;
    if (await copyText(text)) {
      copiedKey = key;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copiedKey = "";
      }, 1500);
    }
  }

  async function refresh() {
    if (loading) return;
    loading = true;
    try {
      scan = await scanAgentHub(repoPath ?? null);
      lastRepoPath = repoPath ?? null;
      error = null;
    } catch (cause) {
      scan = null;
      error = failure("scan", "agent integrations", cause);
    } finally {
      loading = false;
      loaded = true;
    }
  }

  async function syncAll() {
    if (!scan || reconciling || !canSyncAll(scan)) return;
    const selections = buildSyncAllSelections(scan, includeGlobal, includeRepo);
    if (selections.length === 0) return;

    const ok = await askConfirm({
      title: "Sync all agents?",
      message: buildGroupedConfirmText(scan, selections),
      confirmLabel: "Sync all",
    });
    if (!ok) return;

    reconciling = true;
    try {
      const outcome = await reconcileAgentHub({
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        repo_path: repoPath ?? null,
        selections,
      });
      results = outcome.results;
      scan = outcome.scan;
      error = null;
    } catch (cause) {
      error = failure("sync", "your agents", cause);
    } finally {
      reconciling = false;
    }
  }

  async function applySingleAgent(row: AgentHubRow) {
    if (!scan || reconciling) return;
    const sel = buildAgentSelection(
      row,
      includeGlobal[row.id] ?? true,
      includeRepo[row.id] ?? true,
    );
    if (!sel) return;

    const ok = await askConfirm({
      title: `Apply ${row.label} changes?`,
      message: buildGroupedConfirmText(scan, [sel]),
      confirmLabel: "Apply",
    });
    if (!ok) return;

    reconciling = true;
    try {
      const outcome = await reconcileAgentHub({
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        repo_path: repoPath ?? null,
        selections: [sel],
      });
      results = outcome.results;
      scan = outcome.scan;
      error = null;
    } catch (cause) {
      error = failure("apply", `${row.label} changes`, cause);
    } finally {
      reconciling = false;
    }
  }

  async function toggleAntigravityPlugin(row: AgentHubRow) {
    if (!scan || reconciling || row.id !== "antigravity" || !row.plugin.toggleable) return;
    const nextEnabled = !(row.plugin.enabled ?? true);
    const ok = await askConfirm({
      title: nextEnabled ? "Enable Antigravity plugin?" : "Disable Antigravity plugin?",
      message: nextEnabled
        ? "Waylode will stage ~/.gemini/config/plugins/waylode and remove any duplicate bare `waylode` entry from mcp_config.json."
        : "Waylode will remove its managed ~/.gemini/config/plugins/waylode bundle (only if .waylode-managed is present) and switch Antigravity to bare MCP registration.",
      confirmLabel: nextEnabled ? "Enable plugin" : "Disable plugin",
    });
    if (!ok) return;

    reconciling = true;
    try {
      const outcome = await reconcileAgentHub({
        schema_version: ORCHESTRATOR_SCHEMA_VERSION,
        repo_path: repoPath ?? null,
        selections: [
          {
            agent: "antigravity",
            layers: ["plugin", "mcp"],
            plugin_enabled: nextEnabled,
          },
        ],
      });
      results = outcome.results;
      scan = outcome.scan;
      error = null;
    } catch (cause) {
      error = failure("update", "Antigravity plugin", cause);
    } finally {
      reconciling = false;
    }
  }

  function toggleRow(id: AgentId) {
    expandedAgent = expandedAgent === id ? null : id;
  }

  function badgeClass(status: string): string {
    switch (status) {
      case "ready":
        return "text-ok";
      case "needs_sync":
        return "text-warn";
      case "conflicted":
        return "text-warn font-medium";
      case "blocked":
        return "text-danger";
      default:
        return "text-textMuted";
    }
  }

  function diffBadgeClass(badge: string): string {
    if (badge.startsWith("+")) return "text-ok";
    if (badge.startsWith("-")) return "text-danger";
    if (badge.startsWith("~")) return "text-warn";
    return "text-textMuted";
  }

  function agentResults(id: AgentId): ReconcileOperationResult[] {
    return results.filter((r) => r.agent === id);
  }

  const repoDisplayName = $derived(repoPath ? displayName(repoPath) : "No repository");

  $effect(() => {
    if (active && (!loaded || repoPath !== lastRepoPath)) {
      void refresh();
    }
  });
</script>

<div class="space-y-3" data-testid="agent-setup-hub">
  <!-- Top Toolbar -->
  <div class="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-edge">
    <div class="flex flex-wrap items-center gap-2.5 min-w-0">
      <h3 class="text-textPrimary text-meta font-semibold whitespace-nowrap">Agent Setup Hub</h3>
      {#if scan}
        <span class="h-3.5 w-px bg-edge shrink-0" aria-hidden="true"></span>
        <div class="flex items-center gap-1.5 min-w-0 text-micro" data-testid="shell-path-indicator">
          <span
            class="w-1.5 h-1.5 rounded-full shrink-0 {scan.shell_path.ok ? 'bg-ok' : 'bg-warn'}"
            aria-hidden="true"
          ></span>
          <span class="text-textMuted truncate">
            Shell PATH: <code class="font-mono text-textPrimary">{scan.shell_path.summary}</code>
          </span>
          {#if !scan.shell_path.ok}
            <button
              type="button"
              class="text-accent hover:underline shrink-0 font-medium cursor-pointer"
              data-testid="copy-path-fix-btn"
              onclick={() => scan && void flashCopy("path-fix", scan.shell_path.export_command)}
            >
              {copiedKey === "path-fix" ? "(Copied)" : "(Copy fix)"}
            </button>
          {/if}
        </div>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={loading || reconciling}
        onclick={() => void refresh()}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : undefined} />
        Rescan
      </button>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-variant="primary"
        data-size="sm"
        data-testid="sync-all-agents-btn"
        disabled={reconciling || !canSyncAll(scan)}
        onclick={() => void syncAll()}
      >
        {reconciling ? "Syncing…" : "Sync all agents"}
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
  {/if}

  {#if scan && !scan.available}
    <div class="gp-notice" data-tone="warn" role="status">
      {scan.reason || "Waylode's bundled helper binaries were not found on this machine."}
    </div>
  {/if}

  <!-- 6-Agent Matrix Table -->
  {#if loading && !scan}
    <Skeleton variant="text" count={6} />
  {:else if scan}
    <div class="rounded-xl border border-edge overflow-hidden bg-surfaceHover/20">
      <table class="w-full text-left border-collapse" data-testid="agent-hub-matrix">
        <thead>
          <tr class="border-b border-edge bg-background/60 text-micro text-textMuted uppercase tracking-wider">
            <th class="py-2 px-3 font-medium">Agent</th>
            <th class="py-2 px-3 font-medium">Plugin</th>
            <th class="py-2 px-3 font-medium">MCP</th>
            <th class="py-2 px-3 font-medium">Hooks</th>
            <th class="py-2 px-3 font-medium">Repo</th>
            <th class="py-2 px-3 font-medium text-right">Action</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-edge/60 text-micro">
          {#each scan.agents as row (row.id)}
            {@const isExpanded = expandedAgent === row.id}
            {@const rowGlobalIncluded = includeGlobal[row.id] ?? true}
            {@const rowRepoIncluded = includeRepo[row.id] ?? true}
            {@const rowResults = agentResults(row.id)}
            <tr
              class="transition-colors {isExpanded
                ? 'bg-surfaceHover/60 border-l-2 border-l-accent'
                : 'hover:bg-surfaceHover/30'}"
              data-testid="agent-row-{row.id}"
            >
              <td class="py-2.5 px-3 font-medium text-textPrimary whitespace-nowrap">
                {row.label}
              </td>
              <td class="py-2.5 px-3">
                <div class="flex items-center gap-2">
                  <span class="inline-flex items-center gap-1.5 {badgeClass(row.plugin.status)}">
                    {#if row.plugin.status === "ready"}
                      <span class="w-1.5 h-1.5 rounded-full bg-ok" aria-hidden="true"></span>
                    {/if}
                    <span class={row.plugin.actionable ? "font-mono text-accent" : undefined}>
                      {row.plugin.label}
                    </span>
                  </span>
                  {#if row.plugin.toggleable}
                    <button
                      type="button"
                      role="switch"
                      aria-checked={row.plugin.enabled ?? false}
                      aria-label={`Toggle ${row.label} plugin`}
                      data-testid="toggle-plugin-{row.id}"
                      disabled={reconciling}
                      onclick={() => void toggleAntigravityPlugin(row)}
                      class="w-7 h-4 rounded-full relative transition-colors cursor-pointer {row.plugin.enabled
                        ? 'bg-accent'
                        : 'bg-edge'}"
                    >
                      <span
                        class="block w-3 h-3 rounded-full bg-white transition-transform {row.plugin.enabled
                          ? 'translate-x-3.5'
                          : 'translate-x-0.5'}"
                      ></span>
                    </button>
                  {/if}
                </div>
              </td>
              <td class="py-2.5 px-3">
                <span class="inline-flex items-center gap-1.5 {badgeClass(row.mcp.status)}">
                  {#if row.mcp.status === "ready" && row.mcp.label === "Connected"}
                    <span class="w-1.5 h-1.5 rounded-full bg-ok" aria-hidden="true"></span>
                  {/if}
                  {row.mcp.label}
                </span>
              </td>
              <td class="py-2.5 px-3 font-mono text-textMuted">{row.hooks.label}</td>
              <td class="py-2.5 px-3 {badgeClass(row.repo.status)}">{row.repo.label}</td>
              <td class="py-2.5 px-3 text-right whitespace-nowrap">
                <button
                  type="button"
                  class="inline-flex items-center gap-1 font-medium cursor-pointer {isExpanded
                    ? 'text-textPrimary'
                    : row.can_sync
                      ? 'text-accent hover:underline'
                      : 'text-textMuted hover:text-textPrimary'}"
                  aria-expanded={isExpanded}
                  data-testid="expand-agent-{row.id}"
                  onclick={() => toggleRow(row.id)}
                >
                  {#if isExpanded}
                    Expanded <ChevronDown size={12} />
                  {:else if row.global_changes.length > 0 || row.repo_changes.length > 0}
                    Review diff
                  {:else}
                    Details
                  {/if}
                </button>
              </td>
            </tr>

            {#if isExpanded}
              <tr class="bg-background/70" data-testid="agent-drawer-{row.id}">
                <td colspan="6" class="p-3 border-t border-edge/80">
                  <div class="grid gap-3 md:grid-cols-2">
                    <!-- Left Column: Global machine changes -->
                    <div
                      class="rounded-lg border border-edge bg-surfaceHover/30 p-2.5 space-y-2"
                      data-testid="global-diff-{row.id}"
                    >
                      <div class="flex items-center justify-between gap-2">
                        <label class="inline-flex items-center gap-1.5 text-textPrimary font-medium cursor-pointer">
                          <input
                            type="checkbox"
                            checked={rowGlobalIncluded}
                            disabled={row.global_changes.every((c) => c.blocked)}
                            onchange={(e) => {
                              includeGlobal = {
                                ...includeGlobal,
                                [row.id]: (e.currentTarget as HTMLInputElement).checked,
                              };
                            }}
                          />
                          <span>Global machine changes</span>
                        </label>
                        <span class="text-textMuted">
                          {row.global_changes.length} {row.global_changes.length === 1 ? "item" : "items"}
                        </span>
                      </div>
                      {#if row.global_changes.length === 0}
                        <p class="text-textMuted">No global machine changes pending.</p>
                      {:else}
                        <div class="space-y-1.5">
                          {#each row.global_changes as change (change.id)}
                            <div class="rounded border border-edge/60 bg-background/80 px-2 py-1.5 space-y-1">
                              <div class="flex items-center justify-between gap-2">
                                <span class="font-mono text-textPrimary break-all">{change.target}</span>
                                <span class="font-mono shrink-0 {diffBadgeClass(change.badge)}">
                                  {change.badge}
                                </span>
                              </div>
                              <p class="text-textMuted leading-snug">{change.detail}</p>
                              {#if change.commands.length > 0}
                                <div class="flex items-start gap-1.5 pt-0.5">
                                  <code class="font-mono text-textPrimary flex-1 break-all whitespace-pre-wrap">
                                    {change.commands.join("\n")}
                                  </code>
                                  <button
                                    type="button"
                                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                                    data-size="sm"
                                    onclick={() => void flashCopy(change.id, change.commands.join("\n"))}
                                  >
                                    <Clipboard size={10} />
                                    {copiedKey === change.id ? "Copied" : "Copy"}
                                  </button>
                                </div>
                              {/if}
                            </div>
                          {/each}
                        </div>
                      {/if}
                    </div>

                    <!-- Right Column: Repository changes -->
                    <div
                      class="rounded-lg border border-edge bg-surfaceHover/30 p-2.5 space-y-2"
                      data-testid="repo-diff-{row.id}"
                    >
                      <div class="flex items-center justify-between gap-2">
                        <label class="inline-flex items-center gap-1.5 text-textPrimary font-medium cursor-pointer">
                          <input
                            type="checkbox"
                            checked={rowRepoIncluded}
                            disabled={row.repo_changes.length === 0}
                            data-testid="toggle-repo-layer-{row.id}"
                            onchange={(e) => {
                              includeRepo = {
                                ...includeRepo,
                                [row.id]: (e.currentTarget as HTMLInputElement).checked,
                              };
                            }}
                          />
                          <span>Repository changes ({repoDisplayName})</span>
                        </label>
                        <span class="text-textMuted">
                          {row.repo_changes.length} {row.repo_changes.length === 1 ? "file" : "files"}
                        </span>
                      </div>
                      {#if !row.repo.applicable}
                        <p class="text-textMuted">Not applicable for {row.label}.</p>
                      {:else if !repoPath}
                        <p class="text-textMuted">Open a repository to preview repo-level DevMap integration.</p>
                      {:else if row.repo_changes.length === 0}
                        <p class="text-textMuted">Repository integration files are up to date.</p>
                      {:else}
                        <div class="space-y-1.5">
                          {#each row.repo_changes as change (change.id)}
                            <div class="rounded border border-edge/60 bg-background/80 px-2 py-1.5 space-y-0.5">
                              <div class="flex items-center justify-between gap-2">
                                <span class="font-mono text-textPrimary break-all">{change.target}</span>
                                <span class="font-mono shrink-0 {diffBadgeClass(change.badge)}">
                                  {change.badge}
                                </span>
                              </div>
                              <p class="text-textMuted leading-snug">{change.detail}</p>
                            </div>
                          {/each}
                        </div>
                      {/if}

                      {#if row.protected_files.length > 0}
                        <p class="text-textMuted leading-snug">
                          Left alone (user-authored): <span class="font-mono">{row.protected_files.join(", ")}</span>
                        </p>
                      {/if}
                    </div>
                  </div>

                  {#if row.notes.length > 0}
                    <div class="mt-2 space-y-0.5 text-textMuted">
                      {#each row.notes as note, i (`${row.id}:note:${i}`)}
                        <p>{note}</p>
                      {/each}
                    </div>
                  {/if}

                  {#if rowResults.length > 0}
                    <ul class="mt-2 space-y-0.5">
                      {#each rowResults as res (res.id)}
                        <li class={res.ok ? "text-ok" : "text-danger"}>
                          {res.ok ? "✓" : "✗"} {res.message}
                        </li>
                      {/each}
                    </ul>
                  {/if}

                  <!-- Drawer Footer -->
                  <div class="mt-2.5 pt-2 border-t border-edge/50 flex flex-wrap items-center justify-between gap-2">
                    <button
                      type="button"
                      class="text-accent hover:underline inline-flex items-center gap-1.5 font-medium cursor-pointer"
                      onclick={() => (manifestsDrawerOpen = !manifestsDrawerOpen)}
                    >
                      <Copy size={11} />
                      Copy setup prompt &amp; manifests
                    </button>
                    {#if row.can_sync}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        data-testid="apply-agent-{row.id}"
                        disabled={reconciling || !buildAgentSelection(row, rowGlobalIncluded, rowRepoIncluded)}
                        onclick={() => void applySingleAgent(row)}
                      >
                        {reconciling ? "Applying…" : `Apply ${row.label}`}
                      </button>
                    {/if}
                  </div>
                </td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  <!-- Compact Copy Setup Prompt & Manifests Drawer (air-gapped / custom CLAUDE_CONFIG_DIR) -->
  <div class="rounded-xl border border-edge bg-surfaceHover/20 overflow-hidden" data-testid="manifests-drawer">
    <button
      type="button"
      class="w-full flex items-center justify-between gap-2 px-3 py-2 text-left text-micro font-medium text-textPrimary hover:bg-surfaceHover/40 cursor-pointer"
      aria-expanded={manifestsDrawerOpen}
      data-testid="toggle-manifests-drawer"
      onclick={() => (manifestsDrawerOpen = !manifestsDrawerOpen)}
    >
      <span class="inline-flex items-center gap-1.5">
        {#if manifestsDrawerOpen}
          <ChevronDown size={12} />
        {:else}
          <ChevronRight size={12} />
        {/if}
        <Copy size={11} class="text-accent" />
        <span>Copy setup prompt &amp; manifests</span>
        <span class="text-textMuted font-normal">(air-gapped or custom CLAUDE_CONFIG_DIR)</span>
      </span>
    </button>

    {#if manifestsDrawerOpen}
      <div class="px-3 pb-3 pt-1 space-y-2.5 border-t border-edge/60 text-micro">
        <p class="text-textMuted leading-snug">
          Claude Code, Codex, Cursor, Antigravity, and OpenCode connect through the unified
          Waylode plugin package, which ships a manifest for each. Use these copy actions when
          working in an air-gapped shell or with a custom <code class="font-mono">CLAUDE_CONFIG_DIR</code>.
        </p>

        {#if mcpError}
          <div class="flex items-start gap-1.5 text-warn">
            <AlertTriangle size={12} class="shrink-0 mt-px" />
            <span>{mcpError}</span>
          </div>
        {:else if !mcpInfo}
          <p class="text-textMuted" data-testid="mcp-info-pending">Reading plugin info…</p>
        {:else}
          <div class="space-y-1.5 rounded-lg border border-edge bg-background/60 p-2.5">
            <div class="flex items-start gap-2">
              <Plug size={13} class="text-accent shrink-0 mt-0.5" />
              <div class="min-w-0 space-y-0.5">
                <div class="text-textPrimary text-meta font-medium">
                  {mcpInfo.server_name} · MCP {mcpInfo.protocol_version}
                </div>
                <div class="text-textMuted font-mono break-all">
                  <code class="font-mono">waylode-mcp</code>:
                  {#if mcpInfo.binary_found}
                    {mcpInfo.binary_path}
                  {:else}
                    {mcpInfo.binary_error}
                  {/if}
                </div>
                <div class="text-textMuted font-mono break-all" data-testid="hook-binary-status">
                  <code class="font-mono">waylode-hook</code>:
                  {#if mcpInfo.hook_found}
                    {mcpInfo.hook_path}
                  {:else}
                    not reachable. {mcpInfo.hook_error}
                  {/if}
                </div>
              </div>
            </div>

            {#if mcpInfo.hooks_config_json}
              <p class="text-textMuted" data-testid="hooks-version-floor">
                On Windows the copied safety hooks block a call when waylode-hook cannot start only on Claude Code 2.1.295 or later; older versions let it through.
              </p>
            {/if}

            {#if mcpInfo.tools.length > 0}
              <details class="pt-1">
                <summary class="cursor-pointer text-textMuted">
                  {mcpInfo.tools.length} tools (start with {FIRST_AGENT_TOOL})
                </summary>
                <ul class="mt-1 space-y-0.5 max-h-32 overflow-y-auto">
                  {#each mcpInfo.tools as tool, i (`${tool.name}#${i}`)}
                    <li class="font-mono text-textPrimary">
                      {tool.name}
                      <span class="text-textMuted font-sans"> — {tool.title}</span>
                    </li>
                  {/each}
                </ul>
              </details>
            {/if}
          </div>
        {/if}

        <div class="flex flex-wrap gap-1.5">
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!scan}
            onclick={() => {
              if (!scan) return;
              const windows = typeof navigator !== "undefined" && /Win/i.test(navigator.platform);
              void flashCopy("setup-prompt", buildHubSetupPrompt(scan, windows));
            }}
          >
            {#if copiedKey === "setup-prompt"}<Check size={10} />{:else}<Clipboard size={10} />{/if}
            Copy setup prompt
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.plugin_manifest_json}
            onclick={() => void flashCopy("plugin", mcpInfo?.plugin_manifest_json ?? "")}
          >
            {#if copiedKey === "plugin"}<Check size={10} />{:else}<Copy size={10} />{/if}
            .codex-plugin/plugin.json
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.mcp_config_json}
            onclick={() => void flashCopy("mcp", mcpInfo?.mcp_config_json ?? "")}
          >
            {#if copiedKey === "mcp"}<Check size={10} />{:else}<Copy size={10} />{/if}
            .mcp.json
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.hooks_config_json}
            onclick={() => void flashCopy("hooks", mcpInfo?.hooks_config_json ?? "")}
          >
            {#if copiedKey === "hooks"}<Check size={10} />{:else}<Copy size={10} />{/if}
            hooks.json
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.binary_found}
            onclick={() => void flashCopy("cursor", buildHostMcpConfig("cursor", mcpInfo?.binary_path ?? ""))}
          >
            {#if copiedKey === "cursor"}<Check size={10} />{:else}<Copy size={10} />{/if}
            Cursor mcp.json
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.binary_found}
            onclick={() => void flashCopy("antigravity", buildHostMcpConfig("antigravity", mcpInfo?.binary_path ?? ""))}
          >
            {#if copiedKey === "antigravity"}<Check size={10} />{:else}<Copy size={10} />{/if}
            Antigravity MCP config
          </button>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            disabled={!mcpInfo?.binary_found}
            onclick={() => void flashCopy("opencode", buildHostMcpConfig("opencode", mcpInfo?.binary_path ?? ""))}
          >
            {#if copiedKey === "opencode"}<Check size={10} />{:else}<Copy size={10} />{/if}
            OpenCode opencode.json
          </button>
        </div>
      </div>
    {/if}
  </div>
</div>
