<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    AlertTriangle,
    ArrowLeft,
    ArrowRight,
    Check,
    CheckCircle2,
    FolderGit2,
    Plug,
    RefreshCw,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import {
    applyWorkspaceImport,
    planWorkspaceImport,
    previewWorkspaceImport,
    type ConflictResolution,
    type ImportedMcpEntry,
    type ImportedRepoEntry,
    type ImportTargetKind,
    type WorkspaceImportApplyResult,
    type WorkspaceImportPlan,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    batchOpenImportedRepos,
    buildConflictChoices,
    buildDefaultConflictResolutions,
    conflictResolutionKey,
    DEFAULT_SELECTED_TARGETS,
    groupImportedRepos,
    IMPORT_TARGET_OPTIONS,
    mcpSelectionKey,
  } from "../../settings/workspaceImportModel";
  import { repoStore } from "../../stores/repoStore";
  import Checkbox from "../Checkbox.svelte";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";

  type WizardStep = 1 | 2 | 3;

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let step = $state<WizardStep>(1);
  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let planning = $state(false);
  let applying = $state(false);
  let error = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let selectedRepoPaths = $state<string[]>([]);
  let selectedMcpKeys = $state<string[]>([]);
  let selectedTargets = $state<ImportTargetKind[]>([...DEFAULT_SELECTED_TARGETS]);
  let plan = $state<WorkspaceImportPlan | null>(null);
  let conflictResolutions = $state<Record<string, ConflictResolution>>({});
  let applyResult = $state<WorkspaceImportApplyResult | null>(null);
  let openedRepoSummary = $state<{ opened: number; failed: string[] } | null>(null);

  const groupedRepos = $derived(groupImportedRepos(preview?.repositories ?? []));
  const selectedRepos = $derived<ImportedRepoEntry[]>(
    (preview?.repositories ?? []).filter(
      (repo) => repo.exists && selectedRepoPaths.includes(repo.path),
    ),
  );
  const selectedMcps = $derived<ImportedMcpEntry[]>(
    (preview?.mcp_servers ?? []).filter((mcp) => selectedMcpKeys.includes(mcpSelectionKey(mcp))),
  );
  const canProceedToPlan = $derived(
    selectedRepos.length > 0 || (selectedMcps.length > 0 && selectedTargets.length > 0),
  );

  function resetSelectionsFromPreview(next: WorkspaceImportPreview) {
    selectedRepoPaths = next.repositories.filter((r) => r.exists).map((r) => r.path);
    selectedMcpKeys = next.mcp_servers.map((m) => mcpSelectionKey(m));
    plan = null;
    conflictResolutions = {};
    applyResult = null;
    openedRepoSummary = null;
  }

  async function scan() {
    loading = true;
    error = null;
    try {
      const next = await previewWorkspaceImport(sourceKind || null, customPath || null);
      preview = next;
      resetSelectionsFromPreview(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !preview && !loading) void scan();
  });

  function toggleRepo(path: string) {
    if (selectedRepoPaths.includes(path)) {
      selectedRepoPaths = selectedRepoPaths.filter((p) => p !== path);
    } else {
      selectedRepoPaths = [...selectedRepoPaths, path];
    }
  }

  function toggleMcp(key: string) {
    if (selectedMcpKeys.includes(key)) {
      selectedMcpKeys = selectedMcpKeys.filter((k) => k !== key);
    } else {
      selectedMcpKeys = [...selectedMcpKeys, key];
    }
  }

  function toggleTarget(target: ImportTargetKind) {
    if (selectedTargets.includes(target)) {
      selectedTargets = selectedTargets.filter((t) => t !== target);
    } else {
      selectedTargets = [...selectedTargets, target];
    }
  }

  async function enterReviewStep() {
    error = null;
    applyResult = null;
    openedRepoSummary = null;
    if (selectedMcps.length > 0 && selectedTargets.length > 0) {
      planning = true;
      try {
        const dryRun = await planWorkspaceImport({
          mcp_servers: selectedMcps,
          targets: selectedTargets,
        });
        plan = dryRun;
        conflictResolutions = buildDefaultConflictResolutions(dryRun);
        step = 3;
      } catch (err) {
        error = formatError(err);
      } finally {
        planning = false;
      }
    } else {
      plan = { targets: [], warnings: [] };
      conflictResolutions = {};
      step = 3;
    }
  }

  function setConflictResolution(key: string, value: ConflictResolution) {
    conflictResolutions = { ...conflictResolutions, [key]: value };
  }

  async function applyMigration() {
    applying = true;
    error = null;
    try {
      if (selectedMcps.length > 0 && selectedTargets.length > 0 && plan) {
        const resolutions = buildConflictChoices(plan, conflictResolutions);
        applyResult = await applyWorkspaceImport({
          mcp_servers: selectedMcps,
          targets: selectedTargets,
          resolutions,
        });
      } else {
        applyResult = { targets: [], warnings: [] };
      }

      if (selectedRepos.length > 0) {
        openedRepoSummary = await batchOpenImportedRepos(selectedRepos, repoStore);
      } else {
        openedRepoSummary = { opened: 0, failed: [] };
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      applying = false;
    }
  }

  function handleClose() {
    step = 1;
    plan = null;
    applyResult = null;
    openedRepoSummary = null;
    error = null;
    onClose?.();
  }
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="workspace-importer-title"
      class="gp-card w-full max-w-2xl max-h-[84vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40 shrink-0">
        <div class="min-w-0">
          <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary truncate">
            Import from Cursor / VS Code / GitKraken / Conductor
          </h2>
          <nav
            aria-label="Migration steps"
            class="flex items-center gap-2 mt-1.5 text-micro"
            data-testid="workspace-import-steps"
          >
            <span
              class="gp-chip"
              data-tone={step === 1 ? "accent" : "neutral"}
              data-testid="wizard-step-1"
            >
              1. Sources
            </span>
            <span class="text-textMuted">→</span>
            <span
              class="gp-chip"
              data-tone={step === 2 ? "accent" : "neutral"}
              data-testid="wizard-step-2"
            >
              2. Select items
            </span>
            <span class="text-textMuted">→</span>
            <span
              class="gp-chip"
              data-tone={step === 3 ? "accent" : "neutral"}
              data-testid="wizard-step-3"
            >
              3. Review plan
            </span>
          </nav>
        </div>
        <button type="button" class="gp-icon-btn shrink-0" aria-label="Close" onclick={handleClose}>
          <X size={14} />
        </button>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}

        {#if step === 1}
          <div class="flex flex-col gap-3" data-testid="wizard-pane-sources">
            <p class="text-meta text-textMuted">
              Scan local editor and agent configurations read-only. Nothing on disk is changed until you confirm the dry-run plan on Step 3.
            </p>
            <div class="flex items-center gap-2 flex-wrap">
              <select class="gp-select" bind:value={sourceKind} aria-label="Import source">
                <option value="">All sources</option>
                <option value="cursor">Cursor</option>
                <option value="vscode">VS Code (.code-workspace)</option>
                <option value="gitkraken">GitKraken</option>
                <option value="claude">Claude Code MCP</option>
                <option value="codex">Codex MCP</option>
                <option value="conductor">Conductor</option>
              </select>
              <input
                type="text"
                class="gp-field flex-1"
                placeholder="Optional .code-workspace, conductor.json, or config path"
                bind:value={customPath}
                aria-label="Custom workspace file path"
              />
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={loading}
                onclick={() => void scan()}
                data-testid="workspace-import-scan-btn"
              >
                <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
                <span>Preview</span>
              </button>
            </div>

            {#if preview}
              {#if preview.warnings.length > 0}
                <div class="gp-notice text-micro" data-tone="warn">
                  {preview.warnings.join(" · ")}
                </div>
              {/if}

              <div class="gp-card p-3 bg-background/40 flex flex-col gap-2">
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <span class="gp-label">Scan summary</span>
                  <div class="flex items-center gap-2">
                    <span class="gp-chip" data-tone="neutral">
                      {preview.repositories.length} repositories
                    </span>
                    <span class="gp-chip" data-tone="neutral">
                      {preview.mcp_servers.length} MCP servers
                    </span>
                  </div>
                </div>
                <div class="text-micro text-textMuted font-mono break-all">
                  Scanned: {preview.scanned_sources.join(", ") || "default locations"}
                </div>
              </div>
            {/if}
          </div>
        {:else if step === 2 && preview}
          <div class="flex flex-col gap-4" data-testid="wizard-pane-select">
            <div class="flex flex-col gap-2">
              <div class="flex items-center justify-between gap-2">
                <h3 class="gp-label">
                  Repositories ({selectedRepos.length} / {preview.repositories.length})
                </h3>
                {#if preview.repositories.length > 0}
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() =>
                        (selectedRepoPaths = preview?.repositories
                          .filter((r) => r.exists)
                          .map((r) => r.path) ?? [])}
                    >
                      Select all
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (selectedRepoPaths = [])}
                    >
                      Clear
                    </button>
                  </div>
                {/if}
              </div>

              {#if preview.repositories.length === 0}
                <p class="text-meta text-textMuted">No repositories discovered.</p>
              {:else}
                <div class="flex flex-col gap-2.5 max-h-48 overflow-y-auto pr-1">
                  {#each groupedRepos as bucket (bucket.label)}
                    <div class="flex flex-col gap-1" data-testid="imported-repo-group">
                      <div class="text-micro font-medium text-textMuted px-1">
                        {bucket.label} ({bucket.repos.length})
                      </div>
                      {#each bucket.repos as repo (`${repo.source}:${repo.path}`)}
                        <div
                          class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                          data-testid="imported-repo-row"
                        >
                          <div class="flex items-center gap-2 min-w-0">
                            <Checkbox
                              checked={selectedRepoPaths.includes(repo.path)}
                              disabled={!repo.exists}
                              ariaLabel="Select repository {repo.name}"
                              onchange={() => toggleRepo(repo.path)}
                            />
                            <div class="min-w-0">
                              <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                                <FolderGit2 size={12} class="text-accent shrink-0" />
                                <span class="truncate">{repo.name}</span>
                                <span class="gp-chip" data-tone="neutral">{repo.source}</span>
                              </div>
                              <div class="text-micro text-textMuted font-mono truncate">
                                {repo.path}
                              </div>
                            </div>
                          </div>
                          {#if !repo.exists}
                            <span class="gp-chip shrink-0" data-tone="warn">Missing</span>
                          {/if}
                        </div>
                      {/each}
                    </div>
                  {/each}
                </div>
              {/if}
            </div>

            <div class="flex flex-col gap-2">
              <div class="flex items-center justify-between gap-2">
                <h3 class="gp-label">
                  MCP Servers ({selectedMcps.length} / {preview.mcp_servers.length})
                </h3>
                {#if preview.mcp_servers.length > 0}
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() =>
                        (selectedMcpKeys = preview?.mcp_servers.map((m) => mcpSelectionKey(m)) ?? [])}
                    >
                      Select all
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (selectedMcpKeys = [])}
                    >
                      Clear
                    </button>
                  </div>
                {/if}
              </div>

              {#if preview.mcp_servers.length === 0}
                <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
              {:else}
                <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto pr-1">
                  {#each preview.mcp_servers as mcp (mcpSelectionKey(mcp))}
                    {@const key = mcpSelectionKey(mcp)}
                    <li class="gp-card p-2 bg-background/40" data-testid="imported-mcp-row">
                      <div class="flex items-center gap-2 min-w-0">
                        <Checkbox
                          checked={selectedMcpKeys.includes(key)}
                          ariaLabel="Select MCP server {mcp.name}"
                          onchange={() => toggleMcp(key)}
                        />
                        <div class="min-w-0 flex-1">
                          <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                            <Plug size={12} class="text-accent shrink-0" />
                            <span>{mcp.name}</span>
                            <span class="gp-chip" data-tone="neutral">{mcp.source}</span>
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {mcp.command} {mcp.args.join(" ")}
                          </div>
                        </div>
                      </div>
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>

            <div class="flex flex-col gap-2">
              <h3 class="gp-label">Target Agent Configs</h3>
              <div class="grid grid-cols-2 gap-2" data-testid="mcp-target-list">
                {#each IMPORT_TARGET_OPTIONS as target (target.id)}
                  <div class="gp-card p-2.5 bg-background/40 flex items-center gap-2">
                    <Checkbox
                      checked={selectedTargets.includes(target.id)}
                      ariaLabel="Sync MCP servers to {target.label}"
                      testId="target-checkbox-{target.id}"
                      onchange={() => toggleTarget(target.id)}
                    />
                    <div class="min-w-0">
                      <div class="text-xs font-medium text-textPrimary">{target.label}</div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {target.pathHint}
                      </div>
                    </div>
                  </div>
                {/each}
              </div>
            </div>
          </div>
        {:else if step === 3}
          <div class="flex flex-col gap-3" data-testid="wizard-pane-review">
            {#if applyResult && openedRepoSummary}
              <div class="gp-notice text-meta flex items-center gap-2" data-tone="ok" data-testid="migration-complete-banner">
                <CheckCircle2 size={14} class="shrink-0" />
                <span>
                  Migration complete. Opened {openedRepoSummary.opened} {openedRepoSummary.opened === 1 ? "repository" : "repositories"}.
                </span>
              </div>

              {#if applyResult.warnings.length > 0}
                <div class="gp-notice text-micro" data-tone="warn">
                  {applyResult.warnings.join(" · ")}
                </div>
              {/if}

              {#if openedRepoSummary.failed.length > 0}
                <div class="gp-notice text-micro" data-tone="warn">
                  Couldn't open: {openedRepoSummary.failed.join(", ")}
                </div>
              {/if}

              {#each applyResult.targets as targetRes (targetRes.target)}
                <div class="gp-card p-3 bg-background/40 flex flex-col gap-1.5">
                  <div class="flex items-center justify-between gap-2 flex-wrap">
                    <span class="text-xs font-medium text-textPrimary">{targetRes.target_label}</span>
                    <span class="text-micro font-mono text-textMuted truncate">{targetRes.config_path}</span>
                  </div>
                  {#if targetRes.warning}
                    <div class="text-micro text-warning">{targetRes.warning}</div>
                  {:else}
                    <div class="flex items-center gap-1.5 flex-wrap text-micro">
                      {#if targetRes.added.length > 0}
                        <span class="gp-chip" data-tone="ok">Added: {targetRes.added.join(", ")}</span>
                      {/if}
                      {#if targetRes.renamed.length > 0}
                        <span class="gp-chip" data-tone="accent">Renamed: {targetRes.renamed.join(", ")}</span>
                      {/if}
                      {#if targetRes.overwritten.length > 0}
                        <span class="gp-chip" data-tone="warn">Overwritten: {targetRes.overwritten.join(", ")}</span>
                      {/if}
                      {#if targetRes.skipped.length > 0}
                        <span class="gp-chip" data-tone="neutral">Skipped: {targetRes.skipped.join(", ")}</span>
                      {/if}
                    </div>
                  {/if}
                  {#if targetRes.backup_path}
                    <div class="text-micro text-textMuted font-mono truncate">
                      Backup: {targetRes.backup_path}
                    </div>
                  {/if}
                </div>
              {/each}
            {:else}
              {#if selectedRepos.length > 0}
                <div class="gp-card p-3 bg-background/40 flex flex-col gap-1.5">
                  <div class="flex items-center justify-between gap-2">
                    <span class="gp-label">Repositories to open ({selectedRepos.length})</span>
                    <span class="gp-chip" data-tone="neutral">
                      <ShieldCheck size={11} />
                      <span>Trust gated</span>
                    </span>
                  </div>
                  <p class="text-micro text-textMuted">
                    Untrusted repositories stay inert until you click Trust and Open.
                  </p>
                  <ul class="flex flex-col gap-1 max-h-28 overflow-y-auto">
                    {#each selectedRepos as repo (repo.path)}
                      <li class="text-micro flex items-center justify-between gap-2">
                        <span class="text-textPrimary truncate">{repo.name}</span>
                        <span class="flex items-center gap-1.5 shrink-0">
                          {#if repo.group}
                            <span class="gp-chip" data-tone="neutral">{repo.group}</span>
                          {/if}
                          <span class="font-mono text-textMuted truncate max-w-xs">{repo.path}</span>
                        </span>
                      </li>
                    {/each}
                  </ul>
                </div>
              {/if}

              {#if plan && plan.warnings.length > 0}
                <div class="gp-notice text-micro" data-tone="warn">
                  {plan.warnings.join(" · ")}
                </div>
              {/if}

              {#if plan && plan.targets.length > 0}
                <div class="flex flex-col gap-2">
                  <h3 class="gp-label">Dry-run MCP config plan</h3>
                  {#each plan.targets as targetPlan (targetPlan.target)}
                    <div
                      class="gp-card p-3 bg-background/40 flex flex-col gap-2"
                      data-testid="plan-target-{targetPlan.target}"
                    >
                      <div class="flex items-center justify-between gap-2 flex-wrap">
                        <div class="min-w-0">
                          <div class="text-xs font-medium text-textPrimary">
                            {targetPlan.target_label}
                          </div>
                          <div class="text-micro font-mono text-textMuted break-all">
                            {targetPlan.config_path}
                          </div>
                        </div>
                        {#if targetPlan.blocked}
                          <span class="gp-chip" data-tone="danger">Blocked</span>
                        {:else if targetPlan.exists}
                          <span class="gp-chip" data-tone="neutral">Existing file (backup created)</span>
                        {:else}
                          <span class="gp-chip" data-tone="ok">New file</span>
                        {/if}
                      </div>

                      {#if targetPlan.warning}
                        <div class="gp-notice text-micro flex items-center gap-1.5" data-tone="warn">
                          <AlertTriangle size={12} class="shrink-0" />
                          <span>{targetPlan.warning}</span>
                        </div>
                      {/if}

                      <ul class="flex flex-col gap-1.5">
                        {#each targetPlan.items as item (`${targetPlan.target}:${item.source}:${item.name}`)}
                          {@const resKey = conflictResolutionKey(targetPlan.target, item)}
                          <li
                            class="gp-card p-2 bg-surface flex items-center justify-between gap-2 flex-wrap"
                            data-testid="plan-item-{targetPlan.target}-{item.name}"
                          >
                            <div class="min-w-0 flex-1">
                              <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                                <span>{item.name}</span>
                                <span
                                  class="gp-chip"
                                  data-tone={item.action === "add"
                                    ? "ok"
                                    : item.action === "conflict"
                                      ? "warn"
                                      : "neutral"}
                                >
                                  {item.action === "add"
                                    ? "Add"
                                    : item.action === "conflict"
                                      ? "Conflict"
                                      : "Skip"}
                                </span>
                                <span class="gp-chip" data-tone="neutral">{item.source}</span>
                              </div>
                              <div class="text-micro font-mono text-textMuted truncate">
                                {item.command} {item.args.join(" ")}
                              </div>
                              {#if item.existing_command && item.action === "conflict"}
                                <div class="text-micro text-textMuted truncate">
                                  Existing: <span class="font-mono">{item.existing_command}</span>
                                </div>
                              {/if}
                            </div>

                            {#if item.action === "conflict" && !targetPlan.blocked}
                              <select
                                class="gp-select text-micro"
                                aria-label="Conflict resolution for {item.name} in {targetPlan.target_label}"
                                value={conflictResolutions[resKey] ?? "skip"}
                                onchange={(e) =>
                                  setConflictResolution(
                                    resKey,
                                    (e.currentTarget as HTMLSelectElement).value as ConflictResolution,
                                  )}
                                data-testid="conflict-select-{targetPlan.target}-{item.name}"
                              >
                                <option value="skip">Skip</option>
                                <option value="rename">
                                  Keep both (rename to {item.suggested_rename ?? `${item.name}-2`})
                                </option>
                                <option value="overwrite">Overwrite</option>
                              </select>
                            {/if}
                          </li>
                        {/each}
                      </ul>
                    </div>
                  {/each}
                </div>
              {:else if selectedRepos.length === 0}
                <p class="text-meta text-textMuted">No items selected for migration.</p>
              {/if}
            {/if}
          </div>
        {/if}
      </div>

      <footer class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40 shrink-0">
        <div>
          {#if step > 1 && !applyResult}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={planning || applying}
              onclick={() => (step = step === 3 ? 2 : 1)}
              data-testid="wizard-back-btn"
            >
              <ArrowLeft size={12} />
              <span>Back</span>
            </button>
          {/if}
        </div>
        <div class="flex items-center gap-2">
          {#if applyResult}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              onclick={handleClose}
              data-testid="wizard-done-btn"
            >
              <Check size={12} />
              <span>Done</span>
            </button>
          {:else if step === 1}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={!preview || loading}
              onclick={() => (step = 2)}
              data-testid="wizard-next-select-btn"
            >
              <span>Next: Select items</span>
              <ArrowRight size={12} />
            </button>
          {:else if step === 2}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={!canProceedToPlan || planning}
              onclick={() => void enterReviewStep()}
              data-testid="wizard-review-plan-btn"
            >
              <span>{planning ? "Planning…" : "Review plan"}</span>
              <ArrowRight size={12} />
            </button>
          {:else if step === 3}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={applying}
              onclick={() => void applyMigration()}
              data-testid="wizard-apply-btn"
            >
              <Check size={12} />
              <span>{applying ? "Applying…" : "Apply migration"}</span>
            </button>
          {/if}
        </div>
      </footer>
    </div>
  </div>
{/if}
