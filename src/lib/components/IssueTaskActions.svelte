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
    findTaskForIssue as findTaskForIssueHeuristic,
    linkedIssueNumber,
    listAllRepositoryTasks,
    TASK_CATALOG_UNREAD_MESSAGE,
  } from "../workbench/issueTask";
  import {
    linkGitHubIssue,
    pollGitHubIssue,
    type IssueSyncLink,
  } from "../workbench/githubSync";
  import {
    findLinkedTaskForIssue,
    issueInfoToSnapshot,
    listAllGitHubIssueSync,
    parseGitHubRepoSlug,
  } from "../workbench/githubSyncUi";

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
  let repoRemoteSlug = $state<string | null>(null);
  let syncLinksByTask = $state<ReadonlyMap<string, IssueSyncLink>>(new Map());
  /** Saved task IDs keyed by issue number whose initial `github_sync.link` failed and can be retried link-only. */
  let pendingLinkRetries = $state<ReadonlyMap<number, string>>(new Map());
  let taskAddingNumber = $state<number | null>(null);
  let linkingIssueNumber = $state<number | null>(null);
  let pollingIssueNumber = $state<number | null>(null);
  let batchAdding = $state(false);

  /**
   * Resolves an imported task from loaded durable sync links first (matching
   * issue number and repository slug), falling back to the title/label marker
   * heuristic only for legacy unlinked tasks.
   */
  function findTaskForIssue(tasks: readonly TaskCard[] | null, issueNumber: number): TaskCard | undefined {
    if (!Array.isArray(tasks) || issueNumber <= 0) return undefined;
    const matchedIssue = issues.find((item) => item.number === issueNumber);
    const slug = matchedIssue ? resolveIssueSlug(matchedIssue) : repoRemoteSlug;
    return findLinkedTaskForIssue(tasks, syncLinksByTask, issueNumber, slug)
      ?? findTaskForIssueHeuristic(tasks, issueNumber);
  }

  const unimportedIssues = $derived(issues.filter((issue) => !findTaskForIssue(repoTasks, issue.number)));
  // Unknown, not zero: with no catalog every issue would look new.
  const unimportedCount = $derived(repoTasks === null ? 0 : unimportedIssues.length);
  const importPaused = $derived(repoTasks === null && issues.length > 0);
  const working = $derived(
    reporting ||
      batchAdding ||
      taskAddingNumber !== null ||
      linkingIssueNumber !== null ||
      pollingIssueNumber !== null,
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

  async function loadRepoTasks(repoPath: string = $repoStore.currentPath ?? "") {
    if (!repoPath) {
      repoTasks = null;
      repoTasksError = null;
      repoRemoteSlug = null;
      syncLinksByTask = new Map();
      return;
    }
    const currentGen = ++repoTasksGeneration;
    try {
      const registered = await registerRepository(repoPath);
      if ($repoStore.currentPath !== repoPath || !registered?.id || currentGen !== repoTasksGeneration) return;
      const tasks = await listAllRepositoryTasks(registered.id);
      const links = await listAllGitHubIssueSync().catch(() => [] as IssueSyncLink[]);
      if ($repoStore.currentPath === repoPath && currentGen === repoTasksGeneration) {
        repoTasks = tasks;
        repoTasksError = null;
        repoRemoteSlug = parseGitHubRepoSlug(registered.remote_url);
        const nextLinks = new Map(links.map((item) => [item.task_id, item]));
        syncLinksByTask = nextLinks;
        if (pendingLinkRetries.size > 0) {
          const remaining = new Map<number, string>();
          for (const [issueNumber, taskId] of pendingLinkRetries) {
            if (!nextLinks.has(taskId)) remaining.set(issueNumber, taskId);
          }
          pendingLinkRetries = remaining;
        }
      }
    } catch (err) {
      // Unknown, not empty: importing against a catalog that was not read
      // would re-create every task that already exists.
      if ($repoStore.currentPath === repoPath && currentGen === repoTasksGeneration) {
        repoTasks = null;
        repoTasksError = failure("read", "the task list", err);
      }
    }
  }

  function resolveIssueSlug(issue: IssueInfo): string | null {
    return parseGitHubRepoSlug(issue.url) ?? repoRemoteSlug;
  }

  function recordSyncLink(link: IssueSyncLink) {
    const next = new Map(syncLinksByTask);
    next.set(link.task_id, link);
    syncLinksByTask = next;
    if (pendingLinkRetries.has(link.issue_number)) {
      const remaining = new Map(pendingLinkRetries);
      remaining.delete(link.issue_number);
      pendingLinkRetries = remaining;
    }
  }

  function rememberPendingLinkRetry(issueNumber: number, taskId: string) {
    const next = new Map(pendingLinkRetries);
    next.set(issueNumber, taskId);
    pendingLinkRetries = next;
  }

  async function linkCreatedTask(taskId: string, issue: IssueInfo): Promise<IssueSyncLink | null> {
    const slug = resolveIssueSlug(issue);
    if (!slug) return null;
    const link = await linkGitHubIssue({
      task_id: taskId,
      repo_slug: slug,
      issue_number: issue.number,
      issue_url: issue.url || undefined,
      outbound_opt_in: false,
      last_seen: issueInfoToSnapshot(issue),
    });
    recordSyncLink(link);
    return link;
  }

  async function retryLinkIssue(issue: IssueInfo, taskId: string) {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || working) return;
    linkingIssueNumber = issue.number;
    notice = null;
    try {
      const linked = await linkCreatedTask(taskId, issue);
      if ($repoStore.currentPath !== repoPath) return;
      if (linked) {
        toastStore.success(`Linked issue #${issue.number} for two-way sync`);
        say(`Linked existing task for issue #${issue.number} to GitHub sync.`, { tasks: true });
      } else {
        say(`Couldn't resolve a GitHub repository slug for issue #${issue.number}.`, { tone: "danger" });
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) {
        rememberPendingLinkRetry(issue.number, taskId);
        say(failure("link", `issue #${issue.number}`, err), { tone: "danger" });
      }
    } finally {
      linkingIssueNumber = null;
    }
  }

  async function syncIssueNow(issue: IssueInfo, link: IssueSyncLink) {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || working) return;
    pollingIssueNumber = issue.number;
    notice = null;
    try {
      const updated = await pollGitHubIssue({
        id: link.id,
        repo_path: repoPath,
      });
      if ($repoStore.currentPath !== repoPath) return;
      recordSyncLink(updated);
      if (updated.pending_proposal) {
        const count = updated.pending_proposal.changed_fields.length;
        toastStore.success(`Issue #${issue.number} has ${count} remote update${count === 1 ? "" : "s"} pending`);
        say(`Issue #${issue.number} has ${count} changed field${count === 1 ? "" : "s"} waiting for review on the Tasks board.`, { tasks: true });
      } else {
        say(`Issue #${issue.number} is up to date with GitHub.`);
      }
    } catch (err) {
      if ($repoStore.currentPath === repoPath) {
        say(failure("sync", `issue #${issue.number}`, err), { tone: "danger" });
      }
    } finally {
      pollingIssueNumber = null;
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
        let linkWarning = "";
        try {
          await linkCreatedTask(saved.id, issue);
        } catch (linkErr) {
          rememberPendingLinkRetry(issue.number, saved.id);
          linkWarning = ` (${failure("link", "GitHub sync", linkErr)} Use Link sync on the row to link without creating another task.)`;
        }
        toastStore.success(`Created task for issue #${issue.number}`);
        say(`Task [#${issue.number}] created. Available on the Tasks board for agent handoff.${linkWarning}`, {
          tone: linkWarning ? "danger" : "info",
          tasks: true,
        });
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
        const byNumber = new Map(pending.map((item) => [item.number, item]));
        let linkFailures = 0;
        for (const created of result.created) {
          const num = linkedIssueNumber(created);
          const matched = num !== null ? byNumber.get(num) : undefined;
          if (!matched) continue;
          try {
            await linkCreatedTask(created.id, matched);
          } catch {
            rememberPendingLinkRetry(matched.number, created.id);
            linkFailures += 1;
          }
        }
        if (result.created.length > 0) {
          toastStore.success(
            `Created ${result.created.length} task${result.created.length === 1 ? "" : "s"} from GitHub issues`,
          );
          const linkNote = linkFailures > 0
            ? ` ${linkFailures} couldn't be linked for two-way sync. Use Link sync on those rows to link the saved tasks.`
            : "";
          say(`Added ${result.created.length} task${result.created.length === 1 ? "" : "s"} to Tasks board for agent handoff.${linkNote}`, {
            tone: linkFailures > 0 ? "danger" : "info",
            tasks: true,
          });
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
      repoRemoteSlug = null;
      syncLinksByTask = new Map();
      pendingLinkRetries = new Map();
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
  {@const syncLink = inTask ? syncLinksByTask.get(inTask.id) : undefined}
  {@const pendingRetryTaskId = !syncLink ? pendingLinkRetries.get(issue.number) : undefined}
  {#if inTask}
    <button
      type="button"
      class="gp-chip cursor-pointer gap-1"
      data-tone="accent"
      onclick={openTasksView}
      title={`Issue #${issue.number} is in tasks. Open the Tasks board.`}
    >
      <CheckCircle2 size={11} class="text-ok" />
      <span>In tasks</span>
    </button>
    {#if syncLink?.pending_proposal}
      <button
        type="button"
        class="gp-chip cursor-pointer gap-1"
        data-tone="warn"
        data-testid="issue-sync-pending"
        onclick={openTasksView}
        title={`Issue #${issue.number} has ${syncLink.pending_proposal.changed_fields.length} remote change(s) pending review.`}
      >
        <span>Update pending</span>
      </button>
    {/if}
    {#if syncLink}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="issue-sync-now"
        onclick={() => void syncIssueNow(issue, syncLink)}
        disabled={working}
        title={`Poll GitHub for updates to issue #${issue.number}`}
      >
        {#if pollingIssueNumber === issue.number}
          <LoaderCircle size={11} class="animate-spin text-accent" />
          <span>Syncing…</span>
        {:else}
          <RefreshCw size={11} />
          <span>Sync now</span>
        {/if}
      </button>
    {:else if pendingRetryTaskId}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="issue-sync-link-retry"
        onclick={() => void retryLinkIssue(issue, pendingRetryTaskId)}
        disabled={working}
        title={`Link the existing task for issue #${issue.number} to GitHub sync without creating a duplicate task`}
      >
        {#if linkingIssueNumber === issue.number}
          <LoaderCircle size={11} class="animate-spin text-accent" />
          <span>Linking…</span>
        {:else}
          <RefreshCw size={11} />
          <span>Link sync</span>
        {/if}
      </button>
    {/if}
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
</div>
