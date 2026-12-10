<script lang="ts">
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import {
    Check,
    CircleAlert,
    GitBranch,
    Layers,
    LoaderCircle,
    Play,
    RefreshCw,
    RotateCcw,
    Send,
    ShieldAlert,
    Trash2,
    X,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { invalidateGitHubContext } from "../ipc/githubContext";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import { toastStore } from "../stores/toastStore";
  import { reportPanelError } from "../diagnostics/report";
  import { LAYERS } from "../ui/layers";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import type {
    ForgeKind,
    StackSyncExecutionResult,
    StackSyncMode,
    StackSyncPhase,
    StackSyncPlan,
    StackSyncPlanOptions,
    StackSyncProgressEvent,
    StackSyncStep,
    StackSyncStepStatus,
  } from "../stack/types";

  interface Props {
    open: boolean;
    repoPath: string | null;
    targetBranch?: string | null;
    onClose: () => void;
    onSynced?: () => Promise<void> | void;
    onError?: (err: unknown) => void;
  }

  let {
    open,
    repoPath,
    targetBranch = null,
    onClose,
    onSynced,
    onError,
  }: Props = $props();

  const PHASE_ORDER: readonly StackSyncPhase[] = [
    "preflight",
    "restack",
    "push",
    "pull_requests",
    "nav_tables",
    "cleanup",
  ];

  const PHASE_LABELS: Record<StackSyncPhase, string> = {
    preflight: "1. Preflight",
    restack: "2. Restack",
    push: "3. Push",
    pull_requests: "4. Pull / Merge Requests",
    nav_tables: "5. Navigation Tables",
    cleanup: "6. Post-Merge Cleanup",
  };

  let mode = $state<StackSyncMode>("submit");
  let draft = $state(false);
  let pushBranches = $state(true);
  let deleteMergedBranches = $state(false);
  let titles = $state<Record<string, string>>({});

  let plan = $state<StackSyncPlan | null>(null);
  let loading = $state(false);
  let syncing = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let liveSteps = $state<StackSyncStep[]>([]);
  let liveLogs = $state<Array<{ id: string; status: StackSyncStepStatus; message: string }>>([]);
  let pausedForSecretScan = $state(false);
  let pausedStepId = $state<string | null>(null);

  const displaySteps = $derived(liveSteps.length > 0 ? liveSteps : (plan?.steps ?? []));

  const groupedPhases = $derived(
    PHASE_ORDER.map((phase) => ({
      phase,
      label: PHASE_LABELS[phase],
      steps: displaySteps.filter((step) => step.phase === phase),
    })).filter((group) => group.steps.length > 0),
  );

  const hasInterruptedJournal = $derived(
    Boolean(plan?.has_existing_journal && plan.existing_journal) || pausedForSecretScan,
  );

  function forgeLabel(kind: ForgeKind): string {
    if (kind === "gitlab") return "GitLab";
    if (kind === "bitbucket") return "Bitbucket";
    return "GitHub";
  }

  function stepTone(status: StackSyncStepStatus): "ok" | "warn" | "danger" | "accent" | "neutral" {
    switch (status) {
      case "completed":
        return "ok";
      case "running":
        return "accent";
      case "paused_secret_scan":
        return "warn";
      case "failed":
        return "danger";
      default:
        return "neutral";
    }
  }

  function stepStatusLabel(status: StackSyncStepStatus): string {
    switch (status) {
      case "completed":
        return "done";
      case "running":
        return "running";
      case "paused_secret_scan":
        return "paused (secret scan)";
      case "failed":
        return "failed";
      case "skipped":
        return "skipped";
      default:
        return "pending";
    }
  }

  export async function loadPlan(nextMode: StackSyncMode = mode) {
    if (!repoPath) return;
    loading = true;
    error = null;
    notice = null;
    try {
      const options: StackSyncPlanOptions = {
        mode: nextMode,
        target_branch: targetBranch,
        draft,
        push_branches: pushBranches,
        delete_merged_branches: deleteMergedBranches,
        titles,
      };
      const nextPlan = await invoke<StackSyncPlan>("cmd_stack_plan_sync", {
        repoPath,
        options,
      });
      plan = nextPlan;
      liveSteps = nextPlan.steps.map((s) => ({ ...s }));
      pausedForSecretScan = Boolean(nextPlan.existing_journal?.paused_for_secret_scan);
      pausedStepId = nextPlan.existing_journal?.paused_step_id ?? null;

      const nextTitles: Record<string, string> = { ...titles };
      for (const b of nextPlan.branches) {
        if (!nextTitles[b.branch]) {
          nextTitles[b.branch] = b.suggested_title;
        }
      }
      titles = nextTitles;
    } catch (err) {
      error = reportPanelError("stack", err);
      onError?.(err);
    } finally {
      loading = false;
    }
  }

  function applyProgressEvent(ev: StackSyncProgressEvent) {
    if (!repoPath || ev.repo_path !== repoPath) return;
    liveSteps = liveSteps.map((step) =>
      step.id === ev.step_id
        ? {
            ...step,
            status: ev.status,
            error: ev.status === "failed" || ev.status === "paused_secret_scan" ? ev.message : null,
          }
        : step,
    );
    liveLogs = [
      ...liveLogs,
      { id: `${ev.step_id}-${liveLogs.length}`, status: ev.status, message: ev.message },
    ];
    if (ev.status === "paused_secret_scan") {
      pausedForSecretScan = true;
      pausedStepId = ev.step_id;
    }
  }

  function buildExecutablePlan(): StackSyncPlan | null {
    if (!plan) return null;
    return {
      ...plan,
      steps: plan.steps.map((step) => {
        if (step.kind.type === "create_pr") {
          const customTitle = (titles[step.kind.branch] ?? step.kind.title).trim();
          return {
            ...step,
            kind: {
              ...step.kind,
              title: customTitle || step.kind.title,
              draft,
            },
          };
        }
        return step;
      }),
    };
  }

  async function executeSync(allowSecrets = false) {
    if (!repoPath || syncing) return;
    const executablePlan = buildExecutablePlan();
    if (!executablePlan) return;

    syncing = true;
    error = null;
    notice = null;
    liveLogs = [];
    liveSteps = executablePlan.steps.map((s) => ({ ...s, status: "pending", error: null }));

    try {
      const res = await invoke<Guarded<StackSyncExecutionResult>>("cmd_stack_execute_sync", {
        repoPath,
        plan: executablePlan,
        allowSecrets,
      });
      await handleSyncOutcome(repoPath, "stack-sync", res);
    } catch (err) {
      error = reportPanelError("stack", err);
      onError?.(err);
    } finally {
      syncing = false;
    }
  }

  async function resumeSync(allowSecrets = false, abort = false) {
    if (!repoPath || syncing) return;
    syncing = true;
    error = null;
    notice = null;

    try {
      const res = await invoke<Guarded<StackSyncExecutionResult>>("cmd_stack_resume_sync", {
        repoPath,
        allowSecrets,
        abort,
      });
      await handleSyncOutcome(repoPath, abort ? "stack-sync-abort" : "stack-sync-resume", res);
    } catch (err) {
      error = reportPanelError("stack", err);
      onError?.(err);
    } finally {
      syncing = false;
    }
  }

  async function handleSyncOutcome(
    path: string,
    actionKind: string,
    res: Guarded<StackSyncExecutionResult>,
  ) {
    const out = res.output;
    harnessStore.recordVerdict(res.policy, path);
    harnessStore.recordAction({
      repoPath: path,
      kind: actionKind,
      label: `${actionKind} (${out.mode} · ${forgeLabel(out.forge_kind)})`,
      ok: out.completed,
      verdict: res.policy,
    });

    liveSteps = out.steps;
    pausedForSecretScan = out.paused_for_secret_scan;
    pausedStepId = out.paused_step_id ?? null;

    if (out.completed) {
      notice = `Stack sync completed (${out.receipts.length} step${out.receipts.length === 1 ? "" : "s"}).`;
      toastStore.info(notice);
      invalidateGitHubContext(path);
      await onSynced?.();
      await loadPlan(mode);
    } else if (out.paused_for_secret_scan) {
      error = out.error ?? "Secret scan refused push. Approve or abort before resuming.";
      await loadPlan(mode);
    } else if (out.error) {
      error = out.error;
      await loadPlan(mode);
    }
  }

  async function switchMode(nextMode: StackSyncMode) {
    if (mode === nextMode || syncing) return;
    mode = nextMode;
    await loadPlan(nextMode);
  }

  function handleKeydown(ev: KeyboardEvent) {
    if (open && ev.key === "Escape" && !syncing) {
      onClose();
    }
  }

  $effect(() => {
    if (!open || !repoPath) return;
    void loadPlan(mode);

    let unlisten: UnlistenFn | null = null;
    let active = true;
    void listen<StackSyncProgressEvent>("stack-sync-progress", (event) => {
      if (active) applyProgressEvent(event.payload);
    })
      .then((fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      })
      .catch(() => {
        // Browser harness / SSR without Tauri event bus: progress is still applied on command settle.
      });

    return () => {
      active = false;
      unlisten?.();
    };
  });
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div
    class="fixed inset-0 flex justify-end"
    style="z-index: {LAYERS.MODAL}"
    data-testid="stack-sync-inspector-backdrop"
  >
    <button
      type="button"
      class="flex-1 bg-background/60 cursor-default"
      aria-label="Close Stack Sync Inspector"
      onclick={() => !syncing && onClose()}
    ></button>

    <div
      role="dialog"
      aria-modal="true"
      aria-label="Stack Sync Inspector"
      data-testid="stack-submit-preview"
      class="w-full max-w-xl h-full bg-surface flex flex-col shadow-xl"
    >
      <header class="px-4 py-3 bg-background/60 flex items-center justify-between gap-2 shrink-0">
        <div class="min-w-0">
          <div class="flex items-center gap-2">
            <Send size={13} class="text-accent shrink-0" />
            <h2 class="text-sm font-semibold text-textPrimary truncate">Stack Sync Inspector</h2>
            {#if plan}
              <span class="gp-chip font-mono" data-tone="accent" data-testid="stack-sync-forge-badge">
                {forgeLabel(plan.forge_kind)}
              </span>
            {/if}
          </div>
          {#if plan}
            <p class="text-micro font-mono text-textMuted truncate mt-0.5">
              {plan.forge_repo.full_path} · base `{plan.root_branch}`
            </p>
          {/if}
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Refresh stack sync plan"
            disabled={loading || syncing}
            onclick={() => void loadPlan(mode)}
          >
            <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Close Stack Sync Inspector"
            disabled={syncing}
            onclick={onClose}
          >
            <X size={13} />
          </button>
        </div>
      </header>

      <div class="px-4 py-2.5 bg-background/40 flex items-center justify-between gap-2 shrink-0">
        <div class="flex items-center gap-1.5" role="tablist" aria-label="Stack sync mode">
          <button
            type="button"
            role="tab"
            aria-selected={mode === "submit"}
            class="gp-btn"
            data-size="sm"
            data-variant={mode === "submit" ? "primary" : undefined}
            disabled={syncing}
            data-testid="stack-sync-mode-submit"
            onclick={() => void switchMode("submit")}
          >
            Submit / Sync
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "post_merge"}
            class="gp-btn"
            data-size="sm"
            data-variant={mode === "post_merge" ? "primary" : undefined}
            disabled={syncing}
            data-testid="stack-sync-mode-post-merge"
            onclick={() => void switchMode("post_merge")}
          >
            Post-Merge Sync
          </button>
        </div>
        {#if plan}
          <span class="text-micro font-mono text-textMuted">
            {displaySteps.length} step{displaySteps.length === 1 ? "" : "s"}
          </span>
        {/if}
      </div>

      <div class="flex-1 overflow-y-auto p-4 space-y-4">
        {#if hasInterruptedJournal}
          <div
            class="gp-notice flex flex-col gap-2"
            data-tone={pausedForSecretScan ? "danger" : "warn"}
            data-testid="stack-sync-resume-banner"
            role="status"
          >
            <div class="flex items-start gap-2">
              {#if pausedForSecretScan}
                <ShieldAlert size={14} class="shrink-0 mt-0.5" />
              {:else}
                <RotateCcw size={14} class="shrink-0 mt-0.5" />
              {/if}
              <div class="min-w-0 flex-1 space-y-0.5">
                <p class="font-medium text-xs">
                  {pausedForSecretScan
                    ? "Sync paused by secret scan"
                    : "Resume interrupted sync"}
                </p>
                <p class="text-micro opacity-90">
                  {#if pausedForSecretScan}
                    Secret scan refused push{pausedStepId ? ` (${pausedStepId})` : ""}. Approve the push to continue or discard the journal.
                  {:else if plan?.existing_journal}
                    Journal recorded {plan.existing_journal.completed_steps} of {plan.existing_journal.total_steps} completed steps. Resume finishes only the remaining steps without duplicating PRs.
                  {/if}
                </p>
                {#if plan?.existing_journal?.last_error}
                  <p class="text-micro font-mono opacity-85 break-words">
                    {plan.existing_journal.last_error}
                  </p>
                {/if}
              </div>
            </div>
            <div class="flex items-center gap-2 flex-wrap">
              {#if pausedForSecretScan}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={syncing}
                  data-testid="stack-sync-approve-secret-btn"
                  onclick={() => void resumeSync(true, false)}
                >
                  <Play size={11} />
                  <span>Approve &amp; Resume Push</span>
                </button>
              {:else}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={syncing}
                  data-testid="stack-sync-resume-btn"
                  onclick={() => void resumeSync(false, false)}
                >
                  <Play size={11} />
                  <span>Resume sync</span>
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={syncing}
                data-testid="stack-sync-discard-journal-btn"
                onclick={() => void resumeSync(false, true)}
              >
                <Trash2 size={11} />
                <span>Discard journal</span>
              </button>
            </div>
          </div>
        {/if}

        {#if loading}
          <Skeleton variant="text" count={4} />
        {:else if plan}
          {#if plan.warnings.length > 0}
            <div class="gp-notice text-micro" data-tone="warn" role="status">
              {plan.warnings.join(" · ")}
            </div>
          {/if}

          {#if plan.branches.length > 0}
            <div class="rounded-lg bg-background p-2.5 border border-border/35 text-micro font-mono text-textMuted">
              Chain: {plan.root_branch} ← {plan.branches.map((b) => b.branch).join(" ← ")}
            </div>
          {/if}

          <div class="flex items-center gap-4 flex-wrap text-meta">
            <Checkbox
              checked={pushBranches}
              onchange={(next) => {
                pushBranches = next;
                void loadPlan(mode);
              }}
              label="Push branches first"
            />
            <Checkbox
              checked={draft}
              onchange={(next) => {
                draft = next;
                void loadPlan(mode);
              }}
              label="Open new PRs/MRs as draft"
            />
            {#if mode === "post_merge" && plan.merged_branches.length > 0}
              <Checkbox
                checked={deleteMergedBranches}
                onchange={(next) => {
                  deleteMergedBranches = next;
                  void loadPlan(mode);
                }}
                label="Delete {plan.merged_branches.length} merged local branch(es)"
              />
            {/if}
          </div>

          {#if groupedPhases.length > 0}
            <div class="space-y-3" data-testid="stack-sync-phase-timeline">
              {#each groupedPhases as group (group.phase)}
                <section class="space-y-1.5">
                  <h3 class="gp-label flex items-center gap-1.5">
                    <Layers size={11} class="text-accent" />
                    <span>{group.label}</span>
                  </h3>
                  <div class="space-y-1.5">
                    {#each group.steps as step (step.id)}
                      <div class="rounded-lg bg-background border border-border/35 p-2.5 space-y-1.5">
                        <div class="flex items-center justify-between gap-2 flex-wrap">
                          <div class="flex items-center gap-2 min-w-0">
                            {#if step.status === "completed"}
                              <Check size={12} class="text-accent shrink-0" />
                            {:else if step.status === "running"}
                              <LoaderCircle size={12} class="text-accent animate-spin shrink-0" />
                            {:else if step.status === "failed"}
                              <CircleAlert size={12} class="text-accent shrink-0" />
                            {:else if step.status === "paused_secret_scan"}
                              <ShieldAlert size={12} class="text-accent shrink-0" />
                            {:else}
                              <GitBranch size={12} class="text-textMuted shrink-0" />
                            {/if}
                            <span class="font-mono text-xs text-textPrimary truncate">
                              {step.title}
                            </span>
                          </div>
                          <div class="flex items-center gap-1.5 shrink-0">
                            {#if step.kind.type === "push_branch" && step.kind.force_with_lease}
                              <span class="gp-chip font-mono" data-tone="warn">force-with-lease</span>
                            {/if}
                            <span class="gp-chip font-mono" data-tone={stepTone(step.status)}>
                              {stepStatusLabel(step.status)}
                            </span>
                          </div>
                        </div>

                        {#if step.kind.type === "create_pr"}
                          <input
                            type="text"
                            class="gp-field w-full text-xs"
                            aria-label="PR title for {step.kind.branch}"
                            disabled={syncing}
                            bind:value={titles[step.kind.branch]}
                          />
                        {/if}

                        {#if step.error}
                          <p class="text-micro font-mono text-textMuted break-words">
                            {step.error}
                          </p>
                        {/if}
                      </div>
                    {/each}
                  </div>
                </section>
              {/each}
            </div>
          {:else}
            <p class="text-meta text-textMuted">
              Stack is already in sync — no pending steps.
            </p>
          {/if}
        {:else if !error}
          <p class="text-meta text-textMuted">No stacked branches available to sync.</p>
        {/if}

        {#if liveLogs.length > 0}
          <section class="space-y-1.5" data-testid="stack-sync-logs">
            <h3 class="gp-label">Live Step Log</h3>
            <div class="rounded-lg bg-background border border-border/35 p-2.5 max-h-44 overflow-y-auto space-y-1 font-mono text-micro">
              {#each liveLogs as entry (entry.id)}
                <div class="flex items-start gap-2">
                  <span class="gp-chip shrink-0" data-tone={stepTone(entry.status)}>
                    {stepStatusLabel(entry.status)}
                  </span>
                  <span class="text-textPrimary break-words">{entry.message}</span>
                </div>
              {/each}
            </div>
          </section>
        {/if}

        {#if notice}
          <div class="gp-notice" data-tone="info" role="status">{notice}</div>
        {/if}
        {#if error}
          <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
        {/if}
      </div>

      <footer class="px-4 py-3 bg-background/60 flex items-center justify-end gap-2 shrink-0">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={syncing}
          onclick={onClose}
        >
          Close
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={syncing || loading || !plan || displaySteps.length === 0}
          data-testid="stack-submit-execute-btn"
          onclick={() => void executeSync(false)}
        >
          <Send size={11} />
          <span>{syncing ? "Syncing stack…" : "Execute Stack Sync"}</span>
        </button>
      </footer>
    </div>
  </div>
{/if}
