<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import { createRepoPanelCache } from "../../panels/repoPanelCache";
  import type { DashboardTasks } from "../../work/dashboardTasks";
  import type { GitIdentity } from "../../repos/gitPreflight";

  type TasksRead = { tasks: DashboardTasks; identity: GitIdentity | null };
  // Survives the per-tab remount, so coming back shows the last answer while the next one loads.
  const cache = createRepoPanelCache<TasksRead>();
</script>

<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { get } from "svelte/store";
  import ListChecks from "@lucide/svelte/icons/list-checks";
  import DashboardCard from "./DashboardCard.svelte";
  import DashboardRow from "./DashboardRow.svelte";
  import DeadlineStrip from "./DeadlineStrip.svelte";
  import SegmentBar from "./SegmentBar.svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { featureStore } from "../../features/featureStore";
  import { surfaceDisabled } from "../../features/clamp";
  import { isCaseInsensitiveFs } from "../../repos/paths";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { deadlineDays, OPEN_STATUSES, ownedBy, rankTasks, type Segment, type SegmentFill } from "../../work/dashboard";
  import { readDashboardTasks } from "../../work/dashboardTasks";
  import { explainError, type TaskCard } from "../../workbench/client";
  import { createLiveLoader, LIVE_RETRY_MAX_MS, liveOnScreen } from "../../workbench/liveLoader";
  import { dueLabel, relativeDue } from "../../workbench/taskDue";
  import { requestTaskOpen } from "../../workbench/taskOpen";
  import { priorityLabel } from "../../workbench/taskPriority";
  import { STATUS_LABELS } from "../../workbench/vocabulary";

  /** Open tasks linked to this repository: how far along, what is due, and who has it. */
  let { now }: { now: number } = $props();

  let read = $state<TasksRead | null>(null);
  let failed = $state<string | null>(null);
  /** The last read matched no repository while this checkout's own was still unknown. */
  let unplaced = $state(false);

  const { openTabs } = repoStore;
  // A linked worktree's tasks are filed under the repository it belongs to.
  // The value settles a moment after the tab opens, and the read follows it.
  const familyRoot = $derived($openTabs.find((tab) => tab.isActive)?.familyRoot ?? null);

  const loader = createLiveLoader({
    canRun: () => liveOnScreen() && get(currentRepoPath) !== null,
    read: async (_mode, isCurrent) => {
      const repo = get(currentRepoPath);
      if (!repo) return;
      const paths = familyRoot ? [repo, familyRoot] : [repo];
      const [tasks, identity] = await Promise.all([
        readDashboardTasks(paths, { caseInsensitive: isCaseInsensitiveFs() }),
        // Only marks which tasks are the reader's; without it none is marked.
        repoStore.gitIdentity().catch(() => null),
      ]);
      if (!isCurrent()) return;
      failed = null;
      // A linked worktree's tasks are filed under its repository. Until that
      // is known, no match is not "no tasks"; the read repeats when it is.
      unplaced = !tasks.registered && familyRoot === null;
      if (unplaced) { read = null; return; }
      read = { tasks, identity };
      cache.set(repo, read);
    },
    onError: (cause) => {
      const copy = describeFailure({ verb: "load", object: "tasks" }, explainError(cause));
      failed = [copy.headline, copy.detail].filter(Boolean).join(" ");
    },
    retry: { baseMs: 1_500, maxMs: LIVE_RETRY_MAX_MS },
  });

  $effect(() => {
    const repo = $currentRepoPath;
    void familyRoot;
    untrack(() => {
      loader.reset();
      read = (repo && cache.get(repo)) || null;
      failed = null;
      unplaced = false;
      void loader.load();
    });
  });

  onMount(() => {
    const disconnect = loader.connect({ onVisibility: () => {}, onUnavailable: () => {} });
    return () => { disconnect(); loader.dispose(); };
  });

  const notice = $derived(
    failed ?? (unplaced && !$repoStore.isLoading ? "Couldn't tell which repository this checkout belongs to, so its tasks are not shown." : null),
  );

  const nowSec = $derived(Math.floor(now / 1000));
  const mine = $derived.by(() => {
    const identity = read?.identity ?? null;
    return (task: TaskCard) => ownedBy(task.owner, identity);
  });
  const tasks = $derived(read ? rankTasks(read.tasks.tasks, mine) : null);
  const total = $derived(read ? OPEN_STATUSES.reduce((sum, status) => sum + (read?.tasks.counts[status] ?? 0), 0) : null);
  const deadlines = $derived(deadlineDays(tasks ?? [], now));
  const dated = $derived(deadlines.overdue + deadlines.later + deadlines.days.reduce((sum, day) => sum + day.count, 0));
  const yours = $derived((tasks ?? []).filter(mine).length);
  const more = $derived(read?.tasks.truncated ? "+" : "");
  const caption = $derived([
    "open",
    deadlines.overdue > 0 ? `${deadlines.overdue}${more} overdue` : "",
    yours > 0 ? `${yours}${more} assigned to you` : "",
  ].filter(Boolean).join(" · "));

  const FILL: Record<(typeof OPEN_STATUSES)[number], SegmentFill> = { in_progress: "step4", review: "step3", ready: "step2", backlog: "step1" };
  const segments = $derived<Segment[]>(OPEN_STATUSES.map((status) => ({
    key: status, label: STATUS_LABELS[status], count: read?.tasks.counts[status] ?? 0, fill: FILL[status],
  })));

  const boardOff = $derived(surfaceDisabled("tasks", $featureStore.disabled));
  function open(task: TaskCard): void {
    // The board that opens one task is the global one; with it off, the repository's own board is the nearest.
    if (boardOff) repoStore.setActiveTab("work", "tasks");
    else requestTaskOpen(task.id);
  }
  const owner = (task: TaskCard) => (mine(task) ? "assigned to you" : task.owner ? `assigned to ${task.owner}` : "unassigned");
