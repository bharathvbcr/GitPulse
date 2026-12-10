<script lang="ts">
  import { onMount } from "svelte";
  import {
    CalendarClock,
    ChevronDown,
    ChevronRight,
    ExternalLink,
    GitPullRequest,
    Pause,
    Play,
    Plus,
    RefreshCw,
    ShieldAlert,
    SquarePen,
    Trash,
    TriangleAlert,
    X,
  } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { askConfirm } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import {
    deleteRoutine,
    explainError,
    getRoutinesStatus,
    listRoutineRuns,
    listRoutines,
    newID,
    putRoutine,
    runRoutineNow,
    SCHEDULE_PRESETS,
    subscribeWorkbenchChanges,
    type PermissionMode,
    type Repository,
    type Routine,
    type RoutineRun,
    type RoutineRuntimeStatus,
    type RoutineTriggerKind,
    type SchedulePreset,
  } from "../workbench/client";
  import { MANAGED_PROVIDERS, type ManagedProvider } from "../workbench/vocabulary";

  type SafePermissionMode = Exclude<PermissionMode, "bypass">;

  interface Props {
    repositories: readonly Repository[];
    /** Currently scoped repository id (if the board is narrowed to one repo). */
    scopedRepositoryId?: string | null;
    /** Active repository path from the current tab, used as a default checkout path. */
    defaultRepoPath?: string | null;
    active?: boolean;
    onOpenTask: (taskId: string) => void;
    onClose: () => void;
  }

  let {
    repositories,
    scopedRepositoryId = null,
    defaultRepoPath = null,
    active = true,
    onOpenTask,
    onClose,
  }: Props = $props();

  const PRESET_LABELS: Record<SchedulePreset, string> = {
    hourly: "Hourly (UTC)",
    daily: "Daily · 09:00 UTC",
    weekdays: "Weekdays · 09:00 UTC",
    weekly: "Weekly · Mon 09:00 UTC",
    custom: "Custom cron (UTC)",
  };

  const TRIGGER_LABELS: Record<RoutineTriggerKind, string> = {
    schedule: "Schedule",
    github_pr: "GitHub PR",
    github_ci_failure: "GitHub CI Failure",
  };

  const ROUTINE_PROVIDERS: readonly ManagedProvider[] = MANAGED_PROVIDERS;
  const PROVIDER_LABELS: Record<ManagedProvider, string> = {
    codex: "Codex",
    claude: "Claude",
    agy: "Antigravity",
  };

  const PERMISSION_LABELS: Record<SafePermissionMode, string> = {
    inspect: "Inspect (read-only)",
    ask: "Ask before edits",
    edit: "Edit files",
    auto_review: "Auto-review",
    preapproved: "Preapproved",
  };
  const SAFE_PERMISSION_MODES: readonly SafePermissionMode[] = [
    "inspect",
    "ask",
    "edit",
    "auto_review",
    "preapproved",
  ];

  let routines = $state<Routine[]>([]);
  let statuses = $state<Record<string, RoutineRuntimeStatus>>({});
  let loading = $state(false);
  let error = $state("");
  /** Live updates could not be subscribed; kept apart from `error`, which every refresh clears. */
  let liveNotice = $state("");
  let busyId = $state<string | null>(null);

  // Expanded run history state
  let expandedId = $state<string | null>(null);
  let runsByRoutine = $state<Record<string, RoutineRun[]>>({});
  let runsLoadingId = $state<string | null>(null);
  let runsError = $state("");

  // Create / Edit form state
  let formOpen = $state(false);
  let editing = $state<Routine | null>(null);
  let saving = $state(false);
  let formError = $state("");

  let fName = $state("");
  let fRepositoryId = $state("");
  let fRepoPath = $state("");
  let fProvider = $state<ManagedProvider>("codex");
  let fPermissionMode = $state<SafePermissionMode>("auto_review");
  let fTriggerKind = $state<RoutineTriggerKind>("schedule");
  let fSchedulePreset = $state<SchedulePreset>("daily");
  let fCronExpr = $state("0 9 * * 1-5");
  let fCatchUp = $state(true);
  let fBaseBranch = $state("");
  let fAuthor = $state("");
  let fLabels = $state("");
  let fPrompt = $state("");
  let fEnabled = $state(true);

  const repoById = $derived(new Map(repositories.map((repo) => [repo.id, repo])));
  const enabledCount = $derived(routines.filter((r) => r.enabled).length);
  const pausedCount = $derived(routines.length - enabledCount);

  function inferRepoPath(repositoryId: string): string {
    const repo = repoById.get(repositoryId);
    const tabs = $repoStore.openTabs;
    if (repo) {
      const normalizedIdentity = repo.identity_key.startsWith("local:")
        ? repo.identity_key.slice("local:".length).replace(/[\\/]\.git\/?$/, "")
        : "";
      if (normalizedIdentity) {
        const match = tabs.find((tab) => tab.path === normalizedIdentity);
        if (match) return match.path;
        return normalizedIdentity;
      }
      const byName = tabs.find(
        (tab) => tab.name === repo.name || tab.path.endsWith(`/${repo.name}`) || tab.path.endsWith(`\\${repo.name}`),
      );
      if (byName) return byName.path;
    }
    if (defaultRepoPath) return defaultRepoPath;
    return tabs[0]?.path ?? "";
  }

  function resetForm(existing: Routine | null) {
    editing = existing;
    formError = "";
    if (existing) {
      fName = existing.name;
      fRepositoryId = existing.repository_id;
      fRepoPath = existing.repo_path;
      fProvider = existing.provider;
      fPermissionMode = existing.permission_mode;
      fTriggerKind = existing.trigger_kind;
      fSchedulePreset = existing.schedule_preset ?? "daily";
      fCronExpr = existing.cron_expr ?? "0 9 * * 1-5";
      fCatchUp = existing.catch_up;
      fBaseBranch = existing.github_base_branch ?? "";
      fAuthor = existing.github_author ?? "";
      fLabels = existing.github_labels.join(", ");
      fPrompt = existing.prompt;
      fEnabled = existing.enabled;
    } else {
      const initialRepoId = scopedRepositoryId ?? repositories[0]?.id ?? "";
      fName = "";
      fRepositoryId = initialRepoId;
      fRepoPath = inferRepoPath(initialRepoId);
      fProvider = "codex";
      fPermissionMode = "auto_review";
      fTriggerKind = "schedule";
      fSchedulePreset = "daily";
      fCronExpr = "0 9 * * 1-5";
      fCatchUp = true;
      fBaseBranch = "";
      fAuthor = "";
      fLabels = "";
      fPrompt = "";
      fEnabled = true;
    }
    formOpen = true;
  }

  function onRepositorySelect(event: Event) {
    const nextId = (event.currentTarget as HTMLSelectElement).value;
    fRepositoryId = nextId;
    if (!editing) {
      fRepoPath = inferRepoPath(nextId);
    }
  }

  async function refresh() {
    loading = true;
    error = "";
    try {
      const [page, runtime] = await Promise.all([
        listRoutines(scopedRepositoryId ?? undefined),
        getRoutinesStatus().catch(() => [] as RoutineRuntimeStatus[]),
      ]);
      routines = page.items;
      const map: Record<string, RoutineRuntimeStatus> = {};
      for (const item of runtime) map[item.id] = item;
      statuses = map;
      if (expandedId && routines.some((r) => r.id === expandedId)) {
        await loadHistory(expandedId);
      }
    } catch (cause) {
      error = explainError(cause);
    } finally {
      loading = false;
    }
  }

  async function loadHistory(routineId: string) {
    runsLoadingId = routineId;
    runsError = "";
    try {
      const page = await listRoutineRuns(routineId, 20);
      runsByRoutine = { ...runsByRoutine, [routineId]: page.items };
    } catch (cause) {
      runsError = explainError(cause);
    } finally {
      if (runsLoadingId === routineId) runsLoadingId = null;
    }
  }

  async function toggleHistory(routineId: string) {
    if (expandedId === routineId) {
      expandedId = null;
      return;
    }
    expandedId = routineId;
    await loadHistory(routineId);
  }

  async function saveForm(event: SubmitEvent) {
    event.preventDefault();
    formError = "";
    const name = fName.trim();
    const repoPath = fRepoPath.trim();
    const prompt = fPrompt.trim();
    if (!name) {
      formError = "Give the routine a name.";
      return;
    }
    if (!fRepositoryId) {
      formError = "Select a registered repository.";
      return;
    }
    if (!repoPath) {
      formError = "Provide the local checkout path for the repository.";
      return;
    }
    if (!prompt) {
      formError = "Provide a prompt for the agent.";
      return;
    }
    if (fTriggerKind === "schedule" && fSchedulePreset === "custom" && !fCronExpr.trim()) {
      formError = "Enter a 5-field UTC cron expression (minute hour dom month dow).";
      return;
    }

    const labels = fLabels
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);

    saving = true;
    try {
      const saved = await putRoutine({
        id: editing ? editing.id : `rt-${newID()}`,
        request_id: newID(),
        expected_revision: editing ? editing.revision : 0,
        name,
        repository_id: fRepositoryId,
        repo_path: repoPath,
        prompt,
        provider: fProvider,
        permission_mode: fPermissionMode,
        trigger_kind: fTriggerKind,
        schedule_preset: fTriggerKind === "schedule" ? fSchedulePreset : null,
        cron_expr:
          fTriggerKind === "schedule" && fSchedulePreset === "custom"
            ? fCronExpr.trim()
            : null,
        github_base_branch:
          fTriggerKind !== "schedule" && fBaseBranch.trim() ? fBaseBranch.trim() : null,
        github_author:
          fTriggerKind === "github_pr" && fAuthor.trim() ? fAuthor.trim() : null,
        github_labels: fTriggerKind === "github_pr" ? labels : [],
        catch_up: fTriggerKind === "schedule" ? fCatchUp : false,
        enabled: fEnabled,
      });
      const wasEditing = editing !== null;
      formOpen = false;
      editing = null;
      toastStore.success(wasEditing ? `Updated routine "${saved.name}".` : `Saved routine "${saved.name}".`);
      await refresh();
    } catch (cause) {
      formError = explainError(cause);
    } finally {
      saving = false;
    }
  }

  async function toggleEnabled(routine: Routine) {
    busyId = routine.id;
    try {
      await putRoutine({
        id: routine.id,
        request_id: newID(),
        expected_revision: routine.revision,
        name: routine.name,
        repository_id: routine.repository_id,
        repo_path: routine.repo_path,
        prompt: routine.prompt,
        provider: routine.provider,
        permission_mode: routine.permission_mode,
        trigger_kind: routine.trigger_kind,
        schedule_preset: routine.schedule_preset,
        cron_expr: routine.cron_expr,
        github_base_branch: routine.github_base_branch,
        github_author: routine.github_author,
        github_labels: routine.github_labels,
        catch_up: routine.catch_up,
        enabled: !routine.enabled,
      });
      toastStore.info(routine.enabled ? `Paused "${routine.name}".` : `Resumed "${routine.name}".`);
      await refresh();
    } catch (cause) {
      toastStore.error(`Couldn't update routine: ${explainError(cause)}`);
    } finally {
      busyId = null;
    }
  }

  async function triggerNow(routine: Routine) {
    busyId = routine.id;
    try {
      const run = await runRoutineNow(routine.id);
      toastStore.success(`Started "${routine.name}" in an isolated worktree.`);
      expandedId = routine.id;
      await refresh();
      if (run.task_id) {
        runsByRoutine = {
          ...runsByRoutine,
          [routine.id]: [run, ...(runsByRoutine[routine.id] ?? []).filter((r) => r.id !== run.id)],
        };
      }
    } catch (cause) {
      toastStore.error(`Couldn't run "${routine.name}": ${explainError(cause)}`);
      await refresh();
    } finally {
      busyId = null;
    }
  }

  async function removeRoutine(routine: Routine) {
    const ok = await askConfirm({
      title: `Delete routine "${routine.name}"?`,
      message: "Future scheduled and GitHub triggers will stop. Previously created tasks and run history remain on the board.",
      confirmLabel: "Delete routine",
      destructive: true,
    });
    if (!ok) return;
    busyId = routine.id;
    try {
      await deleteRoutine(routine.id, routine.revision);
      if (expandedId === routine.id) expandedId = null;
      toastStore.info(`Deleted routine "${routine.name}".`);
      await refresh();
    } catch (cause) {
      toastStore.error(`Couldn't delete routine: ${explainError(cause)}`);
    } finally {
      busyId = null;
    }
  }

  function formatUnix(seconds: number | null): string {
    if (!seconds) return "—";
    try {
      return new Date(seconds * 1000).toLocaleString(undefined, {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      });
    } catch {
      return String(seconds);
    }
  }

  function describeTrigger(routine: Routine): string {
    if (routine.trigger_kind === "schedule") {
      if (routine.schedule_preset === "custom" && routine.cron_expr) {
        return `Cron: ${routine.cron_expr} (UTC)`;
      }
      return PRESET_LABELS[routine.schedule_preset ?? "daily"];
    }
    const filters: string[] = [];
    if (routine.github_base_branch) filters.push(`branch: ${routine.github_base_branch}`);
    if (routine.github_author) filters.push(`author: @${routine.github_author.replace(/^@/, "")}`);
    if (routine.github_labels.length > 0) filters.push(`labels: ${routine.github_labels.join(", ")}`);
    const base = TRIGGER_LABELS[routine.trigger_kind];
    return filters.length > 0 ? `${base} (${filters.join(" · ")})` : base;
  }

  function statusTone(status: string | null): "neutral" | "accent" | "danger" | "warn" {
    switch (status) {
      case "completed":
        return "accent";
      case "failed":
      case "untrusted":
        return "danger";
      case "skipped":
      case "rate_limited":
      case "running":
      case "queued":
        return "warn";
      default:
        return "neutral";
    }
  }

  onMount(() => {
    void refresh();
    let disposed = false;
    const unsub = subscribeWorkbenchChanges({
      changed: () => {
        if (!disposed && active) {
          void refresh();
        }
      },
      unavailable: (message) => {
        if (!disposed) liveNotice = `Couldn't watch for live updates. ${message} Use Refresh.`;
      },
    });
    return () => {
      disposed = true;
      unsub();
    };
  });
