<script lang="ts">
  import { onMount } from "svelte";
  import { scale } from "svelte/transition";
  import { Clock, Copy, Play, Plus, Trash2, X } from "@lucide/svelte";
  import Skeleton from "./Skeleton.svelte";
  import { cardScale, cardScaleOut } from "../ui/transitions";
  import { LAYERS } from "../ui/layers";
  import { copyText } from "../desktop/clipboard";
  import { explainError, newID } from "../workbench/client";
  import {
    deleteRoutine,
    listRoutines,
    ROUTINE_PROVIDER_LABELS,
    ROUTINE_PROVIDERS,
    runRoutineOnce,
    saveRoutine,
    type RoutineProvider,
    type RoutineTemplate,
  } from "../workbench/routines";
  import {
    generateCliCommand,
    generateCronCommand,
    generateGitHubActionsYaml,
    SCHEDULE_PRESET_LABELS,
    SCHEDULE_PRESETS,
    slugifyRoutineId,
    type SchedulePreset,
  } from "../workbench/routineGenerators";

  export interface RoutineRepoOption {
    name: string;
    path: string;
  }

  let {
    active = true,
    repositories = [],
    onrun,
  }: {
    active?: boolean;
    repositories?: RoutineRepoOption[];
    onrun?: () => void;
  } = $props();

  let opened = $state(false);
  let loading = $state(false);
  let saving = $state(false);
  let runningId = $state<string | null>(null);
  let routines = $state<RoutineTemplate[]>([]);
  let selectedId = $state<string | null>(null);
  let creating = $state(false);
  let error = $state("");
  let note = $state("");

  // Form state
  let formId = $state("");
  let formName = $state("");
  let formPrompt = $state("");
  let formRepository = $state("");
  let formProvider = $state<RoutineProvider>("claude");
  let formModel = $state("");
  let formBranchTarget = $state("");
  let formRevision = $state<number | undefined>(undefined);

  // Export state
  let exportMode = $state<"github" | "cron">("github");
  let schedulePreset = $state<SchedulePreset>("weekdays");
  let prLabel = $state("");

  let disposed = false;
  let container: HTMLElement | undefined = $state();
  let trigger: HTMLButtonElement | undefined = $state();
  const panelId = `task-routines-${newID()}`;

  const selectedRoutine = $derived(
    selectedId ? routines.find((r) => r.id === selectedId) ?? null : null,
  );

  const generatedOutput = $derived.by(() => {
    if (!selectedRoutine) return "";
    try {
      if (exportMode === "github") {
        return generateGitHubActionsYaml(
          {
            id: selectedRoutine.id,
            name: selectedRoutine.name,
            provider: selectedRoutine.provider,
            branch_target: selectedRoutine.branch_target,
          },
          { schedule: schedulePreset, prLabel },
        );
      }
      return `${generateCronCommand(selectedRoutine.id, schedulePreset)}\n# Or run directly:\n${generateCliCommand(selectedRoutine.id)}`;
    } catch (cause) {
      return `# ${explainError(cause)}`;
    }
  });

  onMount(() => {
    const outside = (event: PointerEvent) => {
      if (active && opened && event.target instanceof Node && !container?.contains(event.target)) {
        dismiss(false);
      }
    };
    const escape = (event: KeyboardEvent) => {
      if (active && opened && event.key === "Escape" && !saving) {
        event.preventDefault();
        event.stopPropagation();
        dismiss(true);
      }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape, true);
    return () => {
      disposed = true;
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape, true);
    };
  });

  function populateForm(routine: RoutineTemplate) {
    creating = false;
    selectedId = routine.id;
    formId = routine.id;
    formName = routine.name;
    formPrompt = routine.prompt;
    formRepository = routine.repository;
    formProvider = routine.provider;
    formModel = routine.model ?? "";
    formBranchTarget = routine.branch_target ?? "";
    formRevision = routine.revision;
  }

  function startNewRoutine() {
    creating = true;
    selectedId = null;
    formId = "";
    formName = "";
    formPrompt = "";
    formRepository = repositories[0]?.path ?? "";
    formProvider = "claude";
    formModel = "";
    formBranchTarget = "";
    formRevision = undefined;
    error = "";
    note = "";
  }

  async function load() {
    if (loading) return;
    loading = true;
    error = "";
    try {
      const items = await listRoutines();
      if (disposed) return;
      routines = items;
      if (selectedId) {
        const refreshed = items.find((r) => r.id === selectedId);
        if (refreshed) {
          populateForm(refreshed);
        } else if (items.length > 0) {
          populateForm(items[0]);
        } else {
          startNewRoutine();
        }
      } else if (items.length > 0 && !creating) {
        populateForm(items[0]);
      } else if (items.length === 0) {
        startNewRoutine();
      }
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) loading = false;
    }
  }

  async function handleSave() {
    if (saving) return;
    const trimmedName = formName.trim();
    const trimmedPrompt = formPrompt.trim();
    const trimmedRepo = formRepository.trim();
    const effectiveId = (creating ? formId.trim() || slugifyRoutineId(trimmedName) : formId.trim());
    if (!trimmedName || !trimmedPrompt || !trimmedRepo || !effectiveId) {
      error = "Name, repository path, and prompt are required.";
      return;
    }
    saving = true;
    error = "";
    note = "";
    try {
      const saved = await saveRoutine({
        id: effectiveId,
        name: trimmedName,
        prompt: trimmedPrompt,
        repository: trimmedRepo,
        provider: formProvider,
        model: formModel.trim() || null,
        branch_target: formBranchTarget.trim() || null,
        expected_revision: creating ? 0 : formRevision,
      });
      if (disposed) return;
      const next = routines.filter((r) => r.id !== saved.id);
      routines = [saved, ...next];
      populateForm(saved);
      note = `Saved routine "${saved.name}".`;
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) saving = false;
    }
  }

  async function handleDelete(id: string) {
    if (saving) return;
    saving = true;
    error = "";
    note = "";
    try {
      await deleteRoutine(id);
      if (disposed) return;
      routines = routines.filter((r) => r.id !== id);
      if (routines.length > 0) {
        populateForm(routines[0]);
      } else {
        startNewRoutine();
      }
      note = "Routine deleted.";
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) saving = false;
    }
  }

  async function handleRunOnce(routine: RoutineTemplate) {
    if (runningId) return;
    runningId = routine.id;
    error = "";
    note = "";
    try {
      const result = await runRoutineOnce(routine.id);
      if (disposed) return;
      const branchText = result.branch ? ` on ${result.branch}` : "";
      note = `Started routine "${routine.name}"${branchText}.`;
      onrun?.();
      await load();
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) runningId = null;
    }
  }

  async function handleCopyExport() {
    if (!generatedOutput) return;
    const copied = await copyText(generatedOutput);
    if (!disposed) {
      note = copied
        ? exportMode === "github"
          ? "Copied GitHub Actions workflow YAML."
          : "Copied local cron command."
        : "Clipboard copy failed.";
    }
  }

  function toggle() {
    if (saving) return;
    opened = !opened;
    if (opened) void load();
  }

  function dismiss(restoreFocus: boolean) {
    if (saving) return;
    opened = false;
    if (restoreFocus) trigger?.focus();
  }