</script>

<DashboardCard
  id="tasks" title="Tasks and deadlines" icon={ListChecks}
  items={tasks} count={total} {caption} itemKey={(task) => task.id} noun="tasks"
  empty="No open tasks for this repository."
  loading={notice === null} {notice} onRetry={() => void loader.load()}
  action={{ label: "Board", onClick: () => repoStore.setActiveTab("work", "tasks") }}
>
  {#snippet visual()}
    {#if tasks?.length}
      <SegmentBar label="Tasks by status" {segments} />
      {#if dated > 0}
        <div class="flex flex-col gap-1">
          <p class="gp-label">Due in the next {deadlines.days.length} days{read?.tasks.truncated ? `, among the ${tasks.length} tasks read` : ""}</p>
          <DeadlineStrip days={deadlines.days} partial={read?.tasks.truncated} />
        </div>
      {:else}
        <p class="text-micro text-textMuted">{read?.tasks.truncated ? "None of the tasks read has a due date." : "No task has a due date."}</p>
      {/if}
    {/if}
  {/snippet}
  {#snippet row(task)}
    {@const due = relativeDue(task.due_at, nowSec)}
    <DashboardRow
      title="Open {task.title}" primary={task.title}
      secondary="{STATUS_LABELS[task.status]} · {priorityLabel(task.priority)} · {owner(task)}"
      onclick={() => open(task)}
    >
      {#snippet trailing()}
        {#if due.text}
          <span
            class="gp-chip" data-kind="label" title={dueLabel(task.due_at)}
            data-tone={due.state === "overdue" ? "danger" : due.state === "soon" ? "warn" : "neutral"}
          >{due.state === "overdue" ? "Overdue" : "Due"} {due.text}</span>
        {/if}
      {/snippet}
    </DashboardRow>
  {/snippet}
</DashboardCard>
