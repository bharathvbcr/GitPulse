<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import { toastStore } from "../stores/toastStore";
  import { formatError } from "../ui/formatError";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import PageHeader from "./PageHeader.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import {
    AlertTriangle,
    Check,
    Eye,
    EyeOff,
    FileCode2,
    GitBranch,
    KeyRound,
    LoaderCircle,
    Pencil,
    Plus,
    RefreshCw,
    Search,
    ShieldAlert,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import {
    filterEnvKeys,
    gitignoreLabel,
    gitignoreTone,
    parityStatusLabel,
    parityTone,
    summarizeReport,
    worktreeDriftCount,
    type EnvFileParity,
    type EnvParityReport,
    type EnvSyncResult,
    type EnvUpdateResult,
    type ParityFilter,
    type RevealedEnvValue,
    type WorktreeEnvSummary,
  } from "../env/types";

  /**
   * Dedicated Insights -> Environment panel.
   *
   * Security invariant:
   * - `report` holds only metadata (key names, line numbers, parity status,
   *   `.gitignore` status). Never plaintext secret values.
   * - `revealedRow` and `editingRow` live strictly in component-local ephemeral
   *   state for at most one active key at a time, and are cleared immediately on
   *   row hide, file switch, worktree switch, repo switch, save, rescan, or
   *   component unmount (`onDestroy`).
   * - Nothing is ever written to panel caches, stores, browser storage,
   *   or diagnostics.
   */

  let report = $state<EnvParityReport | null>(null);
  let loading = $state(false);
  let errorMsg = $state<string | null>(null);

  let selectedWorktreePath = $state<string | null>(null);
  let selectedFilePath = $state<string | null>(null);
  let statusFilter = $state<ParityFilter>("all");
  let searchQuery = $state("");

  // Ephemeral plaintext state: strictly one active row, never cached or persisted.
  let revealedRow = $state<{ key: string; value: string } | null>(null);
  let revealingKey = $state<string | null>(null);
  let editingRow = $state<{ key: string; draft: string } | null>(null);
  let savingKey = $state<string | null>(null);
  let syncingMissing = $state(false);

  let scanGuard: AsyncGuard | null = null;
  let revealGuard: AsyncGuard | null = null;

  const currentPath = $derived($currentRepoPath);
  const totals = $derived(summarizeReport(report));

  const selectedWorktree = $derived.by<WorktreeEnvSummary | null>(() => {
    if (!report || report.worktrees.length === 0) return null;
    return (
      report.worktrees.find((wt) => wt.worktree_path === selectedWorktreePath) ??
      report.worktrees[0]
    );
  });

  const selectedFile = $derived.by<EnvFileParity | null>(() => {
    const wt = selectedWorktree;
    if (!wt || wt.files.length === 0) return null;
    return (
      wt.files.find((f) => f.relative_path === selectedFilePath) ?? wt.files[0]
    );
  });

  const filteredKeys = $derived(
    selectedFile ? filterEnvKeys(selectedFile.keys, statusFilter, searchQuery) : [],
  );

  const summaryLine = $derived.by(() => {
    if (!report) return "Inspect .env key parity and .gitignore protection across worktrees.";
    const parts = [
      `${totals.worktrees} ${totals.worktrees === 1 ? "worktree" : "worktrees"}`,
      `${totals.files} ${totals.files === 1 ? "env file" : "env files"}`,
    ];
    if (totals.missing > 0) parts.push(`${totals.missing} missing`);
    if (totals.empty > 0) parts.push(`${totals.empty} empty`);
    if (totals.tracked > 0) parts.push(`${totals.tracked} tracked`);
    if (totals.unignored > 0) parts.push(`${totals.unignored} unignored`);
    return parts.join(" · ");
  });

  function clearSecrets() {
    revealGuard?.cancel();
    revealGuard = null;
    revealedRow = null;
    revealingKey = null;
    editingRow = null;
  }

  onDestroy(() => {
    scanGuard?.cancel();
    clearSecrets();
  });

  async function scan(path?: string) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;

    clearSecrets();
    scanGuard?.cancel();
    const guard = createAsyncGuard();
    scanGuard = guard;

    loading = true;
    errorMsg = null;

    try {
      const next = await invoke<EnvParityReport>("cmd_scan_env_parity", { repoPath });
      if (!guard.isLive()) return;
      report = next;

      // Keep selection if still present; otherwise pick first worktree & first file.
      const wt =
        next.worktrees.find((w) => w.worktree_path === selectedWorktreePath) ??
        next.worktrees[0] ??
        null;
      selectedWorktreePath = wt?.worktree_path ?? null;
      const file =
        wt?.files.find((f) => f.relative_path === selectedFilePath) ??
        wt?.files[0] ??
        null;
      selectedFilePath = file?.relative_path ?? null;
    } catch (err) {
      if (!guard.isLive()) return;
      errorMsg = formatError(err);
    } finally {
      if (guard.isLive()) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const path = currentPath;
    untrack(() => {
      clearSecrets();
      report = null;
      errorMsg = null;
      selectedWorktreePath = null;
      selectedFilePath = null;
      if (path) {
        void scan(path);
      }
    });
  });

  function selectWorktreeFile(worktreePath: string, relativePath: string | null) {
    if (worktreePath === selectedWorktreePath && relativePath === selectedFilePath) return;
    clearSecrets();
    selectedWorktreePath = worktreePath;
    selectedFilePath = relativePath;
  }

  async function toggleReveal(key: string) {
    const repoPath = $repoStore.currentPath;
    const wt = selectedWorktree;
    const file = selectedFile;
    if (!repoPath || !wt || !file) return;

    if (revealedRow?.key === key) {
      clearSecrets();
      return;
    }

    clearSecrets();
    const guard = createAsyncGuard();
    revealGuard = guard;
    revealingKey = key;

    try {
      const res = await invoke<RevealedEnvValue>("cmd_reveal_env_value", {
        repoPath,
        worktreePath: wt.worktree_path,
        relativePath: file.relative_path,
        key,
      });
      if (!guard.isLive()) return;
      revealedRow = { key: res.key, value: res.value };
    } catch (err) {
      if (!guard.isLive()) return;
      toastStore.error(`Couldn't reveal ${key}: ${formatError(err)}`);
    } finally {
      if (guard.isLive()) {
        revealingKey = null;
      }
    }
  }

  async function startEdit(key: string) {
    const repoPath = $repoStore.currentPath;
    const wt = selectedWorktree;
    const file = selectedFile;
    if (!repoPath || !wt || !file) return;

    if (revealedRow?.key === key) {
      editingRow = { key, draft: revealedRow.value };
      return;
    }

    clearSecrets();
    const guard = createAsyncGuard();
    revealGuard = guard;
    revealingKey = key;

    try {
      const res = await invoke<RevealedEnvValue>("cmd_reveal_env_value", {
        repoPath,
        worktreePath: wt.worktree_path,
        relativePath: file.relative_path,
        key,
      });
      if (!guard.isLive()) return;
      revealedRow = { key: res.key, value: res.value };
      editingRow = { key: res.key, draft: res.value };
    } catch (err) {
      if (!guard.isLive()) return;
      toastStore.error(`Couldn't load ${key} for editing: ${formatError(err)}`);
    } finally {
      if (guard.isLive()) {
        revealingKey = null;
      }
    }
  }

  function cancelEdit() {
    editingRow = null;
  }

  async function saveEdit() {
    const repoPath = $repoStore.currentPath;
    const wt = selectedWorktree;
    const file = selectedFile;
    const active = editingRow;
    if (!repoPath || !wt || !file || !active) return;

    savingKey = active.key;
    try {
      await invoke<EnvUpdateResult>("cmd_update_env_entry", {
        repoPath,
        worktreePath: wt.worktree_path,
        relativePath: file.relative_path,
        key: active.key,
        value: active.draft,
      });
      toastStore.success(`Saved ${active.key} in ${file.relative_path}`);
      clearSecrets();
      await scan(repoPath);
    } catch (err) {
      toastStore.error(`Failed to save ${active.key}: ${formatError(err)}`);
    } finally {
      savingKey = null;
    }
  }

  async function syncMissingKeys() {
    const repoPath = $repoStore.currentPath;
    const wt = selectedWorktree;
    const file = selectedFile;
    if (!repoPath || !wt || !file || file.missing_count === 0) return;

    syncingMissing = true;
    clearSecrets();
    try {
      const res = await invoke<EnvSyncResult>("cmd_sync_missing_env_keys", {
        repoPath,
        worktreePath: wt.worktree_path,
        relativePath: file.relative_path,
        keys: null,
      });
      if (res.added_keys.length > 0) {
        toastStore.success(
          `Added ${res.added_keys.length} missing ${res.added_keys.length === 1 ? "key" : "keys"} to ${file.relative_path}`,
        );
      }
      await scan(repoPath);
    } catch (err) {
      toastStore.error(`Failed to add missing keys: ${formatError(err)}`);
    } finally {
      syncingMissing = false;
    }
  }

  const STATUS_FILTERS: { id: ParityFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "missing", label: "Missing" },
    { id: "empty", label: "Empty" },
    { id: "extra", label: "Extra" },
    { id: "matched", label: "Matched" },
  ];