</script>

<section
  id="task-routines"
  class="routines gp-card"
  data-testid="task-routines-panel"
  aria-label="Workbench routines"
  aria-busy={loading}
>
  <div class="head">
    <div class="title-wrap">
      <CalendarClock size={14} class="head-icon" aria-hidden="true" />
      <h2 class="text-xs font-semibold">Routines</h2>
      <span class="gp-chip" data-tone="neutral" data-testid="task-routines-count">
        {enabledCount} active{pausedCount > 0 ? ` · ${pausedCount} paused` : ""}
      </span>
    </div>
    <div class="head-actions">
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        data-testid="task-routines-new"
        onclick={() => resetForm(null)}
        disabled={repositories.length === 0}
        title={repositories.length === 0 ? "Register a repository first" : "Create a scheduled or GitHub-triggered routine"}
      >
        <Plus size={12} />New routine
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="task-routines-refresh"
        onclick={() => void refresh()}
        disabled={loading}
      >
        <RefreshCw size={12} />{loading ? "Refreshing…" : "Refresh"}
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        aria-label="Close routines"
        onclick={onClose}
      >
        <X size={14} />
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="task-routines-error">
      {error}
    </div>
  {/if}
  {#if liveNotice}
    <div class="gp-notice" role="status" data-testid="task-routines-live-unavailable">{liveNotice}</div>
  {/if}

  {#if formOpen}
    <form class="editor" onsubmit={saveForm} data-testid="task-routines-form">
      <div class="editor-head">
        <h3 class="text-xs font-semibold">{editing ? `Edit "${editing.name}"` : "New routine"}</h3>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close routine editor"
          onclick={() => { formOpen = false; editing = null; }}
        >
          <X size={13} />
        </button>
      </div>

      {#if formError}
        <div class="gp-notice" data-tone="danger" role="alert">{formError}</div>
      {/if}

      <div class="grid-two">
        <label class="field">
          <span class="field-label">Name</span>
          <input
            type="text"
            class="gp-field"
            placeholder="e.g. Morning triage or Review new PRs"
            bind:value={fName}
            maxlength="120"
            required
          />
        </label>

        <label class="field">
          <span class="field-label">Repository</span>
          <select
            class="gp-select"
            value={fRepositoryId}
            onchange={onRepositorySelect}
            required
          >
            {#each repositories as repo (repo.id)}
              <option value={repo.id}>{repo.name}</option>
            {/each}
          </select>
        </label>
      </div>

      <label class="field">
        <span class="field-label">Local checkout path</span>
        <input
          type="text"
          class="gp-field"
          placeholder="/path/to/local/repo"
          bind:value={fRepoPath}
          required
        />
      </label>

      <div class="grid-three">
        <label class="field">
          <span class="field-label">Trigger</span>
          <select class="gp-select" bind:value={fTriggerKind}>
            <option value="schedule">Schedule (Cron / Preset)</option>
            <option value="github_pr">GitHub Pull Request</option>
            <option value="github_ci_failure">GitHub CI Failure</option>
          </select>
        </label>

        <label class="field">
          <span class="field-label">Agent provider</span>
          <select class="gp-select" bind:value={fProvider}>
            {#each ROUTINE_PROVIDERS as prov (prov)}
              <option value={prov}>{PROVIDER_LABELS[prov]}</option>
            {/each}
          </select>
        </label>

        <label class="field">
          <span class="field-label">Permission mode</span>
          <select class="gp-select" bind:value={fPermissionMode}>
            {#each SAFE_PERMISSION_MODES as mode (mode)}
              <option value={mode}>{PERMISSION_LABELS[mode]}</option>
            {/each}
          </select>
        </label>
      </div>

      {#if fTriggerKind === "schedule"}
        <div class="grid-two">
          <label class="field">
            <span class="field-label">Schedule</span>
            <select class="gp-select" bind:value={fSchedulePreset}>
              {#each SCHEDULE_PRESETS as preset (preset)}
                <option value={preset}>{PRESET_LABELS[preset]}</option>
              {/each}
            </select>
          </label>

          {#if fSchedulePreset === "custom"}
            <label class="field">
              <span class="field-label">5-field UTC cron (min hr dom mon dow)</span>
              <input
                type="text"
                class="gp-field"
                placeholder="0 9 * * 1-5"
                bind:value={fCronExpr}
                required
              />
            </label>
          {/if}
        </div>
        <div class="check-row">
          <Checkbox
            checked={fCatchUp}
            onchange={(next) => (fCatchUp = next)}
            label="Catch up missed runs after sleep (collapses multiple missed intervals into one run)"
          />
        </div>
      {:else}
        <div class="grid-three">
          <label class="field">
            <span class="field-label">{fTriggerKind === "github_pr" ? "Base branch filter" : "Branch filter"}</span>
            <input
              type="text"
              class="gp-field"
              placeholder="e.g. main (optional)"
              bind:value={fBaseBranch}
            />
          </label>
          {#if fTriggerKind === "github_pr"}
            <label class="field">
              <span class="field-label">Author filter</span>
              <input
                type="text"
                class="gp-field"
                placeholder="e.g. octocat (optional)"
                bind:value={fAuthor}
              />
            </label>
            <label class="field">
              <span class="field-label">Required labels (comma-separated)</span>
              <input
                type="text"
                class="gp-field"
                placeholder="e.g. triage, needs-review"
                bind:value={fLabels}
              />
            </label>
          {/if}
        </div>
      {/if}

      <label class="field">
        <span class="field-label">Agent prompt (runs in an isolated git worktree; never auto-merges or pushes)</span>
        <textarea
          class="gp-field-multi prompt-box"
          rows="3"
          placeholder="Describe what the coding agent should inspect, test, or prepare…"
          bind:value={fPrompt}
          required
        ></textarea>
      </label>

      <div class="editor-foot">
        <Checkbox checked={fEnabled} onchange={(next) => (fEnabled = next)} label="Enabled" />
        <div class="foot-btns">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => { formOpen = false; editing = null; }}
            disabled={saving}
          >
            Cancel
          </button>
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="task-routines-save"
            disabled={saving}
          >
            {saving ? "Saving…" : editing ? "Save changes" : "Create routine"}
          </button>
        </div>
      </div>
    </form>
  {/if}

  {#if loading && routines.length === 0}
    <Skeleton variant="text" count={3} />
  {:else if routines.length === 0}
    <p class="note" data-testid="task-routines-empty">
      No routines configured yet. Create a scheduled (cron) or GitHub-triggered routine to launch isolated agent worktrees automatically while respecting Repository Trust and provider rate limits.
    </p>
  {:else}
    <ul class="list" data-testid="task-routines-list">
      {#each routines as routine (routine.id)}
        {@const rtStatus = statuses[routine.id]}
        {@const repoName = repoById.get(routine.repository_id)?.name ?? routine.repository_id}
        {@const isExpanded = expandedId === routine.id}
        {@const isBusy = busyId === routine.id}
        {@const untrusted = rtStatus ? !rtStatus.trusted : false}
        {@const backedOff = rtStatus && rtStatus.provider_backoff_ms > 0}
        <li class="routine-item" data-testid="task-routine-row" data-routine-id={routine.id}>
          <div class="routine-main">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-expanded={isExpanded}
              aria-label={isExpanded ? `Hide run history for ${routine.name}` : `Show run history for ${routine.name}`}
              onclick={() => void toggleHistory(routine.id)}
            >
              {#if isExpanded}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
            </button>

            <div class="routine-info">
              <div class="routine-top">
                <span class="routine-name">{routine.name}</span>
                <span class="gp-chip" data-tone={routine.enabled ? "accent" : "neutral"}>
                  {routine.enabled ? "Active" : "Paused"}
                </span>
                <span class="gp-chip" data-tone="neutral">{repoName}</span>
                <span class="gp-chip" data-tone="neutral">{PROVIDER_LABELS[routine.provider]}</span>
                <span class="gp-chip" data-tone="neutral">{routine.permission_mode}</span>
                {#if untrusted}
                  <span
                    class="gp-chip"
                    data-tone="danger"
                    title={rtStatus?.trust_reason || "Repository is not trusted"}
                    data-testid="task-routine-untrusted"
                  >
                    <ShieldAlert size={11} />Untrusted repository
                  </span>
                {/if}
                {#if backedOff}
                  <span
                    class="gp-chip"
                    data-tone="warn"
                    title={`Provider rate-limit backoff active (${Math.ceil((rtStatus?.provider_backoff_ms ?? 0) / 1000)}s remaining)`}
                  >
                    <TriangleAlert size={11} />Backoff {Math.ceil((rtStatus?.provider_backoff_ms ?? 0) / 1000)}s
                  </span>
                {/if}
              </div>

              <div class="routine-meta">
                <span class="meta-item">
                  {#if routine.trigger_kind === "schedule"}
                    <CalendarClock size={11} aria-hidden="true" />
                  {:else}
                    <GitPullRequest size={11} aria-hidden="true" />
                  {/if}
                  {describeTrigger(routine)}
                </span>
                {#if routine.trigger_kind === "schedule" && routine.next_run_at}
                  <span class="meta-item">Next: {formatUnix(routine.next_run_at)}</span>
                {/if}
                {#if routine.last_run_at}
                  <span class="meta-item">Last: {formatUnix(routine.last_run_at)}</span>
                {/if}
                {#if routine.last_status}
                  <span class="gp-chip" data-tone={statusTone(routine.last_status)}>
                    {routine.last_status}
                  </span>
                {/if}
                {#if routine.last_reason}
                  <span class="meta-reason" title={routine.last_reason}>{routine.last_reason}</span>
                {/if}
              </div>
            </div>

            <div class="routine-actions">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-routine-run-now"
                disabled={isBusy || untrusted}
                title={untrusted ? (rtStatus?.trust_reason || "Approve repository trust first") : "Run this routine now in an isolated worktree"}
                onclick={() => void triggerNow(routine)}
              >
                <Play size={11} />Run now
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-routine-toggle-enabled"
                disabled={isBusy}
                onclick={() => void toggleEnabled(routine)}
                title={routine.enabled ? "Pause routine" : "Resume routine"}
              >
                {#if routine.enabled}<Pause size={11} />Pause{:else}<Play size={11} />Resume{/if}
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label={`Edit ${routine.name}`}
                disabled={isBusy}
                onclick={() => resetForm(routine)}
              >
                <SquarePen size={13} />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label={`Delete ${routine.name}`}
                disabled={isBusy}
                onclick={() => void removeRoutine(routine)}
              >
                <Trash size={13} />
              </button>
            </div>
          </div>

          {#if isExpanded}
            <div class="history" data-testid="task-routine-history">
              <div class="history-head">
                <span class="history-title">Recent runs</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="inline"
                  onclick={() => void loadHistory(routine.id)}
                  disabled={runsLoadingId === routine.id}
                >
                  Refresh history
                </button>
              </div>
              {#if runsError}
                <div class="gp-notice" data-tone="danger">{runsError}</div>
              {:else if runsLoadingId === routine.id && !(runsByRoutine[routine.id]?.length)}
                <Skeleton variant="text" count={2} />
              {:else if !(runsByRoutine[routine.id]?.length)}
                <p class="note">No runs recorded for this routine yet.</p>
              {:else}
                <ul class="history-list">
                  {#each runsByRoutine[routine.id] as run (run.id)}
                    <li class="history-row" data-testid="task-routine-run-row">
                      <span class="gp-chip" data-tone={statusTone(run.status)}>{run.status}</span>
                      <span class="history-source">{run.trigger_source}</span>
                      <span class="history-time">{formatUnix(run.started_at)}</span>
                      {#if run.skipped_intervals > 0}
                        <span class="gp-chip" data-tone="warn">
                          {run.skipped_intervals} missed collapsed
                        </span>
                      {/if}
                      <span class="history-reason" title={run.reason}>{run.reason}</span>
                      {#if run.task_id}
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="inline"
                          data-testid="task-routine-open-task"
                          onclick={() => run.task_id && onOpenTask(run.task_id)}
                        >
                          Open task<ExternalLink size={11} />
                        </button>
                      {/if}
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .routines {
    margin: 8px 14px 0;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .title-wrap {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .title-wrap h2 {
    margin: 0;
  }
  .head-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .editor {
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md, 8px);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    background: color-mix(in srgb, rgb(var(--c-surface)) 65%, transparent);
  }
  .editor-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .editor-head h3 {
    margin: 0;
  }
  .grid-two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 8px;
  }
  .grid-three {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: 8px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .field-label {
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .prompt-box {
    resize: vertical;
    font-family: inherit;
  }
  .check-row {
    padding-top: 2px;
  }
  .editor-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    padding-top: 4px;
  }
  .foot-btns {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .routine-item {
    border: 1px solid rgb(var(--c-border));
    border-radius: var(--gp-r-md, 8px);
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .routine-main {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }
  .routine-info {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
    flex: 1;
  }
  .routine-top {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .routine-name {
    font-size: var(--text-xs);
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .routine-meta {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .meta-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .meta-reason {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 360px;
  }
  .routine-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  .history {
    border-top: 1px solid rgb(var(--c-border));
    padding-top: 8px;
    padding-left: 24px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .history-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .history-title {
    font-size: var(--text-meta);
    font-weight: 600;
    color: rgb(var(--c-text-muted));
  }
  .history-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .history-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    font-size: var(--text-meta);
  }
  .history-source,
  .history-time {
    color: rgb(var(--c-text-muted));
  }
  .history-reason {
    flex: 1;
    min-width: 140px;
    overflow-wrap: anywhere;
  }
  .note {
    font-size: var(--text-meta);
    margin: 0;
    color: rgb(var(--c-text-muted));
  }
</style>
