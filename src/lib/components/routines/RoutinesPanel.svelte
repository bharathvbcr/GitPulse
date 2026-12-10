<script lang="ts">
  import { onMount } from "svelte";
  import { Clock, Play, Plus, RefreshCw, ShieldCheck, Square, Trash2 } from "@lucide/svelte";
  import Checkbox from "../Checkbox.svelte";
  import { currentRepoPath } from "../../stores/repoStore";
  import { explainError, newID } from "../../workbench/client";
  import {
    SCHEDULE_PRESETS,
    deleteRoutine,
    describeSchedule,
    formatUnixTimestamp,
    getRoutinesStatus,
    installRoutineService,
    listRoutines,
    putRoutine,
    runRoutineNow,
    startRoutineService,
    stopRoutineService,
    type GitHubTriggerFilter,
    type RoutineProvider,
    type RoutineRecord,
    type RoutineRunRecord,
    type RoutineScheduleKind,
    type RoutineServiceStatus,
    type RoutinesStatusResult,
  } from "../../workbench/routines";

  let { active = true }: { active?: boolean } = $props();

  let status = $state<RoutinesStatusResult | null>(null);
  let routines = $state<RoutineRecord[]>([]);
  let runs = $state<RoutineRunRecord[]>([]);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // New routine form state
  let showCreator = $state(false);
  let name = $state("");
  let scheduleKind = $state<RoutineScheduleKind>("cron");
  let preset = $state<string>("@daily");
  let customCron = $state("0 2 * * *");
  let provider = $state<RoutineProvider>("claude");
  let prompt = $state("");
  let worktree = $state(true);
  let filterLabel = $state("");
  let filterAuthor = $state("");
  let filterBaseBranch = $state("");

  const effectiveCron = $derived(preset === "custom" ? customCron.trim() : preset);
  const service = $derived<RoutineServiceStatus | null>(status?.service ?? null);

  async function refresh() {
    const repository = $currentRepoPath || undefined;
    loading = true;
    error = null;
    try {
      const [nextStatus, nextList] = await Promise.all([
        getRoutinesStatus(repository),
        listRoutines(repository, true, 25),
      ]);
      status = nextStatus;
      routines = nextList.routines;
      runs = nextList.runs.length > 0 ? nextList.runs : nextStatus.recent_runs;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (active) void refresh();
  });

  onMount(() => {
    if (active) void refresh();
  });

  async function handleServiceAction(action: "install" | "start" | "stop") {
    busy = true;
    error = null;
    notice = null;
    try {
      const next =
        action === "install"
          ? await installRoutineService()
          : action === "start"
            ? await startRoutineService()
            : await stopRoutineService();
      if (status) {
        status = { ...status, service: next };
      }
      notice =
        action === "stop"
          ? "Background routine service stopped."
          : `Background routine service is ${next.running ? "running" : "installed"} via ${next.manager}.`;
      await refresh();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function handleCreateRoutine(event: SubmitEvent) {
    event.preventDefault();
    const repository = $currentRepoPath;
    if (!repository) {
      error = "Open a trusted repository before creating a routine.";
      return;
    }
    if (!name.trim() || !prompt.trim()) {
      error = "Provide both a routine name and instructions.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const filter: GitHubTriggerFilter | null =
        scheduleKind === "github_pr"
          ? {
              label: filterLabel.trim() || null,
              author: filterAuthor.trim() || null,
              base_branch: filterBaseBranch.trim() || null,
            }
          : null;
      const saved = await putRoutine({
        id: `rtn_${newID().slice(0, 16)}`,
        name: name.trim(),
        repo_path: repository,
        schedule_kind: scheduleKind,
        cron_expr: scheduleKind === "cron" ? effectiveCron : "@daily",
        github_filter: filter,
        prompt: prompt.trim(),
        provider,
        worktree,
        enabled: true,
      });
      name = "";
      prompt = "";
      filterLabel = "";
      filterAuthor = "";
      filterBaseBranch = "";
      showCreator = false;
      notice = `Saved routine "${saved.name}".`;
      await refresh();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function handleToggleEnabled(routine: RoutineRecord, enabled: boolean) {
    busy = true;
    error = null;
    try {
      await putRoutine({
        id: routine.id,
        name: routine.name,
        repo_path: routine.repo_path,
        schedule_kind: routine.schedule_kind,
        cron_expr: routine.cron_expr,
        github_filter: routine.github_filter ?? null,
        prompt: routine.prompt,
        provider: routine.provider,
        worktree: routine.worktree,
        enabled,
      });
      await refresh();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function handleRunNow(routine: RoutineRecord) {
    busy = true;
    error = null;
    notice = null;
    try {
      const run = await runRoutineNow(routine.id, routine.repo_path);
      notice = `Routine "${routine.name}" finished with status: ${run.status}.`;
      await refresh();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function handleDelete(routine: RoutineRecord) {
    busy = true;
    error = null;
    notice = null;
    try {
      await deleteRoutine(routine.id, routine.repo_path);
      notice = `Removed routine "${routine.name}".`;
      await refresh();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  function serviceStateLabel(svc: RoutineServiceStatus | null): string {
    if (!svc) return "Checking…";
    if (svc.running) return "Running";
    if (svc.installed) return "Installed (stopped)";
    return "Not installed";
  }

  function serviceStateTone(svc: RoutineServiceStatus | null): string {
    if (!svc) return "neutral";
    if (svc.running) return "ok";
    if (svc.installed) return "warn";
    return "neutral";
  }

  function runStatusTone(runStatus: string): string {
    switch (runStatus) {
      case "succeeded":
      case "running":
        return "ok";
      case "auth_required":
      case "failed":
        return "danger";
      case "skipped":
        return "warn";
      default:
        return "neutral";
    }
  }

  function runStatusLabel(runStatus: string): string {
    switch (runStatus) {
      case "succeeded":
        return "Completed";
      case "auth_required":
        return "Credentials required";
      case "skipped":
        return "Deferred";
      case "failed":
        return "Failed";
      case "running":
        return "Running";
      default:
        return runStatus;
    }
  }
</script>

<section class="routines-panel gp-card" aria-label="Background Routines" data-testid="routines-panel">
  <header class="routines-header">
    <div class="header-title">
      <Clock size={15} aria-hidden="true" />
      <strong>Routines</strong>
      <span class="subtitle">Headless background scheduler with OS wake timers</span>
    </div>
    <div class="header-actions">
      <button type="button" class="gp-btn" data-size="sm" onclick={() => { showCreator = !showCreator; }} disabled={busy}>
        <Plus size={12} aria-hidden="true" />
        {showCreator ? "Close form" : "New routine"}
      </button>
      <button type="button" class="gp-icon-btn" aria-label="Refresh routines" title="Refresh" onclick={() => void refresh()} disabled={loading || busy}>
        <RefreshCw size={13} aria-hidden="true" />
      </button>
    </div>
  </header>

  {#if error}
    <p class="banner error" role="alert">{error}</p>
  {/if}
  {#if notice}
    <p class="banner info" role="status">{notice}</p>
  {/if}

  <div class="service-card" data-testid="routine-service-card">
    <div class="service-meta">
      <div class="service-headline">
        <ShieldCheck size={14} aria-hidden="true" />
        <strong>Background daemon service</strong>
        <span class="gp-chip" data-tone={serviceStateTone(service)}>
          {serviceStateLabel(service)}
        </span>
      </div>
      <div class="service-details">
        <span>Manager: {service?.manager ?? "detecting…"}</span>
        {#if service?.pid}<span>PID {service.pid}</span>{/if}
        {#if service?.version}<span>v{service.version}</span>{/if}
        <span>Next wake: {formatUnixTimestamp(status?.next_wake_at)}</span>
        <span>Active runs: {status?.active_runs ?? 0}</span>
      </div>
      {#if service?.note}
        <p class="service-note">{service.note}</p>
      {/if}
    </div>
    <div class="service-actions">
      {#if !service?.installed}
        <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={() => void handleServiceAction("install")} disabled={busy}>
          Install &amp; enable
        </button>
      {:else if !service?.running}
        <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={() => void handleServiceAction("start")} disabled={busy}>
          <Play size={12} aria-hidden="true" />
          Start service
        </button>
      {:else}
        <button type="button" class="gp-btn" data-variant="secondary" data-size="sm" onclick={() => void handleServiceAction("stop")} disabled={busy}>
          <Square size={12} aria-hidden="true" />
          Stop service
        </button>
      {/if}
    </div>
  </div>

  {#if showCreator}
    <form class="creator-form" onsubmit={handleCreateRoutine} data-testid="routine-creator-form">
      <div class="form-grid">
        <label class="field-group">
          <span>Routine name</span>
          <input class="gp-field" type="text" bind:value={name} maxlength="160" placeholder="Nightly test triage" required />
        </label>
        <label class="field-group">
          <span>Trigger type</span>
          <select class="gp-select" bind:value={scheduleKind}>
            <option value="cron">Cron schedule</option>
            <option value="github_pr">GitHub pull request</option>
          </select>
        </label>
        <label class="field-group">
          <span>Agent provider</span>
          <select class="gp-select" bind:value={provider}>
            <option value="claude">Claude</option>
            <option value="codex">Codex</option>
            <option value="grok">Grok</option>
            <option value="agy">Antigravity</option>
          </select>
        </label>
      </div>

      {#if scheduleKind === "cron"}
        <div class="form-grid">
          <label class="field-group">
            <span>Schedule preset</span>
            <select class="gp-select" bind:value={preset}>
              {#each SCHEDULE_PRESETS as item}
                <option value={item.value}>{item.label}</option>
              {/each}
            </select>
          </label>
          {#if preset === "custom"}
            <label class="field-group">
              <span>5-field cron (UTC)</span>
              <input class="gp-field" type="text" bind:value={customCron} placeholder="0 2 * * *" required />
            </label>
          {/if}
        </div>
      {:else}
        <div class="form-grid">
          <label class="field-group">
            <span>Label filter</span>
            <input class="gp-field" type="text" bind:value={filterLabel} placeholder="needs-triage" />
          </label>
          <label class="field-group">
            <span>Author filter</span>
            <input class="gp-field" type="text" bind:value={filterAuthor} placeholder="dependabot" />
          </label>
          <label class="field-group">
            <span>Base branch</span>
            <input class="gp-field" type="text" bind:value={filterBaseBranch} placeholder="main" />
          </label>
        </div>
      {/if}

      <label class="field-group">
        <span>Task instructions</span>
        <textarea class="gp-field-multi" rows="3" bind:value={prompt} placeholder="Run the test suite, diagnose failures, and post a summary in the Inbox." required></textarea>
      </label>

      <div class="creator-footer">
        <Checkbox label="Run in an isolated git worktree" checked={worktree} onchange={(next) => { worktree = next; }} />
        <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !name.trim() || !prompt.trim()}>
          Save routine
        </button>
      </div>
    </form>
  {/if}

  <div class="routines-columns">
    <div class="column" data-testid="routines-definitions">
      <div class="section-label">Definitions ({routines.length})</div>
      {#if routines.length === 0}
        <p class="empty-copy">No routines configured for this repository yet. Create one to run scheduled background work even when Waylode is closed.</p>
      {:else}
        <div class="card-list">
          {#each routines as routine (routine.id)}
            <article class="item-card">
              <div class="item-main">
                <div class="item-top">
                  <strong>{routine.name}</strong>
                  <span class="gp-chip" data-tone="neutral">{routine.provider}</span>
                  {#if routine.worktree}<span class="gp-chip" data-tone="neutral">Isolated worktree</span>{/if}
                </div>
                <div class="item-sub">
                  <span>{describeSchedule(routine)}</span>
                  <span>Next wake: {routine.enabled ? formatUnixTimestamp(routine.next_run_at) : "Paused"}</span>
                </div>
                {#if routine.github_filter && (routine.github_filter.label || routine.github_filter.author || routine.github_filter.base_branch)}
                  <div class="item-sub">
                    {#if routine.github_filter.label}<span>Label: {routine.github_filter.label}</span>{/if}
                    {#if routine.github_filter.author}<span>Author: {routine.github_filter.author}</span>{/if}
                    {#if routine.github_filter.base_branch}<span>Base: {routine.github_filter.base_branch}</span>{/if}
                  </div>
                {/if}
                {#if routine.last_error}
                  <p class="item-error">{routine.last_error}</p>
                {/if}
              </div>
              <div class="item-controls">
                <Checkbox label="Enabled" checked={routine.enabled} onchange={(next) => void handleToggleEnabled(routine, next)} />
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleRunNow(routine)} disabled={busy}>
                  <Play size={11} aria-hidden="true" />
                  Run now
                </button>
                <button type="button" class="gp-icon-btn" aria-label={`Delete ${routine.name}`} title="Delete routine" onclick={() => void handleDelete(routine)} disabled={busy}>
                  <Trash2 size={12} aria-hidden="true" />
                </button>
              </div>
            </article>
          {/each}
        </div>
      {/if}
    </div>

    <div class="column" data-testid="routines-run-logs">
      <div class="section-label">Synced run logs ({runs.length})</div>
      {#if runs.length === 0}
        <p class="empty-copy">No routine runs recorded yet. Completed headless runs sync automatically to this list and the Inbox.</p>
      {:else}
        <div class="card-list">
          {#each runs as run (run.id)}
            <article class="item-card">
              <div class="item-main">
                <div class="item-top">
                  <strong>{run.routine_name}</strong>
                  <span class="gp-chip" data-tone={runStatusTone(run.status)}>{runStatusLabel(run.status)}</span>
                  <span class="gp-chip" data-tone="neutral">{run.trigger_source}</span>
                </div>
                <div class="item-sub">
                  <span>Started: {formatUnixTimestamp(run.started_at)}</span>
                  {#if run.finished_at}<span>Finished: {formatUnixTimestamp(run.finished_at)}</span>{/if}
                </div>
                {#if run.error_message}
                  <p class="item-error">{run.error_message}</p>
                {:else if run.summary}
                  <p class="item-summary">{run.summary}</p>
                {/if}
              </div>
            </article>
          {/each}
        </div>
      {/if}
    </div>
  </div>
</section>

<style>
  .routines-panel {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 14px;
    font-size: var(--text-xs);
    color: rgb(var(--c-text));
  }
  .routines-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .header-title, .header-actions, .service-headline, .service-details, .service-actions, .item-top, .item-sub, .item-controls, .creator-footer {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .subtitle, .service-details, .service-note, .item-sub, .empty-copy, .item-summary {
    color: rgb(var(--c-text-muted));
  }
  .service-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding: 10px 12px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md);
  }
  .service-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .service-note {
    margin: 2px 0 0;
    font-size: var(--text-meta);
  }
  .banner {
    margin: 0;
    padding: 8px 10px;
    border-radius: var(--gp-r-md);
    border: 1px solid rgb(var(--c-border));
  }
  .banner.error {
    color: rgb(var(--c-danger));
    border-color: rgb(var(--c-danger));
  }
  .banner.info {
    color: rgb(var(--c-text));
  }
  .creator-form {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 10px 12px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md);
  }
  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: 10px;
  }
  .field-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .creator-footer {
    justify-content: space-between;
  }
  .routines-columns {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
    gap: 12px;
  }
  .column {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .section-label {
    font-weight: 600;
    font-size: var(--text-xs);
    color: rgb(var(--c-text));
  }
  .card-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .item-card {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
    padding: 9px 11px;
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md);
  }
  .item-main {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
    min-width: 200px;
  }
  .item-error {
    margin: 2px 0 0;
    color: rgb(var(--c-danger));
    font-size: var(--text-meta);
  }
  .item-summary {
    margin: 2px 0 0;
    font-size: var(--text-meta);
  }
  .empty-copy {
    margin: 4px 0;
    line-height: 1.5;
  }
</style>
