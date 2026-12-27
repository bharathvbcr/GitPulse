<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick } from "svelte";
  import { fade, scale } from "svelte/transition";
  import Check from "@lucide/svelte/icons/check";
  import ChevronLeft from "@lucide/svelte/icons/chevron-left";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import Plug from "@lucide/svelte/icons/plug";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import X from "@lucide/svelte/icons/x";
  import {
    applyWorkspaceImport,
    previewWorkspaceImport,
    type WorkspaceImportApplyReceipt,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    groupPlans,
    importRows,
    importRun,
    openSummary,
    waitingReason,
  } from "../../settings/workspaceImportRun";
  import {
    buildWorkspaceImportApplyRequest,
    detectMcpConflicts,
    IMPORT_SOURCE_OPTIONS,
    mcpEntryKey,
    PICKED_SOURCES_NOTE,
    suggestedMcpRename,
    WIZARD_STEPS,
    type McpConflictOverride,
    type WizardStep,
  } from "../../settings/workspaceImportWizard";
  import Checkbox from "../Checkbox.svelte";
  import { repoStore } from "../../stores/repoStore";
  import { importSummary } from "../../workbench/workspaceImport";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { modalDismiss } from "../modalGuard";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let step = $state<WizardStep>(1);
  let stepHeadingEl = $state<HTMLHeadingElement | null>(null);

  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let applying = $state(false);
  let error = $state<string | null>(null);
  let applyError = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let applyReceipt = $state<WorkspaceImportApplyReceipt | null>(null);

  let selected = $state.raw<ReadonlySet<string>>(new Set());
  let selectedMcps = $state.raw<ReadonlySet<string>>(new Set());
  let mcpOverrides = $state<Record<string, McpConflictOverride>>({});
  let keepGroups = $state(true);

  async function goToStep(next: WizardStep) {
    step = next;
    await tick();
    stepHeadingEl?.focus();
  }

  async function scan() {
    loading = true;
    error = null;
    try {
      preview = await previewWorkspaceImport(sourceKind || null, customPath || null);
      selected = new Set();
      selectedMcps = new Set();
      mcpOverrides = {};
      applyReceipt = null;
      applyError = null;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    // A failed scan waits for Preview: scanning again by itself would never stop.
    if (isOpen && !preview && !loading && !error) void scan();
  });

  /** Outlives this window: see workspaceImportRun.ts. */
  const run = $derived($importRun);
  const running = $derived(run.running || applying);

  const rows = $derived(importRows(preview?.repositories ?? []));
  const available = $derived(rows.filter((row) => row.exists));
  const missing = $derived(rows.filter((row) => !row.exists));
  const chosen = $derived(available.filter((row) => selected.has(row.path)));
  const allChosen = $derived(available.length > 0 && chosen.length === available.length);
  const chosenGroups = $derived(groupPlans(chosen));

  const mcps = $derived(preview?.mcp_servers ?? []);
  const chosenMcps = $derived(mcps.filter((mcp) => selectedMcps.has(mcpEntryKey(mcp))));
  const allMcpsChosen = $derived(mcps.length > 0 && chosenMcps.length === mcps.length);
  const existingMcpNames = $derived(preview?.existing_mcp_names ?? []);
  const mcpConflicts = $derived(
    detectMcpConflicts(mcps, selectedMcps, existingMcpNames, mcpOverrides),
  );
  const detectedClients = $derived(preview?.detected_clients ?? []);
  const currentStepMeta = $derived(WIZARD_STEPS[step - 1] ?? WIZARD_STEPS[0]);

  function toggle(path: string) {
    const next = new Set(selected);
    if (!next.delete(path)) next.add(path);
    selected = next;
  }

  function toggleAll() {
    selected = new Set(allChosen ? [] : available.map((row) => row.path));
  }

  function toggleMcp(key: string) {
    const next = new Set(selectedMcps);
    if (!next.delete(key)) next.add(key);
    selectedMcps = next;
  }

  function toggleAllMcps() {
    selectedMcps = new Set(allMcpsChosen ? [] : mcps.map((mcp) => mcpEntryKey(mcp)));
  }

  function setMcpPolicy(key: string, policy: "skip" | "rename", fallbackRename: string) {
    const existing = mcpOverrides[key];
    mcpOverrides = {
      ...mcpOverrides,
      [key]: {
        policy,
        targetName: existing?.targetName || fallbackRename,
      },
    };
  }

  function setMcpTargetName(key: string, targetName: string) {
    const existing = mcpOverrides[key];
    mcpOverrides = {
      ...mcpOverrides,
      [key]: {
        policy: existing?.policy ?? "rename",
        targetName,
      },
    };
  }

  async function applyMigration() {
    if (running || (chosen.length === 0 && chosenMcps.length === 0)) return;
    applying = true;
    applyError = null;
    try {
      const req = buildWorkspaceImportApplyRequest(chosen, chosenMcps, mcpOverrides);
      const receipt = await applyWorkspaceImport(req);
      applyReceipt = receipt;

      const validPaths = new Set(receipt.validated_repositories.map((r) => r.path));
      const rowsToOpen = chosen.filter((row) => validPaths.has(row.path));
      if (rowsToOpen.length > 0) {
        const result = await importRun.open(rowsToOpen, keepGroups, {
          openRepos: repoStore.openRepos,
        });
        // What could not be opened stays chosen, to try again.
        if (result) selected = new Set(result.failed.map((entry) => entry.path));
      }

      if (receipt.imported_mcp_servers.length > 0 && preview) {
        const nextExisting = new Set(preview.existing_mcp_names ?? []);
        for (const saved of receipt.imported_mcp_servers) nextExisting.add(saved.name);
        preview = { ...preview, existing_mcp_names: [...nextExisting] };
      }

      await goToStep(4);
    } catch (err) {
      applyError = formatError(err);
      await goToStep(4);
    } finally {
      applying = false;
    }
  }

  const allMissingPaths = $derived.by(() => {
    const paths = new Set<string>(missing.map((row) => row.path));
    for (const item of applyReceipt?.missing_repositories ?? []) paths.add(item.path);
    return [...paths];
  });

  const dismiss = modalDismiss(() => onClose?.());
