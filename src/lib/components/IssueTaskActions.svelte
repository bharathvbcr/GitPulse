<script lang="ts">
  import { onMount, untrack, type Snippet } from "svelte";
  import { AlertTriangle, Bug, CheckCircle2, ListPlus, LoaderCircle, RefreshCw } from "@lucide/svelte";
  import { bindForegroundChanges } from "../runtime/foreground";
  import { isTauri } from "../platform";
  import { createListenerTracker } from "../dom/listenerTracker";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { reportPanelError } from "../diagnostics/report";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { askConfirm } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { verdictLabel } from "../stores/harnessStore";
  import type { IssueInfo } from "../ops/model";
  import { registerRepository, subscribeWorkbenchChanges, type TaskCard } from "../workbench/client";
  import { createLiveLoader, createLiveReturn, liveOnScreen } from "../workbench/liveLoader";
  import {
    batchCreateTasksFromIssues,
    createTaskFromIssue,
    findTaskForIssue,
    listAllRepositoryTasks,
    TASK_CATALOG_UNREAD_MESSAGE,
  } from "../workbench/issueTask";
  import {
    listGitHubIssueSync,
    listOutboxEntries,
    pollGitHubIssue,
    type IssueSyncLink,
    type OutboxEntry,
  } from "../workbench/githubSync";
  import IssueSyncPopover from "./IssueSyncPopover.svelte";

  /**
   * The issue-to-task half of the Remote pane's Open issues block: report an
   * issue, add one or every open issue to the task board, and say when the
   * existing task list could not be read.
   *
   * There is one issue list and it is the pane's own. This component takes that
   * list as `issues`, and hands the per-issue "Add to tasks" control back to
   * the caller as a snippet, so each row stays where the pane draws it and no
   * second list or second read of issues exists here.
   */
  let {
    issues,
    onReported,
    children,
  }: {
    /** Every open issue the pane fetched, not the filtered rows. */
    issues: IssueInfo[];
    /** An issue was filed; the pane re-reads GitHub so the new one shows up. */
    onReported: () => void;
    /** The issue block, given the per-issue control to draw in each row. */
    children?: Snippet<[Snippet<[IssueInfo]>]>;
  } = $props();

  /** "Couldn't <verb> <object>. <Reason>." for a notice. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /** Feedback for the last action. `tasks` offers a way to the board it landed on. */
  let notice = $state<{ text: string; tone: "info" | "danger"; tasks: boolean } | null>(null);
  function say(text: string, options: { tone?: "info" | "danger"; tasks?: boolean } = {}) {
    notice = { text, tone: options.tone ?? "info", tasks: options.tasks ?? false };
  }

  let reportOpen = $state(false);
  let reporting = $state(false);
  let issueTitle = $state("");
  let issueBody = $state("");
  let issueLabels = $state("bug");

  /** The task catalog as read; `null` while loading or after a failed read, never "empty". */
  let repoTasks = $state<TaskCard[] | null>(null);
  let repoTasksError = $state<string | null>(null);
  let repoRemoteUrl = $state<string | null>(null);
  let syncLinks = $state<IssueSyncLink[]>([]);
  let outboxEntries = $state<OutboxEntry[]>([]);
  let taskAddingNumber = $state<number | null>(null);
  let batchAdding = $state(false);
  let syncingAll = $state(false);
  let openPopoverIssueNumber = $state<number | null>(null);
  let popoverAnchorEl = $state<HTMLElement | null>(null);

  const unimportedIssues = $derived(issues.filter((issue) => !findTaskForIssue(repoTasks, issue.number)));
  // Unknown, not zero: with no catalog every issue would look new.
  const unimportedCount = $derived(repoTasks === null ? 0 : unimportedIssues.length);
  const importPaused = $derived(repoTasks === null && issues.length > 0);
  const working = $derived(reporting || batchAdding || syncingAll || taskAddingNumber !== null);

  const syncLinkByTaskId = $derived.by(() => {
    const map = new Map<string, IssueSyncLink>();
    for (const link of syncLinks) map.set(link.task_id, link);
    return map;
  });

  const activeOutboxByTaskId = $derived.by(() => {
    const rank: Record<OutboxEntry["state"], number> = {
      conflict: 5,
      outcome_unknown: 4,
      delivering: 3,
      pending: 2,
      failed: 1,
      delivered: 0,
      cancelled: 0,
    };
    const map = new Map<string, OutboxEntry>();
    for (const entry of outboxEntries) {
      if (entry.state === "delivered" || entry.state === "cancelled") continue;
      const existing = map.get(entry.task_id);
      if (
        !existing ||
        rank[entry.state] > rank[existing.state] ||
        (rank[entry.state] === rank[existing.state] && entry.updated_at > existing.updated_at)
      ) {
        map.set(entry.task_id, entry);
      }
    }
    return map;
  });

  const openPopoverIssue = $derived(
    openPopoverIssueNumber === null
      ? null
      : (issues.find((item) => item.number === openPopoverIssueNumber) ?? null),
  );
  const openPopoverTask = $derived(
    openPopoverIssue ? (findTaskForIssue(repoTasks, openPopoverIssue.number) ?? null) : null,
  );
  const openPopoverLink = $derived(
    openPopoverTask ? (syncLinkByTaskId.get(openPopoverTask.id) ?? null) : null,
  );
  const openPopoverOutbox = $derived(
    openPopoverTask ? (activeOutboxByTaskId.get(openPopoverTask.id) ?? null) : null,
  );

  async function openExternal(url: string) {
    try {
      await openExternalUrl(url);
    } catch (err) {
      say(reportPanelError("github", err), { tone: "danger" });
    }
  }

  function openTasksView() {
    repoStore.setViewSection("work", "tasks");
  }

  async function reportIssue() {
    const title = issueTitle.trim();
    if (!title || working) return;
    const repo = $repoStore.currentPath;
    reporting = true;
    notice = null;
    try {
      const labels = issueLabels.split(",").map((label) => label.trim()).filter(Boolean);
      const outcome = await repoStore.reportIssue(title, issueBody, labels);
      if (!outcome.ok) {
        say(outcome.error ?? "Couldn't report the issue.", { tone: "danger" });
        return;
      }
      say(`Issue reported${outcome.policy ? ` — ${verdictLabel(outcome.policy)}` : ""}.`);
      issueTitle = "";
      issueBody = "";
      reportOpen = false;
      try {
        if (outcome.output) await openExternal(outcome.output);
      } catch {
        // The issue exists even if opening it fails; the URL is in the journal.
      }
      if ($repoStore.currentPath === repo) onReported();
    } catch (error) {
      say(failure("report", "the issue", error), { tone: "danger" });
    } finally {
      reporting = false;
    }
  }

  let repoTasksGeneration = 0;
  /** True once the `workbench-changed` listener is attached; tasks then reload on change, not with the issue list. */
  let tasksFollowChanges = false;
  /**
   * Change-driven task reloads through the shared live loader: one at a time,
   * spaced, and never while the window is hidden (`liveOnScreen`).
   */
  const repoTaskLoader = createLiveLoader({
    canRun: () => liveOnScreen(),
    read: async () => {
      const repo = $repoStore.currentPath;
      if (repo) await loadRepoTasks(repo);
    },
    onError: (cause) => { repoTasksError = failure("read", "the task list", cause); },
  });
  function scheduleRefreshRepoTasks() { repoTaskLoader.schedule(); }

  async function listAllSyncLinks(maxPages = 5): Promise<IssueSyncLink[]> {
    const all: IssueSyncLink[] = [];
    let cursor: string | null = null;
    for (let pageIndex = 0; pageIndex < maxPages; pageIndex += 1) {
      const page = await listGitHubIssueSync({ limit: 200, cursor });
      all.push(...page.items);
      if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
      cursor = page.next_cursor;
    }
    return all;
  }

  async function listAllOutboxEntries(maxPages = 5): Promise<OutboxEntry[]> {
    const all: OutboxEntry[] = [];
    let cursor: string | null = null;
    for (let pageIndex = 0; pageIndex < maxPages; pageIndex += 1) {
      const page = await listOutboxEntries({ limit: 200, cursor });
      all.push(...page.items);
      if (!page.has_more || !page.next_cursor || page.items.length === 0) break;
      cursor = page.next_cursor;
    }
    return all;
  }

  async function loadRepoTasks(repoPath: string = $repoStore.currentPath ?? "") {
    if (!repoPath) {
      repoTasks = null;
      repoTasksError = null;
      repoRemoteUrl = null;
      syncLinks = [];
      outboxEntries = [];
      return;
    }
    const currentGen = ++repoTasksGeneration;
    try {
      const registered = await registerRepository(repoPath);
      if ($repoStore.currentPath !== repoPath || !registered?.id || currentGen !== repoTasksGeneration) return;
      const tasks = await listAllRepositoryTasks(registered.id);
      const taskIds = new Set(tasks.map((t) => t.id));
      let nextSyncLinks: IssueSyncLink[] = [];
      let nextOutboxEntries: OutboxEntry[] = [];
      try {
        const [allLinks, allOutbox] = await Promise.all([
          listAllSyncLinks(),
          listAllOutboxEntries(),
        ]);
        nextSyncLinks = allLinks.filter((link) => taskIds.has(link.task_id));
        nextOutboxEntries = allOutbox.filter((entry) => taskIds.has(entry.task_id));
      } catch {
        // Keep the task catalog usable even if sync/outbox tables cannot be read.
      }
      if ($repoStore.currentPath === repoPath && currentGen === repoTasksGeneration) {
        repoTasks = tasks;
        repoTasksError = null;
        repoRemoteUrl = registered.remote_url ?? null;
        syncLinks = nextSyncLinks;
        outboxEntries = nextOutboxEntries;
      }
    } catch (err) {
      // Unknown, not empty: importing against a catalog that was not read
      // would re-create every task that already exists.
      if ($repoStore.currentPath === repoPath && currentGen === repoTasksGeneration) {
        repoTasks = null;
        repoTasksError = failure("read", "the task list", err);
        syncLinks = [];
        outboxEntries = [];
      }
    }
  }

  function upsertSyncLink(next: IssueSyncLink) {
    syncLinks = [next, ...syncLinks.filter((item) => item.id !== next.id && item.task_id !== next.task_id)];
  }

  function upsertOutboxEntry(next: OutboxEntry) {
    outboxEntries = [next, ...outboxEntries.filter((item) => item.id !== next.id)];
  }

  function toggleSyncPopover(issue: IssueInfo, trigger: HTMLElement) {
    if (openPopoverIssueNumber === issue.number) {
      openPopoverIssueNumber = null;
      popoverAnchorEl = null;
      return;
    }
    popoverAnchorEl = trigger;
    openPopoverIssueNumber = issue.number;
  }

  function closeSyncPopover() {
    openPopoverIssueNumber = null;
    popoverAnchorEl = null;
  }

  function syncChipDescriptor(
    issueNumber: number,
    link: IssueSyncLink | null,
    outbox: OutboxEntry | null,
  ): { tone: "ok" | "warn" | "danger" | "info" | "accent"; dotClass: string | null; label: string; title: string } {
    if (outbox?.state === "conflict") {
      return {
        tone: "danger",
        dotClass: "bg-danger",
        label: `Conflict #${issueNumber}`,
        title: `Issue #${issueNumber} has an outbound push conflict. Open sync controls.`,
      };
    }
    if (outbox?.state === "outcome_unknown") {
      return {
        tone: "warn",
        dotClass: "bg-warn",
        label: `Check push #${issueNumber}`,
        title: `Issue #${issueNumber} has an unconfirmed push. Open sync controls to reconcile.`,
      };
    }
    if (outbox?.state === "failed") {
      return {
        tone: "danger",
        dotClass: "bg-danger",
        label: `Push failed #${issueNumber}`,
        title: `Last GitHub push for issue #${issueNumber} failed. Open sync controls.`,
      };
    }
    if (outbox?.state === "pending" || outbox?.state === "delivering") {
      return {
        tone: "info",
        dotClass: "bg-accent",
        label: `Push queued #${issueNumber}`,
        title: `Issue #${issueNumber} has a queued push. Open sync controls.`,
      };
    }
    const pendingCount = link?.pending_proposal?.changed_fields.length ?? 0;
    if (link && pendingCount > 0) {
      return {
        tone: "warn",
        dotClass: "bg-warn",
        label: `Sync #${issueNumber} · ${pendingCount} update${pendingCount === 1 ? "" : "s"}`,
        title: `Issue #${issueNumber} has ${pendingCount} remote update${pendingCount === 1 ? "" : "s"} ready. Open sync controls.`,
      };
    }
    if (link) {
      return {
        tone: "ok",
        dotClass: "bg-ok",
        label: `Synced #${issueNumber}`,
        title: `Issue #${issueNumber} is linked to a task. Open sync and push controls.`,
      };
    }
    return {
      tone: "accent",
      dotClass: null,
      label: "In tasks",
      title: `Issue #${issueNumber} is in tasks without a sync link. Open sync controls to link it.`,
    };
  }

  async function syncAllLinkedIssues() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || working || repoTasks === null) return;
    const targets = [...syncLinks];
    if (targets.length === 0) {
      say("No linked issues in this repository to sync yet.");
      return;
    }
    syncingAll = true;
    notice = null;
    let checked = 0;
    let withUpdates = 0;
    let failed = 0;
    let firstError = "";
    try {
      for (const link of targets) {
        if ($repoStore.currentPath !== repoPath) return;
        try {
          const updated = await pollGitHubIssue({ id: link.id, repo_path: repoPath });
          if ($repoStore.currentPath !== repoPath) return;
          upsertSyncLink(updated);
          checked += 1;
          if ((updated.pending_proposal?.changed_fields.length ?? 0) > 0) {
            withUpdates += 1;
          }
        } catch (err) {
          failed += 1;
          if (!firstError) firstError = failure("check", `issue #${link.issue_number}`, err);
        }
      }
      if ($repoStore.currentPath === repoPath) {
        if (failed === 0) {
          const summary =
            withUpdates > 0
              ? `Synced ${checked} linked issue${checked === 1 ? "" : "s"} — ${withUpdates} with remote updates ready.`
              : `Synced ${checked} linked issue${checked === 1 ? "" : "s"} — all up to date.`;
          say(summary);
        } else {
          say(
            `Synced ${checked} of ${targets.length} linked issues (${withUpdates} with updates). ${failed} failed. ${firstError}`,
            { tone: "danger" },
          );
        }
      }
    } finally {
      syncingAll = false;
    }
  }

  async function addIssueToTask(issue: IssueInfo) {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) {
      say("No active repository found.", { tone: "danger" });
      return;
    }
    if (working) return;
    if (repoTasks === null) {
      say(TASK_CATALOG_UNREAD_MESSAGE, { tone: "danger" });
      return;
    }
    taskAddingNumber = issue.number;
    notice = null;
    try {
      const saved = await createTaskFromIssue(issue, repoPath);
      if ($repoStore.currentPath === repoPath) {
        repoTasks = [saved, ...(repoTasks ?? []).filter((t) => t.id !== saved.id)];
        void loadRepoTasks(repoPath);
        toastStore.success(`Created task for issue #${issue.number}`);
        say(`Task [#${issue.number}] created. Available on the Tasks board for agent handoff.`, { tasks: true });
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) say(failure("create", "the task", err), { tone: "danger" });
    } finally {
      taskAddingNumber = null;
    }
  }

  async function addAllIssuesToTasks() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || issues.length === 0 || working) return;
    if (repoTasks === null) {
      say(TASK_CATALOG_UNREAD_MESSAGE, { tone: "danger" });
      return;
    }
    if (unimportedIssues.length === 0) {
      say("All open issues are already in tasks.");
      return;
    }
    const pending = unimportedIssues;
    const count = pending.length;
    const confirmed = await askConfirm({
      title: "Add all issues to tasks?",
      message: `Create ${count} task${count === 1 ? "" : "s"} from open GitHub issues for coding agents to work on?`,
      confirmLabel: "Add tasks",
    });
    if (!confirmed || $repoStore.currentPath !== repoPath) return;

    batchAdding = true;
    notice = null;
    try {
      const result = await batchCreateTasksFromIssues(pending, repoPath, repoTasks);
      if ($repoStore.currentPath === repoPath) {
        repoTasks = [...result.created, ...(repoTasks ?? [])];
        if (result.created.length > 0) {
          void loadRepoTasks(repoPath);
          toastStore.success(
            `Created ${result.created.length} task${result.created.length === 1 ? "" : "s"} from GitHub issues`,
          );
          say(`Added ${result.created.length} task${result.created.length === 1 ? "" : "s"} to Tasks board for agent handoff.`, { tasks: true });
        }
        if (result.errors.length > 0) {
          say(`Added ${result.created.length} tasks. Couldn't add ${result.errors.length}. ${result.errors[0].error}`, { tone: "danger", tasks: result.created.length > 0 });
        }
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) say(failure("add", "issues to tasks", err), { tone: "danger" });
    } finally {
      batchAdding = false;
    }
  }

  onMount(() => {
    const listeners = createListenerTracker();
    if (isTauri()) {
      // Following changes is a promise to stop re-reading tasks with every issue
      // list, so it is made only while the subscription stands; a failed one
      // says so and the task list keeps following the issue list.
      tasksFollowChanges = true;
      listeners.track(subscribeWorkbenchChanges({
        changed: scheduleRefreshRepoTasks,
        unavailable: (message) => {
          tasksFollowChanges = false;
          say(`Live updates unavailable: ${message}. Tasks refresh when the issue list does.`);
        },
      }));
    }
    const returned = createLiveReturn();
    const onForeground = () => {
      const visible = liveOnScreen(), back = returned(visible);
      if (!visible) {
        repoTaskLoader.reset();
        return;
      }
      if (back) scheduleRefreshRepoTasks();
    };
    listeners.track(bindForegroundChanges(document, typeof window === "undefined" ? null : window, onForeground));
    return () => {
      tasksFollowChanges = false;
      listeners.dispose();
      repoTaskLoader.dispose();
    };
  });

  // Keyed on the repository alone: the store republishes on every status poll
  // and re-running the resets per emission would thrash this state.
  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => {
      repoTasks = null;
      repoTasksError = null;
      repoRemoteUrl = null;
      syncLinks = [];
      outboxEntries = [];
      openPopoverIssueNumber = null;
      popoverAnchorEl = null;
      notice = null;
      reportOpen = false;
      if (repo) void loadRepoTasks(repo);
    });
  });

  // The pane read a new issue list. Without a live subscription the task list
  // follows it, so "In tasks" does not go stale; with one, the change listener
  // already reloads on every change.
  let seenIssues: IssueInfo[] | null = null;
  $effect(() => {
    const next = issues;
    untrack(() => {
      if (seenIssues !== null && next !== seenIssues && !tasksFollowChanges) {
        void loadRepoTasks();
      }
      seenIssues = next;
    });
  });
