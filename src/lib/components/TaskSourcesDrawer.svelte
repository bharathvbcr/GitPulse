<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    Code,
    ExternalLink,
    Kanban,
    LayoutGrid,
    RefreshCw,
    SlidersHorizontal,
    X,
  } from "@lucide/svelte";
  import {
    configureTaskSource,
    getTaskSourcesStatus,
    syncTaskSource,
    type ExternalSourceStatus,
    type NormalizedExternalTask,
    type SourceSyncReport,
    type TaskSourceKind,
  } from "../workbench/taskSources";
  import { newID, putTask, type Task } from "../workbench/client";
  import { currentRepoPath } from "../stores/repoStore";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { formatError } from "../ui/formatError";
  import { openExternal } from "../desktop/openExternal";
  import Checkbox from "./Checkbox.svelte";

  let {
    isOpen = false,
    repositoryId = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    repositoryId?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let sources = $state<ExternalSourceStatus[]>([]);
  let loading = $state(false);
  let syncingKind = $state<TaskSourceKind | null>(null);
  let configuringKind = $state<TaskSourceKind | null>(null);
  let savingConfig = $state(false);
  let importing = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let lastReport = $state<SourceSyncReport | null>(null);
  let selectedKeys = $state<Set<string>>(new Set());

  // Local BYOK configuration form fields
  let cfgEnabled = $state(true);
  let cfgConsent = $state(true);
  let cfgAccountId = $state("");
  let cfgBaseUrl = $state("");
  let cfgProjectOrBoard = $state("");
  let cfgEmail = $state("");
  let cfgToken = $state("");

  async function refreshStatus() {
    loading = true;
    error = null;
    try {
      sources = await getTaskSourcesStatus();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && sources.length === 0 && !loading) {
      void refreshStatus();
    }
  });

  function openConfigure(src: ExternalSourceStatus) {
    if (configuringKind === src.kind) {
      configuringKind = null;
      return;
    }
    configuringKind = src.kind;
    cfgEnabled = src.enabled || true;
    cfgConsent = true;
    cfgAccountId = src.account_id ?? `${src.kind}-local`;
    cfgBaseUrl = src.base_url ?? "";
    cfgProjectOrBoard = src.project_or_board ?? "";
    cfgEmail = src.email ?? "";
    cfgToken = "";
    error = null;
    notice = null;
  }

  async function handleSaveConfig(kind: TaskSourceKind) {
    savingConfig = true;
    error = null;
    notice = null;
    try {
      const updated = await configureTaskSource({
        kind,
        enabled: cfgEnabled,
        consent: cfgConsent,
        account_id: cfgAccountId.trim() || null,
        base_url: cfgBaseUrl.trim() || null,
        project_or_board: cfgProjectOrBoard.trim() || null,
        email: cfgEmail.trim() || null,
        token: cfgToken.trim() || null,
      });
      sources = sources.map((s) => (s.kind === updated.kind ? updated : s));
      cfgToken = "";
      configuringKind = null;
      notice = `Saved local BYOK configuration for ${updated.label}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      savingConfig = false;
    }
  }

  async function handleSync(kind: TaskSourceKind) {
    const repo = $currentRepoPath ?? "";
    syncingKind = kind;
    error = null;
    notice = null;
    try {
      const report = await syncTaskSource(kind, repo, { limit: 25 });
      lastReport = report;
      selectedKeys = new Set(report.tasks.map((t) => t.dedup_key));
      notice = `Synced ${report.fetched} sanitized ${report.fetched === 1 ? "item" : "items"} from ${kind}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      syncingKind = null;
    }
  }

  function toggleTask(dedupKey: string) {
    const next = new Set(selectedKeys);
    if (next.has(dedupKey)) next.delete(dedupKey);
    else next.add(dedupKey);
    selectedKeys = next;
  }

  const selectedTasks = $derived<NormalizedExternalTask[]>(
    (lastReport?.tasks ?? []).filter((t) => selectedKeys.has(t.dedup_key)),
  );

  async function handleImportSelected() {
    if (selectedTasks.length === 0) return;
    importing = true;
    error = null;
    notice = null;
    try {
      const created: Task[] = [];
      for (const item of selectedTasks) {
        const descLines = [
          item.snippet_clean,
          item.external_url ? `Source: ${item.external_url}` : "",
        ].filter(Boolean);
        const saved = await putTask({
          id: newID(),
          title: item.title_clean,
          description: descLines.join("\n\n"),
          kind: "issue",
          status: item.state.toLowerCase() === "closed" ? "done" : "backlog",
          priority: 2,
          labels: item.labels,
          repository_ids: repositoryId ? [repositoryId] : [],
          primary_repository_id: repositoryId ?? "",
          position: Date.now(),
        });
        created.push(saved);
      }
      notice = `Imported ${created.length} ${created.length === 1 ? "task" : "tasks"} onto the board.`;
      selectedKeys = new Set();
      onImported?.(created);
    } catch (err) {
      error = formatError(err);
    } finally {
      importing = false;
    }
  }

  function stateLabel(state: string): string {
    if (state === "ready") return "Connected";
    if (state === "disabled") return "Disabled";
    return "Needs setup";
  }

  function stateTone(state: string): string {
    if (state === "ready") return "ok";
    if (state === "disabled") return "neutral";
    return "warn";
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
      aria-labelledby="external-task-sources-title"
      class="gp-card w-full max-w-3xl max-h-[85vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="task-sources-drawer"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div>
          <h2 id="external-task-sources-title" class="text-sm font-semibold text-textPrimary">
            External Task Sources
          </h2>
          <p class="text-micro text-textMuted">
            100% local BYOK provider connections with HTTPS-only validation and secret scrubbing.
          </p>
        </div>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={loading}
            onclick={() => void refreshStatus()}
          >
            <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
            <span>Refresh</span>
          </button>
          <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
            <X size={14} />
          </button>
        </div>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {:else if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

        <div class="flex flex-col gap-2">
          {#each sources as src (src.kind)}
            <div class="gp-card p-3 bg-background/40 flex flex-col gap-2.5" data-testid={`task-source-row-${src.kind}`}>
              <div class="flex items-center justify-between gap-3 flex-wrap">
                <div class="flex items-center gap-2.5 min-w-0">
                  <div class="w-7 h-7 rounded bg-surface flex items-center justify-center text-accent shrink-0">
                    {#if src.kind === "github"}
                      <Code size={14} />
                    {:else if src.kind === "jira"}
                      <Kanban size={14} />
                    {:else}
                      <LayoutGrid size={14} />
                    {/if}
                  </div>
                  <div class="min-w-0">
                    <div class="text-xs font-medium text-textPrimary flex items-center gap-2 flex-wrap">
                      <span>{src.label}</span>
                      <span class="gp-chip" data-tone={stateTone(src.state)}>
                        {stateLabel(src.state)}
                      </span>
                    </div>
                    {#if src.reason}
                      <p class="text-micro text-textMuted truncate">{src.reason}</p>
                    {:else if src.project_or_board}
                      <p class="text-micro font-mono text-textMuted truncate">
                        {src.base_url ?? ""} · {src.project_or_board}
                      </p>
                    {/if}
                  </div>
                </div>

                <div class="flex items-center gap-1.5 shrink-0">
                  {#if src.kind !== "github"}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => openConfigure(src)}
                      data-testid={`task-source-configure-${src.kind}`}
                    >
                      <SlidersHorizontal size={11} />
                      <span>Configure</span>
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={syncingKind === src.kind}
                    onclick={() => void handleSync(src.kind)}
                    data-testid={`task-source-sync-${src.kind}`}
                  >
                    <RefreshCw size={11} class={syncingKind === src.kind ? "animate-spin" : ""} />
                    <span>{syncingKind === src.kind ? "Syncing…" : "Sync now"}</span>
                  </button>
                </div>
              </div>

              {#if configuringKind === src.kind}
                <div class="gp-card p-3 bg-surface flex flex-col gap-2" data-testid={`task-source-form-${src.kind}`}>
                  <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
                    {#if src.kind === "jira" || src.kind === "trello"}
                      <label class="flex flex-col gap-1">
                        <span class="text-micro text-textMuted">HTTPS Base URL</span>
                        <input
                          type="url"
                          class="gp-field font-mono"
                          placeholder={src.kind === "jira" ? "https://acme.atlassian.net" : "https://api.trello.com"}
                          bind:value={cfgBaseUrl}
                        />
                      </label>
                    {/if}
                    <label class="flex flex-col gap-1">
                      <span class="text-micro text-textMuted">
                        {src.kind === "jira"
                          ? "Jira key"
                          : src.kind === "linear"
                            ? "Team key (optional)"
                            : "Board ID"}
                      </span>
                      <input
                        type="text"
                        class="gp-field font-mono"
                        placeholder={src.kind === "jira" ? "GP" : src.kind === "linear" ? "ENG" : "board-abc123"}
                        bind:value={cfgProjectOrBoard}
                      />
                    </label>
                    <label class="flex flex-col gap-1">
                      <span class="text-micro text-textMuted">Local account label</span>
                      <input
                        type="text"
                        class="gp-field font-mono"
                        bind:value={cfgAccountId}
                      />
                    </label>
                    {#if src.kind === "jira"}
                      <label class="flex flex-col gap-1">
                        <span class="text-micro text-textMuted">Jira email (optional)</span>
                        <input
                          type="email"
                          class="gp-field"
                          placeholder="dev@company.com"
                          bind:value={cfgEmail}
                        />
                      </label>
                    {/if}
                    <label class="flex flex-col gap-1 sm:col-span-2">
                      <span class="text-micro text-textMuted">
                        {src.kind === "trello"
                          ? "BYOK Keychain credentials (key:token — optional if env vars set)"
                          : "BYOK API token (stored in OS Keychain, optional if env var set)"}
                      </span>
                      <input
                        type="password"
                        class="gp-field font-mono"
                        placeholder="Leave blank to keep existing Keychain or env token"
                        bind:value={cfgToken}
                      />
                    </label>
                  </div>
                  <div class="flex items-center justify-between gap-2 flex-wrap pt-1">
                    <label class="flex items-center gap-2 text-micro text-textPrimary cursor-pointer">
                      <Checkbox
                        checked={cfgConsent}
                        ariaLabel="Allow direct HTTPS reads to this external provider"
                        onchange={(next) => (cfgConsent = next)}
                      />
                      <span>Allow direct local HTTPS reads from {src.label}</span>
                    </label>
                    <div class="flex items-center gap-1.5">
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={() => (configuringKind = null)}
                      >
                        Cancel
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={savingConfig}
                        onclick={() => void handleSaveConfig(src.kind)}
                        data-testid={`task-source-save-${src.kind}`}
                      >
                        {savingConfig ? "Saving…" : "Save"}
                      </button>
                    </div>
                  </div>
                </div>
              {/if}
            </div>
          {/each}
        </div>

        {#if lastReport}
          <div class="flex flex-col gap-2 pt-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <h3 class="gp-label">
                Synced from {lastReport.source_kind} ({lastReport.tasks.length})
              </h3>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={importing || selectedTasks.length === 0}
                onclick={() => void handleImportSelected()}
                data-testid="task-sources-import-selected-btn"
              >
                <Check size={11} />
                <span>
                  {importing
                    ? "Importing…"
                    : `Import ${selectedTasks.length} ${selectedTasks.length === 1 ? "task" : "tasks"}`}
                </span>
              </button>
            </div>
            {#if lastReport.tasks.length === 0}
              <p class="text-meta text-textMuted">No matching external items returned.</p>
            {:else}
              <ul class="flex flex-col gap-1.5 max-h-56 overflow-y-auto">
                {#each lastReport.tasks as task (task.dedup_key)}
                  <li class="gp-card p-2 bg-background/40 flex items-center justify-between gap-2">
                    <div class="flex items-center gap-2 min-w-0">
                      <Checkbox
                        checked={selectedKeys.has(task.dedup_key)}
                        ariaLabel={`Select ${task.title_clean}`}
                        onchange={() => toggleTask(task.dedup_key)}
                      />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary truncate">
                          {task.title_clean}
                        </div>
                        <div class="text-micro text-textMuted truncate">
                          #{task.external_id} · {task.state}
                          {#if task.snippet_clean} · {task.snippet_clean}{/if}
                        </div>
                      </div>
                    </div>
                    {#if task.external_url}
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        aria-label="Open external issue"
                        onclick={() => void openExternal(task.external_url!)}
                      >
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