</script>

{#if isOpen}
  <div
    role="presentation"
    onpointerdown={dismiss.onpointerdown}
    onclick={dismiss.onclick}
    onkeydown={dismiss.onkeydown}
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      tabindex="-1"
      aria-labelledby="workspace-importer-title"
      class="gp-card w-full max-w-3xl max-h-[84vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="min-w-0">
          <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary truncate">
            Import from Cursor / VS Code / GitKraken &amp; more
          </h2>
          <p class="text-micro text-textMuted">
            Read-only migration wizard for repositories, workspace groups, and redacted MCP servers
          </p>
        </div>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <nav
        aria-label="Migration wizard steps"
        class="flex items-center gap-1.5 px-4 py-2 bg-background/20 overflow-x-auto"
        data-testid="workspace-import-stepper"
      >
        {#each WIZARD_STEPS as item (item.step)}
          {@const active = step === item.step}
          {@const completed = step > item.step}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant={active ? "primary" : "ghost"}
            data-size="sm"
            aria-current={active ? "step" : undefined}
            disabled={running || (item.step > 1 && !preview && item.step !== 4)}
            onclick={() => void goToStep(item.step)}
            data-testid={`wizard-step-${item.step}`}
          >
            <span class="inline-flex items-center justify-center w-4 h-4 rounded-full text-micro">
              {#if completed}
                <Check size={11} />
              {:else}
                {item.step}
              {/if}
            </span>
            <span>{item.label}</span>
          </button>
        {/each}
      </nav>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        <h3
          bind:this={stepHeadingEl}
          tabindex="-1"
          class="text-xs font-semibold text-textPrimary focus:outline-none"
          data-testid="wizard-step-heading"
        >
          {currentStepMeta.heading}
        </h3>

        {#if step === 1}
          <div class="flex items-center gap-2 flex-wrap">
            <select class="gp-select" bind:value={sourceKind} aria-label="Import source">
              {#each IMPORT_SOURCE_OPTIONS as opt (opt.value)}
                <option value={opt.value}>{opt.label}</option>
              {/each}
            </select>
            <input
              type="text"
              class="gp-field flex-1"
              placeholder="Optional workspace or client export file path (.code-workspace, .plist, .json, .db)"
              bind:value={customPath}
              aria-label="Custom workspace file path"
            />
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={loading || running}
              onclick={() => void scan()}
              data-testid="workspace-import-scan-btn"
            >
              <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
              <span>Preview</span>
            </button>
          </div>
          <p class="text-micro text-textMuted" data-testid="import-picked-note">{PICKED_SOURCES_NOTE}</p>

          {#if error}
            <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
          {:else if preview}
            {#if preview.warnings.length > 0}
              <div class="gp-notice text-micro" data-tone="warn" data-testid="import-warnings">
                {preview.warnings.join(" · ")}
              </div>
            {/if}

            {#if detectedClients.length > 0}
              <div class="flex flex-col gap-1.5">
                <h4 class="gp-label">Detected Clients ({detectedClients.filter((c) => c.detected).length} of {detectedClients.length})</h4>
                <ul class="grid grid-cols-2 sm:grid-cols-3 gap-1.5" data-testid="wizard-detected-clients">
                  {#each detectedClients as client (client.id)}
                    <li class="gp-card p-2 bg-background/40 flex flex-col gap-1">
                      <div class="flex items-center justify-between gap-1">
                        <span class="text-xs font-medium text-textPrimary truncate">{client.label}</span>
                        <span class="gp-chip shrink-0" data-tone={client.detected ? "accent" : "neutral"}>
                          {client.detected ? "Detected" : "Not found"}
                        </span>
                      </div>
                      <div class="text-micro text-textMuted">
                        {client.repositories} {client.repositories === 1 ? "repository" : "repositories"} · {client.mcp_servers} MCP
                        {#if client.warnings > 0}
                          · {client.warnings} warn
                        {/if}
                      </div>
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}

            <div class="text-micro text-textMuted break-words">
              Scanned: {preview.scanned_sources.join(", ") || "default locations"}
            </div>
          {/if}
        {:else if step === 2}
          <div class="flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2">
              <h4 class="gp-label">Discovered Repositories ({rows.length})</h4>
              {#if available.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={running}
                  onclick={toggleAll}
                  data-testid="import-select-all"
                >
                  {allChosen ? "Select none" : "Select all"}
                </button>
              {/if}
            </div>
            {#if rows.length === 0}
              <p class="text-meta text-textMuted">No repositories discovered from the scanned sources.</p>
            {:else}
              <ul class="flex flex-col gap-1 max-h-72 overflow-y-auto">
                {#each rows as row (row.path)}
                  <li data-testid="imported-repo-row">
                    <label class="gp-card p-2 flex items-center gap-2 bg-background/40">
                      <Checkbox
                        checked={row.exists && selected.has(row.path)}
                        disabled={!row.exists || running}
                        ariaLabel={`Open ${row.name} (${row.path})`}
                        onchange={() => toggle(row.path)}
                      />
                      <span class="min-w-0 flex-1">
                        <span class="text-xs font-medium text-textPrimary flex items-center gap-1.5 min-w-0">
                          <FolderGit2 size={12} class="text-accent shrink-0" />
                          <span class="truncate">{row.name}</span>
                          {#each row.sources as source (source)}
                            <span class="gp-chip shrink-0" data-tone="neutral">{source}</span>
                          {/each}
                          {#if !row.exists}
                            <span class="gp-chip shrink-0" data-tone="warn">Missing</span>
                          {/if}
                        </span>
                        <span class="block text-micro text-textMuted font-mono truncate" title={row.path}>{row.path}</span>
                        {#if row.groups.length > 0}
                          <span class="block text-micro text-textMuted truncate">Group: {row.groups.map((group) => group.name).join(", ")}</span>
                        {/if}
                      </span>
                    </label>
                  </li>
                {/each}
              </ul>
            {/if}
            {#if missing.length > 0}
              <p class="text-micro text-textMuted break-words" data-testid="import-missing">
                Missing, so skipped: {missing.map((row) => row.path).join(", ")}
              </p>
            {/if}
            {#if available.length > 0}
              <div class="pt-1">
                <Checkbox
                  label={`Keep groups as tab groups & saved workspaces${chosenGroups.length > 0 ? ` (${chosenGroups.length})` : ""}`}
                  checked={keepGroups}
                  disabled={running || chosenGroups.length === 0}
                  onchange={(next) => (keepGroups = next)}
                />
              </div>
            {/if}
          </div>
        {:else if step === 3}
          <div class="flex flex-col gap-2">
            <div class="gp-notice text-micro" data-tone="info">
              Selected MCP servers are saved to Waylode’s local config only. Secrets are redacted with dc-redact before preview, and commands are never executed during import.
            </div>
            <div class="flex items-center justify-between gap-2">
              <h4 class="gp-label">Discovered MCP Servers ({mcps.length})</h4>
              {#if mcps.length > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={running}
                  onclick={toggleAllMcps}
                  data-testid="import-mcp-select-all"
                >
                  {allMcpsChosen ? "Select none" : "Select all"}
                </button>
              {/if}
            </div>
            {#if mcps.length === 0}
              <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
            {:else}
              <ul class="flex flex-col gap-1.5 max-h-72 overflow-y-auto">
                {#each mcps as mcp (`${mcp.source}\u0000${mcp.name}\u0000${mcp.command}`)}
                  {@const key = mcpEntryKey(mcp)}
                  {@const isSelected = selectedMcps.has(key)}
                  {@const conflict = mcpConflicts.get(key)}
                  {@const override = mcpOverrides[key]}
                  {@const fallbackRename = suggestedMcpRename(mcp)}
                  <li class="gp-card p-2 flex flex-col gap-1.5 bg-background/40" data-testid="imported-mcp-row">
                    <label class="flex items-center gap-2">
                      <Checkbox
                        checked={isSelected}
                        disabled={running}
                        ariaLabel={`Import MCP server ${mcp.name} from ${mcp.source}`}
                        onchange={() => toggleMcp(key)}
                      />
                      <span class="min-w-0 flex-1">
                        <span class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                          <Plug size={12} class="text-accent shrink-0" />
                          <span>{mcp.name}</span>
                          <span class="gp-chip" data-tone="neutral">{mcp.source}</span>
                          {#if mcp.redacted}
                            <span class="gp-chip" data-tone="warn">
                              <ShieldAlert size={10} />
                              Redacted
                            </span>
                          {/if}
                          {#if conflict}
                            <span class="gp-chip" data-tone="warn">
                              Name conflict ({conflict.conflictsWith === "existing" ? "in Waylode" : "duplicate"})
                            </span>
                          {/if}
                        </span>
                        <span class="block text-micro text-textMuted font-mono truncate">
                          {mcp.command} {mcp.args.join(" ")}
                        </span>
                      </span>
                    </label>
                    {#if isSelected && conflict}
                      <div class="pl-6 flex items-center gap-2 flex-wrap">
                        <select
                          class="gp-select text-micro"
                          aria-label={`Conflict action for ${mcp.name}`}
                          value={override?.policy ?? "skip"}
                          onchange={(e) =>
                            setMcpPolicy(
                              key,
                              (e.currentTarget as HTMLSelectElement).value === "rename" ? "rename" : "skip",
                              fallbackRename,
                            )}
                        >
                          <option value="skip">Skip (keep existing)</option>
                          <option value="rename">Rename on import</option>
                        </select>
                        {#if (override?.policy ?? "skip") === "rename"}
                          <input
                            type="text"
                            class="gp-field flex-1 text-micro"
                            aria-label={`New MCP server name for ${mcp.name}`}
                            value={override?.targetName ?? fallbackRename}
                            oninput={(e) =>
                              setMcpTargetName(key, (e.currentTarget as HTMLInputElement).value)}
                          />
                        {/if}
                      </div>
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {:else}
          <div class="flex flex-col gap-2 text-meta text-textPrimary" role="status" data-testid="import-result">
            {#if applyError}
              <div class="gp-notice text-meta" data-tone="danger" role="alert">{applyError}</div>
            {/if}

            {#if run.opened}
              <div class="gp-card p-3 bg-background/40 flex flex-col gap-1">
                <h4 class="gp-label">Repositories</h4>
                <p>{openSummary(run.opened)}</p>
                {#each run.opened.failed as entry (entry.path)}
                  <p class="text-danger break-words">
                    Not opened: {entry.error.includes(entry.path) ? entry.error : `${entry.path}: ${entry.error}`}
                  </p>
                {/each}
              </div>
            {/if}

            {#if run.report && (run.report.created.length > 0 || run.report.skipped.length > 0 || run.report.failed.length > 0)}
              <div class="gp-card p-3 bg-background/40 flex flex-col gap-1">
                <h4 class="gp-label">Saved Workspaces</h4>
                <p>{importSummary(run.report)}</p>
                {#each run.report.failed as entry (entry.name)}
                  <p class="text-danger break-words">{entry.name}: {entry.error}</p>
                {/each}
              </div>
            {/if}

            {#if run.error}
              <div class="gp-notice text-meta" data-tone="danger" role="alert">{run.error}</div>
            {/if}

            {#if !running && run.waiting.length > 0}
              <div class="gp-card p-3 bg-background/40 flex flex-col gap-2">
                <h4 class="gp-label">Workspaces Waiting on Trust</h4>
                {#each run.waiting as group (group.plan.id)}
                  <p class="break-words">Workspace “{group.plan.name}” is not saved yet: {waitingReason(group)}.</p>
                {/each}
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <span class="text-micro text-textMuted">
                    {#if run.waiting.some((group) => group.untrusted.length > 0)}
                      Trust each repository in its tab, or their folder in Settings → Trusted folders, then come back here.
                    {/if}
                  </span>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={running}
                    onclick={() => void importRun.saveWaiting()}
                    data-testid="import-save-workspaces"
                  >
                    Save workspaces
                  </button>
                </div>
              </div>
            {/if}

            {#if applyReceipt}
              <div class="gp-card p-3 bg-background/40 flex flex-col gap-1" data-testid="import-mcp-receipt">
                <h4 class="gp-label">MCP Servers</h4>
                {#if applyReceipt.imported_mcp_servers.length > 0}
                  <p>
                    Saved {applyReceipt.imported_mcp_servers.length} MCP {applyReceipt.imported_mcp_servers.length === 1 ? "server" : "servers"}:
                    {applyReceipt.imported_mcp_servers.map((s) => s.name).join(", ")}.
                  </p>
                {:else if applyReceipt.skipped_mcp_servers.length === 0 && applyReceipt.failed_mcp_servers.length === 0}
                  <p class="text-textMuted">No MCP servers were selected for import.</p>
                {/if}
                {#each applyReceipt.skipped_mcp_servers as entry (`${entry.source}:${entry.name}`)}
                  <p class="text-textMuted break-words">Skipped MCP “{entry.name}”: {entry.reason}</p>
                {/each}
                {#each applyReceipt.failed_mcp_servers as entry (`${entry.source}:${entry.name}`)}
                  <p class="text-danger break-words">Refused MCP “{entry.name}”: {entry.error}</p>
                {/each}
              </div>
            {/if}

            {#if allMissingPaths.length > 0}
              <div class="gp-card p-3 bg-background/40 flex flex-col gap-1" data-testid="import-receipt-missing">
                <h4 class="gp-label">Skipped Missing Folders ({allMissingPaths.length})</h4>
                <p class="text-micro text-textMuted font-mono break-words">{allMissingPaths.join(", ")}</p>
              </div>
            {/if}

            {#if !applyError && !applyReceipt && !run.opened && !run.error && run.waiting.length === 0}
              <p class="text-textMuted">No migration actions have been run yet. Select repositories or MCP servers in Steps 2–3 to import.</p>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="text-micro text-textMuted">
          {#if step === 1}
            {rows.length} {rows.length === 1 ? "repository" : "repositories"} · {mcps.length} MCP servers discovered
          {:else if step === 2}
            {chosen.length} of {available.length} repositories selected
          {:else if step === 3}
            {chosen.length} {chosen.length === 1 ? "repository" : "repositories"} · {chosenMcps.length} MCP servers queued
          {:else}
            External client files were not modified
          {/if}
        </div>
        <div class="flex items-center gap-2">
          {#if step > 1}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={running}
              onclick={() => void goToStep((step - 1) as WizardStep)}
              data-testid="wizard-back-btn"
            >
              <ChevronLeft size={12} />
              <span>Back</span>
            </button>
          {/if}
          {#if step === 1 || step === 2}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={running || !preview}
              onclick={() => void goToStep((step + 1) as WizardStep)}
              data-testid="wizard-next-btn"
            >
              <span>Next</span>
              <ChevronRight size={12} />
            </button>
          {:else if step === 3}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={running || (chosen.length === 0 && chosenMcps.length === 0)}
              onclick={() => void applyMigration()}
              data-testid="import-open-selected"
            >
              {#if run.progress}
                Opening {run.progress.done} of {run.progress.total}…
              {:else if applying}
                Importing…
              {:else}
                Import {chosen.length} {chosen.length === 1 ? "repository" : "repositories"} &amp; {chosenMcps.length} MCP
              {/if}
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              onclick={onClose}
              data-testid="wizard-done-btn"
            >
              Done
            </button>
          {/if}
        </div>
      </footer>
    </div>
  </div>
{/if}
