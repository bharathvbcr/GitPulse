<script lang="ts">
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    BookOpen,
    Check,
    Cpu,
    FileCode2,
    History,
    Plug,
    Plus,
    RefreshCw,
    Shield,
    ShieldCheck,
    SlidersHorizontal,
    Sparkles,
    Terminal,
  } from "@lucide/svelte";
  import {
    getTurnCheckpoints,
    listPromptLibrary,
    listRuleFiles,
    previewHostSync,
    saveTurnCheckpoints,
    type BuiltinPromptInfo,
    type CustomPromptTemplate,
    type HostSyncReport,
    type RuleFileEntry,
  } from "../../agentConfig/client";
  import { repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";
  import AgentIntegrationPanel from "../AgentIntegrationPanel.svelte";
  import AgentModelSettings from "../AgentModelSettings.svelte";
  import AgentSettingSourcesSetting from "../AgentSettingSourcesSetting.svelte";
  import Checkbox from "../Checkbox.svelte";
  import CustomLaunchersEditor from "../settings/CustomLaunchersEditor.svelte";
  import HostSyncPanel from "./HostSyncPanel.svelte";
  import McpGatesPanel from "./McpGatesPanel.svelte";
  import PromptLibraryPanel from "./PromptLibraryPanel.svelte";
  import RuleFileEditor from "./RuleFileEditor.svelte";

  let { active = true }: { active?: boolean } = $props();

  type Selection =
    | { group: "config"; item: "models" | "sources" | "launchers" | "checkpoints" }
    | { group: "rules"; item: "file"; relPath: string }
    | { group: "rules"; item: "devmap" }
    | { group: "mcp"; item: "gates" | "host-sync" }
    | { group: "prompts"; item: string };

  let selection = $state<Selection>({ group: "config", item: "models" });

  // Host sync status bar state
  let syncReport = $state<HostSyncReport | null>(null);
  let syncLoading = $state(false);
  let syncError = $state<string | null>(null);

  // Turn checkpoints state (disabled by default)
  let turnCheckpointsEnabled = $state(false);
  let checkpointsLoading = $state(false);
  let checkpointsSaving = $state(false);
  let checkpointsError = $state<string | null>(null);
  let checkpointsNotice = $state<string | null>(null);

  // Project rules inventory
  let ruleFiles = $state<RuleFileEntry[]>([
    {
      rel_path: "CLAUDE.md",
      label: "CLAUDE.md",
      host_hint: "Claude Code",
      exists: false,
      protected: false,
      devmap_managed: false,
      size_bytes: 0,
      backups: [],
    },
    {
      rel_path: "AGENTS.md",
      label: "AGENTS.md",
      host_hint: "Codex / Shared",
      exists: false,
      protected: false,
      devmap_managed: false,
      size_bytes: 0,
      backups: [],
    },
    {
      rel_path: ".cursor/rules/devmap.mdc",
      label: "devmap.mdc",
      host_hint: "Cursor",
      exists: false,
      protected: false,
      devmap_managed: false,
      size_bytes: 0,
      backups: [],
    },
  ]);

  // Prompt library inventory
  let builtinPrompts = $state<BuiltinPromptInfo[]>([]);
  let customPrompts = $state<CustomPromptTemplate[]>([]);

  const repoPath = $derived($repoStore.currentPath);
  let lastScannedRepo = $state<string | null | undefined>(undefined);
  let initialized = false;

  async function refreshSync(path: string | null) {
    syncLoading = true;
    syncError = null;
    try {
      syncReport = await previewHostSync(path);
    } catch (err) {
      syncError = formatError(err);
    } finally {
      syncLoading = false;
    }
  }

  async function refreshRuleFiles(path: string | null) {
    if (!path) return;
    try {
      ruleFiles = await listRuleFiles(path);
    } catch {
      // Keep default inventory entries if repo scan is unavailable
    }
  }

  async function loadInitial() {
    initialized = true;
    checkpointsLoading = true;
    try {
      const [cp, prompts] = await Promise.all([
        getTurnCheckpoints().catch(() => ({ enabled: false })),
        listPromptLibrary().catch(() => ({ builtin: [], custom: [] })),
      ]);
      turnCheckpointsEnabled = cp.enabled;
      builtinPrompts = prompts.builtin;
      customPrompts = prompts.custom;
    } finally {
      checkpointsLoading = false;
    }
  }

  onMount(() => {
    if (active && !initialized) void loadInitial();
  });

  $effect(() => {
    if (!active) return;
    if (!initialized) void loadInitial();
    const path = repoPath;
    if (path !== lastScannedRepo) {
      lastScannedRepo = path;
      void refreshSync(path);
      void refreshRuleFiles(path);
    }
  });

  async function handleToggleCheckpoints(enabled: boolean) {
    if (checkpointsSaving) return;
    checkpointsSaving = true;
    checkpointsError = null;
    checkpointsNotice = null;
    try {
      const saved = await saveTurnCheckpoints(enabled);
      turnCheckpointsEnabled = saved.enabled;
      checkpointsNotice = saved.enabled
        ? "Turn checkpoints enabled in tools.json. Agent hooks will snapshot the worktree at turn boundaries."
        : "Turn checkpoints disabled in tools.json.";
    } catch (err) {
      checkpointsError = formatError(err);
    } finally {
      checkpointsSaving = false;
    }
  }

  function navItemClass(isActive: boolean): string {
    return isActive
      ? "w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg text-left text-meta font-medium bg-accent/15 text-textPrimary"
      : "w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg text-left text-meta text-textMuted hover:text-textPrimary hover:bg-surfaceHover/50";
  }
</script>

<div
  class="flex-1 flex flex-col min-h-0 min-w-0 bg-background"
  data-testid="agent-config-workspace"
>
  <!-- Top Host Sync Status Bar -->
  <header
    class="shrink-0 bg-surface/60 px-4 py-2.5 flex items-center justify-between gap-3 flex-wrap"
    data-testid="agent-config-sync-bar"
  >
    <div class="flex items-center gap-2.5 min-w-0 flex-wrap">
      <div class="flex items-center gap-1.5 text-sm font-semibold text-textPrimary">
        <SlidersHorizontal size={15} class="text-accent" />
        <span>Agent Config</span>
      </div>
      <span class="text-textMuted text-micro" aria-hidden="true">|</span>
      {#if syncLoading && !syncReport}
        <span class="text-micro text-textMuted">Checking host configs…</span>
      {:else if syncError}
        <span class="text-micro text-warn flex items-center gap-1">
          <AlertTriangle size={12} />
          {syncError}
        </span>
      {:else if syncReport}
        <div class="flex items-center gap-1.5 flex-wrap">
          {#each syncReport.targets as target (target.id)}
            <button
              type="button"
              class="gp-chip cursor-pointer"
              data-tone={target.status === "in_sync"
                ? "ok"
                : target.status === "unreadable"
                  ? "danger"
                  : "warn"}
              onclick={() => (selection = { group: "mcp", item: "host-sync" })}
              title={`${target.label}: ${target.detail}`}
            >
              {#if target.status === "in_sync"}
                <Check size={10} />
              {:else}
                <AlertTriangle size={10} />
              {/if}
              <span>{target.host}</span>
            </button>
          {/each}
        </div>
      {/if}
    </div>

    <div class="flex items-center gap-2">
      {#if syncReport && syncReport.drifted_count > 0}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          onclick={() => (selection = { group: "mcp", item: "host-sync" })}
          data-testid="sync-bar-review-btn"
        >
          <Plug size={11} />
          <span>Review {syncReport.drifted_count} Host Diff{syncReport.drifted_count === 1 ? "" : "s"}</span>
        </button>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={syncLoading}
        onclick={() => void refreshSync(repoPath)}
      >
        <RefreshCw size={11} class={syncLoading ? "animate-spin" : ""} />
        <span>Rescan Hosts</span>
      </button>
    </div>
  </header>

  <!-- Main Body: Left Inventory Tree + Right Split Workspace -->
  <div class="flex-1 flex min-h-0 min-w-0">
    <!-- Left 4-group Inventory Tree -->
    <aside
      class="w-64 shrink-0 bg-surface/40 overflow-y-auto p-3 flex flex-col gap-4"
      aria-label="Agent Config inventory"
      data-testid="agent-config-inventory"
    >
      <!-- Group 1: Agent Config -->
      <section class="flex flex-col gap-1" data-testid="inventory-group-config">
        <h3 class="gp-label px-2">Agent Config</h3>
        <button
          type="button"
          class={navItemClass(selection.group === "config" && selection.item === "models")}
          onclick={() => (selection = { group: "config", item: "models" })}
          data-testid="nav-config-models"
        >
          <span class="flex items-center gap-2 truncate"><Cpu size={13} />Models &amp; Efforts</span>
        </button>
        <button
          type="button"
          class={navItemClass(selection.group === "config" && selection.item === "sources")}
          onclick={() => (selection = { group: "config", item: "sources" })}
          data-testid="nav-config-sources"
        >
          <span class="flex items-center gap-2 truncate"><SlidersHorizontal size={13} />Setting Sources</span>
        </button>
        <button
          type="button"
          class={navItemClass(selection.group === "config" && selection.item === "launchers")}
          onclick={() => (selection = { group: "config", item: "launchers" })}
          data-testid="nav-config-launchers"
        >
          <span class="flex items-center gap-2 truncate"><Terminal size={13} />Custom Launchers</span>
        </button>
        <button
          type="button"
          class={navItemClass(selection.group === "config" && selection.item === "checkpoints")}
          onclick={() => (selection = { group: "config", item: "checkpoints" })}
          data-testid="nav-config-checkpoints"
        >
          <span class="flex items-center gap-2 truncate"><History size={13} />Turn Checkpoints</span>
          <span class="gp-chip" data-tone={turnCheckpointsEnabled ? "ok" : "neutral"}>
            {turnCheckpointsEnabled ? "On" : "Off"}
          </span>
        </button>
      </section>

      <!-- Group 2: Repository Rules -->
      <section class="flex flex-col gap-1" data-testid="inventory-group-rules">
        <h3 class="gp-label px-2">Repository Rules</h3>
        {#each ruleFiles as file (file.rel_path)}
          <button
            type="button"
            class={navItemClass(
              selection.group === "rules" &&
                selection.item === "file" &&
                selection.relPath === file.rel_path,
            )}
            onclick={() =>
              (selection = { group: "rules", item: "file", relPath: file.rel_path })}
            data-testid={`nav-rule-${file.rel_path}`}
          >
            <span class="flex items-center gap-2 truncate font-mono text-xs">
              <FileCode2 size={13} class="shrink-0" />
              <span class="truncate">{file.label}</span>
            </span>
            {#if file.protected}
              <Shield size={11} class="text-ok shrink-0" aria-label="Protected user-authored file" />
            {/if}
          </button>
        {/each}
        <button
          type="button"
          class={navItemClass(selection.group === "rules" && selection.item === "devmap")}
          onclick={() => (selection = { group: "rules", item: "devmap" })}
          data-testid="nav-rule-devmap"
        >
          <span class="flex items-center gap-2 truncate"><Sparkles size={13} />DevMap Guides</span>
        </button>
      </section>

      <!-- Group 3: MCP Servers & Gates -->
      <section class="flex flex-col gap-1" data-testid="inventory-group-mcp">
        <h3 class="gp-label px-2">MCP Servers &amp; Gates</h3>
        <button
          type="button"
          class={navItemClass(selection.group === "mcp" && selection.item === "gates")}
          onclick={() => (selection = { group: "mcp", item: "gates" })}
          data-testid="nav-mcp-gates"
        >
          <span class="flex items-center gap-2 truncate"><ShieldCheck size={13} />Tool Family Gates</span>
          <span class="gp-chip" data-tone="neutral">7</span>
        </button>
        <button
          type="button"
          class={navItemClass(selection.group === "mcp" && selection.item === "host-sync")}
          onclick={() => (selection = { group: "mcp", item: "host-sync" })}
          data-testid="nav-mcp-host-sync"
        >
          <span class="flex items-center gap-2 truncate"><Plug size={13} />Host Sync &amp; MCPs</span>
          {#if syncReport && syncReport.drifted_count > 0}
            <span class="gp-chip" data-tone="warn">{syncReport.drifted_count}</span>
          {/if}
        </button>
      </section>

      <!-- Group 4: Prompt Library -->
      <section class="flex flex-col gap-1" data-testid="inventory-group-prompts">
        <div class="flex items-center justify-between px-2">
          <h3 class="gp-label">Prompt Library</h3>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="New custom prompt"
            onclick={() => (selection = { group: "prompts", item: "__new__" })}
          >
            <Plus size={11} />
          </button>
        </div>
        {#each builtinPrompts as prompt (prompt.name)}
          <button
            type="button"
            class={navItemClass(selection.group === "prompts" && selection.item === prompt.name)}
            onclick={() => (selection = { group: "prompts", item: prompt.name })}
            data-testid={`nav-prompt-${prompt.name}`}
          >
            <span class="flex items-center gap-2 truncate">
              <BookOpen size={12} class="shrink-0" />
              <span class="truncate">{prompt.title}</span>
            </span>
          </button>
        {/each}
        {#each customPrompts as prompt (prompt.name)}
          <button
            type="button"
            class={navItemClass(selection.group === "prompts" && selection.item === prompt.name)}
            onclick={() => (selection = { group: "prompts", item: prompt.name })}
            data-testid={`nav-prompt-${prompt.name}`}
          >
            <span class="flex items-center gap-2 truncate">
              <BookOpen size={12} class="text-accent shrink-0" />
              <span class="truncate">{prompt.title}</span>
            </span>
            <span class="gp-chip" data-tone="accent">Custom</span>
          </button>
        {/each}
      </section>
    </aside>

    <!-- Right Detail / Split Workspace -->
    <main class="flex-1 min-w-0 min-h-0 overflow-y-auto p-5">
      {#if selection.group === "config"}
        <div class="max-w-4xl flex flex-col gap-4">
          {#if selection.item === "models"}
            <section class="gp-card p-4 bg-surface">
              <AgentModelSettings {active} />
            </section>
          {:else if selection.item === "sources"}
            <section class="gp-card p-4 bg-surface">
              <AgentSettingSourcesSetting {active} />
            </section>
          {:else if selection.item === "launchers"}
            <section class="gp-card p-4 bg-surface">
              <CustomLaunchersEditor {active} />
            </section>
          {:else if selection.item === "checkpoints"}
            <section class="gp-card p-4 bg-surface flex flex-col gap-3" data-testid="turn-checkpoints-card">
              <div class="flex items-start justify-between gap-3">
                <div>
                  <h2 class="text-sm font-semibold text-textPrimary flex items-center gap-1.5">
                    <History size={15} class="text-accent" />
                    <span>Turn Checkpoints</span>
                  </h2>
                  <p class="text-micro text-textMuted mt-1 leading-relaxed">
                    When enabled, Waylode agent hooks record a git checkpoint commit under
                    <code class="font-mono">refs/gitpulse/turns/</code> at each agent turn boundary so you can
                    diff or restore any turn. Disabled by default because checkpointing hashes worktree files.
                  </p>
                </div>
                <Checkbox
                  label={turnCheckpointsEnabled ? "Enabled" : "Disabled"}
                  ariaLabel="Enable turn checkpoints"
                  testId="turn-checkpoints-toggle"
                  disabled={checkpointsLoading || checkpointsSaving}
                  checked={turnCheckpointsEnabled}
                  onchange={(checked) => void handleToggleCheckpoints(checked)}
                />
              </div>
              {#if checkpointsError}
                <div class="gp-notice text-micro" data-tone="danger" role="alert">{checkpointsError}</div>
              {/if}
              {#if checkpointsNotice}
                <div class="gp-notice text-micro" data-tone="ok" role="status">{checkpointsNotice}</div>
              {/if}
            </section>
          {/if}
        </div>
      {:else if selection.group === "rules"}
        {#if selection.item === "file"}
          <RuleFileEditor
            {repoPath}
            relPath={selection.relPath}
            onSaved={() => void refreshRuleFiles(repoPath)}
          />
        {:else}
          <div class="max-w-3xl gp-card p-4 bg-surface">
            <AgentIntegrationPanel {repoPath} />
          </div>
        {/if}
      {:else if selection.group === "mcp"}
        {#if selection.item === "gates"}
          <div class="max-w-4xl">
            <McpGatesPanel {active} />
          </div>
        {:else}
          <HostSyncPanel
            report={syncReport}
            loading={syncLoading}
            {repoPath}
            onRefresh={() => void refreshSync(repoPath)}
            onReportUpdated={(next) => (syncReport = next)}
          />
        {/if}
      {:else if selection.group === "prompts"}
        <PromptLibraryPanel
          {active}
          selectedName={selection.item}
          onSelect={(name) => (selection = { group: "prompts", item: name })}
          onLibraryChanged={(b, c) => {
            builtinPrompts = b;
            customPrompts = c;
          }}
        />
      {/if}
    </main>
  </div>
</div>