</script>

<div class="flex-1 flex flex-col min-h-0" data-testid="env-secrets-panel">
  <PageHeader title="Environment" description={summaryLine}>
    {#snippet meta()}
      {#if report && (totals.tracked > 0 || totals.unignored > 0)}
        <span
          class="gp-chip shrink-0"
          data-tone={totals.tracked > 0 ? "danger" : "warning"}
          data-testid="env-protection-badge"
        >
          <ShieldAlert class="w-3.5 h-3.5" />
          {totals.tracked > 0
            ? `${totals.tracked} tracked`
            : `${totals.unignored} unignored`}
        </span>
      {:else if report && totals.files > 0}
        <span class="gp-chip shrink-0" data-tone="success" data-testid="env-protection-badge">
          <ShieldCheck class="w-3.5 h-3.5" />
          Protected
        </span>
      {/if}
    {/snippet}
    {#snippet actions()}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || !currentPath}
        onclick={() => scan()}
        data-testid="env-rescan-btn"
      >
        {#if loading}
          <LoaderCircle class="w-3.5 h-3.5 animate-spin" />
        {:else}
          <RefreshCw class="w-3.5 h-3.5" />
        {/if}
        Rescan
      </button>
    {/snippet}
  </PageHeader>

  {#if !currentPath}
    <div class="flex-1 flex items-center justify-center p-6">
      <EmptyState
        title="No repository open"
        description="Open a Git repository to inspect .env parity and .gitignore protection across worktrees."
      />
    </div>
  {:else if loading && !report}
    <div class="flex-1 p-6 flex flex-col gap-3">
      <Skeleton class="h-8 w-64" />
      <Skeleton class="h-32 w-full" />
      <Skeleton class="h-32 w-full" />
    </div>
  {:else if errorMsg && !report}
    <div class="flex-1 flex items-center justify-center p-6">
      <div class="gp-card p-5 gp-prose flex flex-col gap-3" data-testid="env-error-state">
        <div class="flex items-center gap-2 text-danger font-medium">
          <AlertTriangle class="w-4 h-4 shrink-0" />
          <span>Environment scan failed</span>
        </div>
        <p class="m-0 text-meta text-textMuted">{errorMsg}</p>
        <div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => scan()}>
            Try again
          </button>
        </div>
      </div>
    </div>
  {:else if report && report.worktrees.length === 0}
    <div class="flex-1 flex items-center justify-center p-6">
      <EmptyState
        title="No worktrees found"
        description="No non-bare worktrees were returned by Git for this repository."
      />
    </div>
  {:else if report}
    <div class="flex-1 min-h-0 flex gap-3 p-3 overflow-hidden">
      <!-- Left rail: Worktrees and .env* files -->
      <aside
        class="w-72 shrink-0 flex flex-col gap-2 overflow-y-auto pr-1"
        aria-label="Worktrees and environment files"
        data-testid="env-worktree-rail"
      >
        {#each report.worktrees as wt (wt.worktree_path)}
          {@const drift = worktreeDriftCount(wt)}
          {@const isWtSelected = selectedWorktree?.worktree_path === wt.worktree_path}
          <section
            class="gp-card p-2.5 flex flex-col gap-1.5"
            class:bg-surface={isWtSelected}
            data-testid="env-worktree-item"
          >
            <button
              type="button"
              class="w-full text-left flex items-center justify-between gap-2 px-1 py-0.5 rounded bg-transparent hover:bg-surfaceHover"
              onclick={() =>
                selectWorktreeFile(wt.worktree_path, wt.files[0]?.relative_path ?? null)}
            >
              <span class="flex items-center gap-1.5 min-w-0">
                <GitBranch class="w-3.5 h-3.5 shrink-0 text-textMuted" />
                <span class="truncate text-sm font-medium text-text">
                  {wt.branch ?? wt.name}
                </span>
                {#if wt.is_main}
                  <span class="gp-chip shrink-0" data-tone="neutral">main</span>
                {/if}
              </span>
              {#if drift > 0}
                <span class="gp-chip shrink-0" data-tone="warning" title="Parity drift keys">
                  {drift} drift
                </span>
              {/if}
            </button>

            {#if wt.scan_error}
              <p class="m-0 px-1 text-micro text-danger">{wt.scan_error}</p>
            {:else if wt.files.length === 0}
              <p class="m-0 px-1 text-micro text-textMuted">No .env files in worktree root</p>
            {:else}
              <ul class="m-0 p-0 list-none flex flex-col gap-1">
                {#each wt.files as file (file.relative_path)}
                  {@const isSelected =
                    isWtSelected && selectedFile?.relative_path === file.relative_path}
                  <li>
                    <button
                      type="button"
                      class="w-full text-left px-2 py-1.5 rounded flex items-center justify-between gap-2 text-xs"
                      class:bg-accentMuted={isSelected}
                      class:text-text={isSelected}
                      class:hover:bg-surfaceHover={!isSelected}
                      class:text-textMuted={!isSelected}
                      onclick={() => selectWorktreeFile(wt.worktree_path, file.relative_path)}
                      data-testid="env-file-item"
                      data-selected={isSelected ? "true" : "false"}
                    >
                      <span class="flex items-center gap-1.5 min-w-0">
                        <FileCode2 class="w-3.5 h-3.5 shrink-0" />
                        <span class="truncate font-mono">{file.relative_path}</span>
                      </span>
                      <span class="flex items-center gap-1 shrink-0">
                        {#if file.is_template}
                          <span class="gp-chip" data-tone="neutral">Template</span>
                        {:else}
                          <span
                            class="gp-chip"
                            data-tone={gitignoreTone(file.gitignore_status, false)}
                          >
                            {gitignoreLabel(file.gitignore_status)}
                          </span>
                        {/if}
                      </span>
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>
        {/each}
      </aside>

      <!-- Right pane: Filterable masked key-value parity editor -->
      <section class="flex-1 min-w-0 flex flex-col gap-3 overflow-hidden" data-testid="env-editor-pane">
        {#if !selectedWorktree || !selectedFile}
          <div class="flex-1 flex items-center justify-center gp-card p-6">
            <EmptyState
              title="No .env file selected"
              description="Add a .env or .env.example file to this worktree, then click Rescan."
            />
          </div>
        {:else}
          <!-- Selected file header & actions -->
          <div class="gp-card p-3 flex flex-col gap-2 shrink-0">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex flex-wrap items-center gap-2 min-w-0">
                <KeyRound class="w-4 h-4 text-textMuted shrink-0" />
                <span class="font-mono text-sm font-semibold text-text truncate">
                  {selectedFile.relative_path}
                </span>
                <span
                  class="gp-chip"
                  data-tone={gitignoreTone(selectedFile.gitignore_status, selectedFile.is_template)}
                  data-testid="env-selected-gitignore"
                >
                  {gitignoreLabel(selectedFile.gitignore_status)}
                </span>
                {#if selectedFile.is_template}
                  <span class="gp-chip" data-tone="neutral">Template</span>
                {:else if selectedWorktree.template_file}
                  <span class="text-micro text-textMuted">
                    Compared to {selectedWorktree.template_file}{selectedWorktree.template_from_main
                      ? " (from main)"
                      : ""}
                  </span>
                {:else}
                  <span class="text-micro text-textMuted">No template file found</span>
                {/if}
              </div>

              {#if !selectedFile.is_template && selectedFile.missing_count > 0 && !selectedFile.read_error}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  disabled={syncingMissing}
                  onclick={syncMissingKeys}
                  data-testid="env-sync-missing-btn"
                >
                  {#if syncingMissing}
                    <LoaderCircle class="w-3.5 h-3.5 animate-spin" />
                  {:else}
                    <Plus class="w-3.5 h-3.5" />
                  {/if}
                  Add missing keys ({selectedFile.missing_count})
                </button>
              {/if}
            </div>

            {#if !selectedFile.is_template && selectedFile.gitignore_status === "tracked"}
              <div class="flex items-center gap-2 text-xs text-danger" role="alert">
                <ShieldAlert class="w-4 h-4 shrink-0" />
                <span>
                  This file is tracked by Git. Remove it from the index and add it to .gitignore before committing secrets.
                </span>
              </div>
            {:else if !selectedFile.is_template && selectedFile.gitignore_status === "unignored"}
              <div class="flex items-center gap-2 text-xs text-warning" role="alert">
                <AlertTriangle class="w-4 h-4 shrink-0" />
                <span>
                  This file is not ignored by .gitignore and could be accidentally staged or committed.
                </span>
              </div>
            {:else if selectedFile.gitignore_status === "unverified"}
              <div class="flex items-center gap-2 text-xs text-warning" role="alert">
                <AlertTriangle class="w-4 h-4 shrink-0" />
                <span>
                  .gitignore status couldn't be verified{selectedFile.gitignore_error
                    ? `: ${selectedFile.gitignore_error}`
                    : "."}
                </span>
              </div>
            {/if}

            {#if selectedFile.read_error}
              <div class="flex items-center gap-2 text-xs text-danger" role="alert">
                <AlertTriangle class="w-4 h-4 shrink-0" />
                <span>Unreadable file: {selectedFile.read_error}</span>
              </div>
            {/if}

            {#if selectedFile.malformed_lines.length > 0}
              <div class="flex items-center gap-2 text-xs text-warning" role="alert">
                <AlertTriangle class="w-4 h-4 shrink-0" />
                <span>
                  {selectedFile.malformed_lines.length} malformed
                  {selectedFile.malformed_lines.length === 1 ? "line" : "lines"} (line
                  {selectedFile.malformed_lines.map((m) => m.line_number).join(", ")}). File marked unverified.
                </span>
              </div>
            {/if}

            <!-- Filter bar -->
            <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
              <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter by parity status">
                {#each STATUS_FILTERS as f (f.id)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    aria-pressed={statusFilter === f.id}
                    onclick={() => (statusFilter = f.id)}
                  >
                    {f.label}
                  </button>
                {/each}
              </div>

              <div class="relative flex items-center">
                <Search class="w-3.5 h-3.5 text-textMuted absolute left-2.5 pointer-events-none" />
                <input
                  type="search"
                  class="gp-field pl-8 text-xs w-56"
                  placeholder="Filter keys…"
                  bind:value={searchQuery}
                  aria-label="Filter environment keys"
                />
              </div>
            </div>
          </div>

          <!-- Masked Key-Value Parity Table -->
          <div class="flex-1 min-h-0 overflow-y-auto gp-card" data-testid="env-keys-table">
            {#if filteredKeys.length === 0}
              <div class="p-6 text-center text-meta text-textMuted">
                No keys match the current filter.
              </div>
            {:else}
              <table class="w-full border-collapse text-xs">
                <thead class="sticky top-0 bg-surface text-left text-textMuted">
                  <tr>
                    <th class="py-2 px-3 font-medium">Key</th>
                    <th class="py-2 px-3 font-medium w-16">Line</th>
                    <th class="py-2 px-3 font-medium w-24">Status</th>
                    <th class="py-2 px-3 font-medium">Value</th>
                    <th class="py-2 px-3 font-medium text-right w-40">Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {#each filteredKeys as entry (entry.key)}
                    {@const isRevealed = revealedRow?.key === entry.key}
                    {@const isEditing = editingRow?.key === entry.key}
                    {@const isRevealing = revealingKey === entry.key}
                    {@const isSaving = savingKey === entry.key}
                    <tr class="hover:bg-surfaceHover/50" data-testid="env-key-row" data-key={entry.key}>
                      <td class="py-2 px-3 font-mono text-text font-medium">{entry.key}</td>
                      <td class="py-2 px-3 font-mono text-textMuted">
                        {entry.line_number ?? "—"}
                      </td>
                      <td class="py-2 px-3">
                        <span class="gp-chip" data-tone={parityTone(entry.status)}>
                          {parityStatusLabel(entry.status)}
                        </span>
                      </td>
                      <td class="py-2 px-3 font-mono">
                        {#if isEditing && editingRow}
                          <input
                            type="text"
                            class="gp-field w-full font-mono text-xs"
                            bind:value={editingRow.draft}
                            disabled={isSaving}
                            aria-label={`Edit value for ${entry.key}`}
                            data-testid="env-edit-input"
                          />
                        {:else if isRevealed && revealedRow}
                          <span class="text-text break-all" data-testid="env-revealed-value">
                            {revealedRow.value === "" ? "(empty)" : revealedRow.value}
                          </span>
                        {:else if entry.status === "missing"}
                          <span class="text-textMuted italic">Not set</span>
                        {:else if entry.status === "empty"}
                          <span class="text-textMuted italic">(empty)</span>
                        {:else}
                          <span class="text-textMuted select-none" data-testid="env-masked-value">
                            ••••••••••••
                          </span>
                        {/if}
                      </td>
                      <td class="py-2 px-3 text-right">
                        <div class="inline-flex items-center justify-end gap-1">
                          {#if isEditing}
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              data-variant="primary"
                              disabled={isSaving}
                              onclick={saveEdit}
                              data-testid="env-save-btn"
                            >
                              {#if isSaving}
                                <LoaderCircle class="w-3.5 h-3.5 animate-spin" />
                              {:else}
                                <Check class="w-3.5 h-3.5" />
                              {/if}
                              Save
                            </button>
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={isSaving}
                              onclick={cancelEdit}
                              aria-label="Cancel edit"
                            >
                              <X class="w-3.5 h-3.5" />
                            </button>
                          {:else}
                            {#if entry.status !== "missing" && !selectedFile.read_error}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                disabled={isRevealing}
                                onclick={() => toggleReveal(entry.key)}
                                aria-label={isRevealed
                                  ? `Hide value for ${entry.key}`
                                  : `Reveal value for ${entry.key}`}
                                title={isRevealed ? "Hide value" : "Reveal value"}
                                data-testid="env-reveal-btn"
                              >
                                {#if isRevealing}
                                  <LoaderCircle class="w-3.5 h-3.5 animate-spin" />
                                {:else if isRevealed}
                                  <EyeOff class="w-3.5 h-3.5" />
                                {:else}
                                  <Eye class="w-3.5 h-3.5" />
                                {/if}
                              </button>
                            {/if}
                            {#if !selectedFile.read_error}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                disabled={isRevealing}
                                onclick={() => startEdit(entry.key)}
                                aria-label={`Edit ${entry.key}`}
                                title="Edit value"
                                data-testid="env-edit-btn"
                              >
                                <Pencil class="w-3.5 h-3.5" />
                              </button>
                            {/if}
                          {/if}
                        </div>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            {/if}
          </div>
        {/if}
      </section>
    </div>
  {/if}
</div>