</script>

{#snippet rowAction(issue: IssueInfo)}
  {@const inTask = findTaskForIssue(repoTasks, issue.number)}
  {#if inTask}
    {@const link = syncLinkByTaskId.get(inTask.id) ?? null}
    {@const outbox = activeOutboxByTaskId.get(inTask.id) ?? null}
    {@const chip = syncChipDescriptor(issue.number, link, outbox)}
    <button
      type="button"
      class="gp-chip cursor-pointer gap-1.5"
      data-tone={chip.tone}
      data-issue-sync-trigger={issue.number}
      aria-expanded={openPopoverIssueNumber === issue.number}
      aria-haspopup="dialog"
      onclick={(event) => toggleSyncPopover(issue, event.currentTarget)}
      title={chip.title}
    >
      {#if chip.dotClass}
        <span class={`h-1.5 w-1.5 rounded-full shrink-0 ${chip.dotClass}`} aria-hidden="true"></span>
      {:else}
        <CheckCircle2 size={11} class="text-ok" />
      {/if}
      <span>{chip.label}</span>
    </button>
  {:else}
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={() => addIssueToTask(issue)}
      disabled={working || repoTasks === null}
      title={`Create a task from issue #${issue.number} for agents to work on`}
    >
      {#if taskAddingNumber === issue.number}
        <LoaderCircle size={11} class="animate-spin text-accent" />
        <span>Adding…</span>
      {:else}
        <ListPlus size={11} class="text-accent" />
        <span>Add to tasks</span>
      {/if}
    </button>
  {/if}
{/snippet}

<div data-testid="issue-task-actions">
  <div class="mb-2 flex flex-wrap items-center gap-2">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      aria-expanded={reportOpen}
      onclick={() => (reportOpen = !reportOpen)}
    >
      <Bug size={13} /> Report issue…
    </button>
    {#if importPaused}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => loadRepoTasks()}
        title={repoTasksError ?? "Reading the existing task list again"}
      >
        <RefreshCw size={12} /> <span>Try again</span>
      </button>
    {/if}
    {#if issues.length > 0}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={addAllIssuesToTasks}
        disabled={working || repoTasks === null}
        title="Add every open issue that is not a task yet, for agent handoff"
      >
        {#if batchAdding}
          <LoaderCircle size={12} class="animate-spin text-accent" />
          <span>Importing…</span>
        {:else}
          <ListPlus size={12} class="text-accent" />
          <span>Add all to tasks</span>
          {#if unimportedCount > 0}<span class="gp-chip" data-tone="neutral" data-kind="count">{unimportedCount}</span>{/if}
        {/if}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={syncAllLinkedIssues}
        disabled={working || repoTasks === null || syncLinks.length === 0}
        title={syncLinks.length > 0
          ? `Poll GitHub for updates on ${syncLinks.length} linked issue${syncLinks.length === 1 ? "" : "s"}`
          : "Link or import an issue first to sync with GitHub"}
        data-testid="sync-all-linked-btn"
      >
        {#if syncingAll}
          <LoaderCircle size={12} class="animate-spin text-accent" />
          <span>Syncing…</span>
        {:else}
          <RefreshCw size={12} class="text-accent" />
          <span>Sync all linked</span>
        {/if}
      </button>
    {/if}
  </div>

  {#if reportOpen}
    <div class="gp-card mb-3 space-y-2 p-3">
      <input class="gp-field w-full" maxlength="256" placeholder="Issue title" aria-label="Issue title" bind:value={issueTitle} />
      <textarea
        class="gp-field gp-field-multi min-h-20 w-full"
        maxlength="65536"
        placeholder="What happened, what you expected, and how to reproduce it"
        aria-label="Issue description"
        bind:value={issueBody}
      ></textarea>
      <div class="flex gap-2">
        <input class="gp-field min-w-0 flex-1" placeholder="Labels, comma-separated" aria-label="Issue labels" bind:value={issueLabels} />
        <button type="button" class="gp-btn" data-variant="primary" onclick={reportIssue} disabled={!issueTitle.trim() || working}>
          {#if reporting}<LoaderCircle size={13} class="animate-spin" />{:else}<Bug size={13} />{/if} Report issue
        </button>
        <button type="button" class="gp-btn" onclick={() => (reportOpen = false)} disabled={reporting}>Cancel</button>
      </div>
    </div>
  {/if}

  {#if importPaused && repoTasksError}
    <div class="gp-notice mb-2" data-tone="unknown" role="status">
      <AlertTriangle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span class="min-w-0 flex-1">Task import paused. Couldn't read the existing task list ({repoTasksError}), so issues are not checked against it.</span>
    </div>
  {/if}

  {#if notice}
    <div class="gp-notice mb-2" data-tone={notice.tone} role="status">
      <span class="min-w-0 flex-1">{notice.text}</span>
      {#if notice.tasks}
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={openTasksView}>Open Tasks</button>
      {/if}
    </div>
  {/if}

  {@render children?.(rowAction)}

  {#if openPopoverIssue && openPopoverTask}
    <IssueSyncPopover
      issue={openPopoverIssue}
      task={openPopoverTask}
      link={openPopoverLink}
      outboxEntry={openPopoverOutbox}
      repoPath={$repoStore.currentPath ?? ""}
      {repoRemoteUrl}
      anchorEl={popoverAnchorEl}
      onClose={closeSyncPopover}
      onLinkUpdated={upsertSyncLink}
      onOutboxUpdated={upsertOutboxEntry}
      onTaskMutated={() => void loadRepoTasks()}
      onOpenTask={openTasksView}
    />
  {/if}
</div>