</script>

<section bind:this={container} class="routines" aria-label="Headless routines">
  <button
    bind:this={trigger}
    type="button"
    class="gp-btn inline-flex items-center gap-1.5"
    data-size="sm"
    data-testid="task-routines-toggle"
    aria-expanded={opened}
    aria-controls={panelId}
    disabled={saving}
    onclick={toggle}
  >
    <Clock size={12} aria-hidden="true" />
    Routines
    {#if routines.length > 0}<span class="count">{routines.length}</span>{/if}
  </button>

  {#if opened}
    <div
      id={panelId}
      class="popover gp-card shadow-float"
      data-testid="task-routines-popover"
      style={`z-index: ${LAYERS.MENU}`}
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
    >
      <div class="heading">
        <strong>Routines</strong>
        <div class="heading-actions">
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            data-testid="routine-new-btn"
            onclick={startNewRoutine}
            disabled={saving}
          >
            <Plus size={12} aria-hidden="true" />
            New
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close routines"
            data-size="sm"
            disabled={saving}
            onclick={() => dismiss(true)}
          >
            <X size={12} aria-hidden="true" />
          </button>
        </div>
      </div>

      <p class="intro">
        Save reusable agent templates to run on demand, from local cron, or in GitHub Actions. Branches use the
        <code>gitpulse/</code> prefix so CI outcomes surface in the Attention Inbox.
      </p>

      {#if loading}
        <div role="status" aria-label="Loading routines">
          <Skeleton variant="text" count={2} />
        </div>
      {/if}

      {#if routines.length > 0}
        <div class="routine-list" role="list" aria-label="Saved routines">
          {#each routines as item (item.id)}
            <div class="routine-row" class:selected={!creating && selectedId === item.id} role="listitem">
              <button
                type="button"
                class="routine-select"
                onclick={() => {
                  populateForm(item);
                  error = "";
                  note = "";
                }}
              >
                <span class="routine-name">{item.name}</span>
                <span class="routine-meta">
                  {ROUTINE_PROVIDER_LABELS[item.provider]}
                  {#if item.branch_target}· {item.branch_target}{/if}
                  {#if item.last_run}· {item.last_run.status}{/if}
                </span>
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                title="Run routine once"
                aria-label={`Run ${item.name} once`}
                data-size="sm"
                data-testid={`routine-run-${item.id}`}
                disabled={runningId !== null || saving}
                onclick={() => void handleRunOnce(item)}
              >
                <Play size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                title="Delete routine"
                aria-label={`Delete ${item.name}`}
                data-size="sm"
                disabled={saving}
                onclick={() => void handleDelete(item.id)}
              >
                <Trash2 size={12} aria-hidden="true" />
              </button>
            </div>
          {/each}
        </div>
      {/if}

      <fieldset disabled={saving} class="editor">
        <div class="pair">
          <label>
            Name
            <input
              class="gp-field"
              data-testid="routine-name-input"
              bind:value={formName}
              maxlength="120"
              placeholder="Nightly test triage"
            />
          </label>
          <label>
            Provider
            <select class="gp-select" data-testid="routine-provider-select" bind:value={formProvider}>
              {#each ROUTINE_PROVIDERS as p}
                <option value={p}>{ROUTINE_PROVIDER_LABELS[p]}</option>
              {/each}
            </select>
          </label>
        </div>

        <label>
          Repository path
          {#if repositories.length > 0}
            <select
              class="gp-select"
              aria-label="Choose open repository"
              value={repositories.some((r) => r.path === formRepository) ? formRepository : ""}
              onchange={(event) => {
                if (event.currentTarget.value) formRepository = event.currentTarget.value;
              }}
            >
              <option value="">Custom path…</option>
              {#each repositories as repo (repo.path)}
                <option value={repo.path}>{repo.name} ({repo.path})</option>
              {/each}
            </select>
          {/if}
          <input
            class="gp-field"
            data-testid="routine-repo-input"
            bind:value={formRepository}
            maxlength="4096"
            placeholder="/path/to/trusted/repository"
          />
        </label>

        <div class="pair">
          <label>
            Model (optional)
            <input
              class="gp-field"
              bind:value={formModel}
              maxlength="128"
              placeholder="Provider default"
            />
          </label>
          <label>
            Target branch (optional)
            <input
              class="gp-field"
              bind:value={formBranchTarget}
              maxlength="128"
              placeholder="main"
            />
          </label>
        </div>

        <label>
          Prompt
          <textarea
            class="gp-field-multi"
            data-testid="routine-prompt-input"
            bind:value={formPrompt}
            rows="3"
            placeholder="Describe what the agent should inspect or fix in an isolated worktree…"
          ></textarea>
        </label>

        <div class="actions">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="routine-save-btn"
            disabled={saving || !formName.trim() || !formPrompt.trim() || !formRepository.trim()}
            onclick={() => void handleSave()}
          >
            {creating ? "Save routine" : "Update routine"}
          </button>
          {#if selectedRoutine}
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-variant="secondary"
              data-size="sm"
              disabled={runningId !== null || saving}
              onclick={() => void handleRunOnce(selectedRoutine)}
            >
              <Play size={12} aria-hidden="true" />
              {runningId === selectedRoutine.id ? "Starting…" : "Run once"}
            </button>
          {/if}
        </div>
      </fieldset>

      {#if selectedRoutine}
        <div class="export-box">
          <div class="export-header">
            <div class="gp-segmented" role="group" aria-label="Export format">
              <button
                type="button"
                class="gp-seg-btn"
                data-active={exportMode === "github"}
                data-testid="routine-export-github"
                onclick={() => {
                  exportMode = "github";
                }}
              >
                GitHub Actions YAML
              </button>
              <button
                type="button"
                class="gp-seg-btn"
                data-active={exportMode === "cron"}
                data-testid="routine-export-cron"
                onclick={() => {
                  exportMode = "cron";
                }}
              >
                Local cron
              </button>
            </div>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              data-testid="routine-copy-export"
              onclick={() => void handleCopyExport()}
            >
              <Copy size={12} aria-hidden="true" />
              Copy
            </button>
          </div>

          <div class="pair">
            <label>
              Schedule
              <select class="gp-select" bind:value={schedulePreset}>
                {#each SCHEDULE_PRESETS as preset}
                  <option value={preset}>{SCHEDULE_PRESET_LABELS[preset]}</option>
                {/each}
              </select>
            </label>
            {#if exportMode === "github"}
              <label>
                PR label trigger (optional)
                <input
                  class="gp-field"
                  bind:value={prLabel}
                  maxlength="64"
                  placeholder="waylode-routine"
                />
              </label>
            {/if}
          </div>

          <pre class="code-preview" data-testid="routine-export-preview"><code>{generatedOutput}</code></pre>
        </div>
      {/if}

      {#if error}<p role="alert" class="alert">{error}</p>{/if}
      {#if note}<p role="status" class="status">{note}</p>{/if}
    </div>
  {/if}
</section>

<style>
  .routines {
    position: relative;
    font-size: var(--text-xs);
  }
  .count {
    color: rgb(var(--c-text-muted));
    font-size: var(--text-meta);
  }
  .popover {
    position: absolute;
    right: 0;
    top: calc(100% + 6px);
    width: min(440px, 82vw);
    padding: 10px 12px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md);
    max-height: min(620px, calc(100vh - 140px));
    overflow: auto;
    display: grid;
    gap: 8px;
  }
  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .heading-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .intro {
    margin: 0;
    line-height: 1.45;
    color: rgb(var(--c-text-muted));
  }
  .routine-list {
    display: grid;
    gap: 4px;
    max-height: 132px;
    overflow: auto;
  }
  .routine-row {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 4px 6px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-sm);
  }
  .routine-row.selected {
    border-color: rgb(var(--c-accent));
  }
  .routine-select {
    flex: 1;
    min-width: 0;
    text-align: left;
    background: transparent;
    border: 0;
    padding: 0;
    color: inherit;
    cursor: pointer;
    display: grid;
    gap: 1px;
  }
  .routine-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .routine-meta {
    color: rgb(var(--c-text-muted));
    font-size: var(--text-meta);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .editor {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 8px;
  }
  .editor:disabled {
    opacity: 0.55;
  }
  .editor label,
  .export-box label {
    display: grid;
    gap: 4px;
    color: rgb(var(--c-text-muted));
  }
  .pair {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .pair label {
    flex: 1;
    min-width: 150px;
  }
  .actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .export-box {
    border-top: 1px solid rgb(var(--c-border));
    padding-top: 8px;
    display: grid;
    gap: 8px;
  }
  .export-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .code-preview {
    margin: 0;
    padding: 8px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-sm);
    font-size: var(--text-meta);
    line-height: 1.4;
    max-height: 180px;
    overflow: auto;
    white-space: pre;
  }
  .alert {
    margin: 0;
    color: rgb(var(--c-danger));
  }
  .status {
    margin: 0;
    color: rgb(var(--c-text-muted));
  }
</style>
