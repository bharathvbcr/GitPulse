<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    Clock,
    GitBranch,
    GitPullRequest,
    Inbox,
    Layers,
    RefreshCw,
    Search,
    Server,
    XCircle,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import { prInboxStore } from "../stores/prInboxStore";
  import { askConfirm } from "../stores/modalStore";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import { toastStore } from "../stores/toastStore";
  import { confirmAndRunPrAction } from "../github/prActions";
  import { invalidateGitHubContext } from "../ipc/githubContext";
  import {
    buildInboxRepoGroups,
    filterInboxPullRequests,
    INBOX_QUEUE_LABELS,
    INBOX_QUEUES,
    inboxQueueCounts,
    type InboxQueue,
    type InboxStackRow,
  } from "../github/inboxModel";
  import { relativeAge } from "../github/remoteFilter";
  import type { InboxPullRequest, StackRecoveryPlan } from "../github/types";
  import PullRequestDetail from "./github/PullRequestDetail.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let activeQueue = $state<InboxQueue>("review");
  let searchQuery = $state("");
  let selectedKey = $state<string | null>(null);
  let recovering = $state(false);
  let recoveryProgress = $state<string | null>(null);
  let recoveryError = $state<string | null>(null);
  let searchInputEl = $state<HTMLInputElement | null>(null);

  const configuredRepoPaths = $derived.by(() => {
    const paths = new Set<string>();
    for (const tab of $repoStore.openTabs) {
      if (tab.path) paths.add(tab.path);
    }
    if ($repoStore.currentPath) paths.add($repoStore.currentPath);
    return [...paths];
  });

  const queueCounts = $derived(
    inboxQueueCounts($prInboxStore.pullRequests, $prInboxStore.viewerLogin),
  );

  const visiblePrs = $derived(
    filterInboxPullRequests(
      $prInboxStore.pullRequests,
      activeQueue,
      $prInboxStore.viewerLogin,
      searchQuery,
    ),
  );

  const repoGroups = $derived(
    buildInboxRepoGroups(
      visiblePrs,
      $prInboxStore.pullRequests,
      $prInboxStore.stackLinks,
    ),
  );

  const allRows = $derived<InboxStackRow[]>(repoGroups.flatMap((g) => g.rows));

  function prRowKey(pr: Pick<InboxPullRequest, "repo_path" | "number">): string {
    return `${pr.repo_path}#${pr.number}`;
  }

  const selectedRow = $derived.by<InboxStackRow | null>(() => {
    if (allRows.length === 0) return null;
    if (selectedKey) {
      const found = allRows.find((r) => prRowKey(r.pr) === selectedKey);
      if (found) return found;
    }
    return allRows.find((r) => !r.isMergedParent) ?? allRows[0] ?? null;
  });

  const lastSyncedLabel = $derived.by(() => {
    if (!$prInboxStore.lastSyncedAtMs) return "Not synced yet";
    const iso = new Date($prInboxStore.lastSyncedAtMs).toISOString();
    const age = relativeAge(iso, Date.now());
    return age ? `Synced ${age}` : "Synced just now";
  });

  const repoCountLabel = $derived(
    `${Math.max($prInboxStore.repos.length, configuredRepoPaths.length)} ${
      Math.max($prInboxStore.repos.length, configuredRepoPaths.length) === 1 ? "repo" : "repos"
    }`,
  );

  let hydratedKey: string | null = null;

  $effect(() => {
    if (!active) return;
    const paths = configuredRepoPaths;
    const key = paths.join("|");
    if (key === hydratedKey) return;
    hydratedKey = key;
    untrack(() => {
      void prInboxStore.hydrate(paths).then(() => {
        if (paths.length > 0) void prInboxStore.sync(paths);
      });
    });
  });

  function handleWindowKeydown(event: KeyboardEvent) {
    if (!active) return;
    const target = event.target as HTMLElement | null;
    const inInput =
      target &&
      (target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.isContentEditable);
    if (event.key === "/" && !inInput) {
      event.preventDefault();
      searchInputEl?.focus();
    }
  }

  function refreshInbox() {
    void prInboxStore.sync(configuredRepoPaths);
  }

  function ciBadgeTone(status: string): "ok" | "warn" | "danger" | "neutral" {
    const normalized = status.trim().toLowerCase();
    if (normalized === "success" || normalized === "passing") return "ok";
    if (normalized === "pending" || normalized === "running") return "warn";
    if (normalized === "failure" || normalized === "error" || normalized === "failing") {
      return "danger";
    }
    return "neutral";
  }

  function ciBadgeLabel(status: string): string {
    const normalized = status.trim().toLowerCase();
    if (normalized === "success" || normalized === "passing") return "Passing";
    if (normalized === "pending" || normalized === "running") return "Running";
    if (normalized === "failure" || normalized === "error" || normalized === "failing") {
      return "Failing";
    }
    return "No checks";
  }

  async function runStackRecovery(row: InboxStackRow) {
    if (recovering || !row.mergedParentBranch) return;
    recovering = true;
    recoveryError = null;
    recoveryProgress = "Planning stack recovery…";
    try {
      const plan = await invoke<StackRecoveryPlan>("cmd_stack_recovery_plan", {
        repoPath: row.pr.repo_path,
        mergedBranch: row.mergedParentBranch,
        remote: "origin",
        rootBase: "main",
      });

      const lines: string[] = [
        `Parent ${row.mergedParentPr ? `#${row.mergedParentPr} ` : ""}(${plan.merged_parent_branch}) merged into ${plan.root_base}.`,
      ];
      if (plan.restack_steps.length > 0) {
        lines.push(
          `Rebase locally: ${plan.restack_steps.map((s) => `${s.branch} → ${s.onto}`).join(", ")}`,
        );
      }
      if (plan.push_plan.length > 0) {
        lines.push(
          `Push with pinned lease: ${plan.push_plan.map((p) => p.branch).join(", ")}`,
        );
      }
      if (plan.retarget_actions.length > 0) {
        lines.push(
          `Retarget PR base on GitHub: ${plan.retarget_actions
            .map((r) => `${r.pr_number ? `#${r.pr_number}` : r.branch} → ${r.new_base}`)
            .join(", ")}`,
        );
      }

      const confirmed = await askConfirm({
        title: "Retarget and Restack",
        message: lines.join("\n\n"),
        confirmLabel: `Retarget and restack (${Math.max(plan.restack_steps.length, 1)} ${
          plan.restack_steps.length === 1 ? "PR" : "PRs"
        })`,
        destructive: false,
      });
      if (!confirmed) return;

      for (const step of plan.restack_steps) {
        recoveryProgress = `Rebasing ${step.branch} onto ${step.onto}…`;
        const res = await invoke<Guarded<string>>("cmd_restack", {
          repoPath: plan.repo_path,
          branch: step.branch,
          onto: step.onto,
          forkPoint: step.fork_point,
        });
        harnessStore.recordVerdict(res.policy, plan.repo_path);
      }

      for (const pushStep of plan.push_plan) {
        recoveryProgress = `Pushing ${pushStep.branch} with pinned lease…`;
        const res = await invoke<Guarded<string>>("cmd_push_stack_lease", {
          repoPath: plan.repo_path,
          remote: pushStep.remote,
          branch: pushStep.branch,
          expectedRemoteOid: pushStep.expected_remote_oid,
          allowSecrets: false,
        });
        harnessStore.recordVerdict(res.policy, plan.repo_path);
      }

      for (const retarget of plan.retarget_actions) {
        if (!retarget.pr_number) continue;
        recoveryProgress = `Retargeting #${retarget.pr_number} onto ${retarget.new_base}…`;
        await confirmAndRunPrAction(
          plan.repo_path,
          { kind: "edit_base", number: retarget.pr_number, base: retarget.new_base },
          row.pr.repo_slug,
          {},
        );
      }

      invalidateGitHubContext(plan.repo_path);
      toastStore.success(`Restacked and retargeted onto ${plan.root_base}.`);
      await prInboxStore.sync(configuredRepoPaths);
    } catch (err) {
      recoveryError = err instanceof Error ? err.message : String(err);
    } finally {
      recovering = false;
      recoveryProgress = null;
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div class="flex flex-1 min-h-0 min-w-0 bg-background text-textPrimary" data-testid="pr-inbox-view">
  <!-- Left Inbox Pane (38% width) -->
  <section class="w-[38%] min-w-[320px] max-w-[540px] shrink-0 h-full flex flex-col bg-surface">
    <!-- Top Queue Switcher Tabs -->
    <div class="px-3 pt-2.5 pb-2 bg-surface">
      <div class="flex items-center flex-wrap gap-1" role="tablist" aria-label="Pull request queues">
        {#each INBOX_QUEUES as queue (queue)}
          {@const selected = activeQueue === queue}
          <button
            type="button"
            role="tab"
            aria-selected={selected}
            class="px-1.5 py-1 rounded-md text-meta font-medium whitespace-nowrap flex items-center gap-1 transition-colors {selected
              ? 'bg-accent/15 text-accent'
              : 'text-textMuted hover:text-textPrimary hover:bg-elevated/60'}"
            onclick={() => (activeQueue = queue)}
            data-testid="inbox-queue-{queue}"
          >
            <span>{INBOX_QUEUE_LABELS[queue]}</span>
            <span class="gp-chip" data-tone={selected ? "accent" : "neutral"}>{queueCounts[queue]}</span>
          </button>
        {/each}
      </div>
    </div>

    <!-- Search Bar -->
    <div class="px-3 pb-3 bg-surface">
      <div class="relative flex items-center">
        <Search size={14} class="text-textMuted absolute left-2.5 pointer-events-none" />
        <input
          bind:this={searchInputEl}
          bind:value={searchQuery}
          type="text"
          class="gp-field w-full pl-8 pr-8 text-meta"
          placeholder="Filter PRs by title, #number, author, or branch…"
          aria-label="Filter pull requests"
          data-testid="inbox-search"
        />
        <kbd class="gp-keycap absolute right-2 text-micro">/</kbd>
      </div>
    </div>

    <!-- Offline / Rate-Limit Staleness Banner -->
    {#if $prInboxStore.stale || $prInboxStore.warning}
      <div class="mx-3 mb-2 px-3 py-2 rounded-lg bg-warn/10 text-warn text-meta flex items-center justify-between gap-2" role="status" data-testid="inbox-stale-banner">
        <div class="flex items-center gap-2 min-w-0">
          <AlertTriangle size={14} class="shrink-0" />
          <span class="truncate">
            {$prInboxStore.warning || "Offline — showing cached pull requests."}
            {#if $prInboxStore.lastSyncedAtMs}
              · {lastSyncedLabel}
            {/if}
          </span>
        </div>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={$prInboxStore.syncing}
          onclick={refreshInbox}
        >
          Try again
        </button>
      </div>
    {/if}

    <!-- Cross-Repository Pull Request List -->
    <div class="flex-1 overflow-y-auto min-h-0 px-2 pb-2 space-y-2">
      {#if $prInboxStore.loadingCache && $prInboxStore.pullRequests.length === 0}
        <div class="p-4">
          <Skeleton variant="text" count={6} />
        </div>
      {:else if repoGroups.length === 0}
        <div class="p-6">
          <EmptyState
            icon={Inbox}
            title="No pull requests in {INBOX_QUEUE_LABELS[activeQueue]}"
            hint={configuredRepoPaths.length === 0
              ? "Open one or more repositories to populate your cross-repository pull request inbox."
              : "Sync again or switch queues to inspect other open pull requests."}
            action={configuredRepoPaths.length > 0
              ? { label: $prInboxStore.syncing ? "Syncing…" : "Refresh inbox", onClick: refreshInbox }
              : undefined}
          />
        </div>
      {:else}
        {#each repoGroups as group (group.repoPath)}
          <div class="rounded-lg bg-background/70 overflow-hidden">
            <!-- Repository Group Header -->
            <div class="px-3 py-2 bg-elevated/70 flex items-center justify-between sticky top-0">
              <div class="flex items-center gap-2 min-w-0">
                <Server size={13} class="text-textMuted shrink-0" />
                <span class="font-mono text-meta text-textPrimary truncate">{group.repoSlug}</span>
              </div>
              <span class="font-mono text-micro text-textMuted shrink-0">
                {group.stackedCount > 0 ? `${group.stackedCount} stacked` : `${group.openCount} open`}
              </span>
            </div>

            <!-- Rows (Interactive Stack Tree + Standalone PRs) -->
            <div class="space-y-px">
              {#each group.rows as row (prRowKey(row.pr))}
                {@const isSelected = selectedRow !== null && prRowKey(selectedRow.pr) === prRowKey(row.pr)}
                {@const inStack = row.stackIndex !== null && row.stackTotal !== null}
                {@const ciTone = ciBadgeTone(row.pr.ci_status)}
                <button
                  type="button"
                  class="w-full text-left relative px-3 py-2.5 transition-colors cursor-pointer {inStack
                    ? 'pl-9'
                    : ''} {isSelected
                    ? 'bg-elevated'
                    : 'hover:bg-surface/80'}"
                  onclick={() => (selectedKey = prRowKey(row.pr))}
                  data-testid="inbox-pr-row-{row.pr.number}"
                >
                  {#if isSelected}
                    <span class="absolute left-0 top-1.5 bottom-1.5 w-0.5 rounded-r bg-accent" aria-hidden="true"></span>
                  {/if}
                  {#if inStack}
                    <span
                      class="absolute left-5 w-px bg-edge {row.stackIndex === 1
                        ? 'top-5 bottom-0'
                        : row.stackIndex === row.stackTotal
                          ? 'top-0 h-4'
                          : 'top-0 bottom-0'}"
                      aria-hidden="true"
                    ></span>
                    <span
                      class="absolute left-4 top-3.5 w-2.5 h-2.5 rounded-full ring-2 ring-background {row.isMergedParent
                        ? 'bg-accent'
                        : row.parentSquashed
                          ? 'bg-warn'
                          : 'bg-textMuted'}"
                      aria-hidden="true"
                    ></span>
                  {/if}

                  <div class="flex items-center justify-between gap-2 mb-1">
                    <div class="flex items-center gap-1.5 min-w-0">
                      {#if inStack}
                        <span class="gp-chip font-mono" data-tone={isSelected ? "accent" : "neutral"}>
                          {row.stackIndex}/{row.stackTotal}
                        </span>
                      {/if}
                      <span class="font-mono text-micro {isSelected ? 'text-accent' : 'text-textMuted'}">
                        #{row.pr.number}
                      </span>
                      <span
                        class="text-meta truncate {row.isMergedParent
                          ? 'text-textMuted line-through'
                          : 'text-textPrimary font-medium'}"
                      >
                        {row.pr.title}
                      </span>
                    </div>

                    {#if row.isMergedParent}
                      <span class="gp-chip shrink-0" data-tone="accent">Merged</span>
                    {:else}
                      <span class="gp-chip shrink-0 flex items-center gap-1" data-tone={ciTone}>
                        {#if ciTone === "ok"}
                          <CheckCircle2 size={11} />
                        {:else if ciTone === "warn"}
                          <Clock size={11} />
                        {:else if ciTone === "danger"}
                          <XCircle size={11} />
                        {/if}
                        <span>{ciBadgeLabel(row.pr.ci_status)}</span>
                      </span>
                    {/if}
                  </div>

                  <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5 font-mono text-micro text-textMuted min-w-0">
                      <span>@{row.pr.author || "unknown"}</span>
                      <span>·</span>
                      <span class="truncate">{row.pr.head_ref}</span>
                    </div>
                    <div class="flex items-center gap-1.5 shrink-0">
                      {#if row.parentSquashed}
                        <span class="gp-chip" data-tone="warn" data-testid="parent-squashed-badge">
                          Parent squashed
                        </span>
                      {/if}
                      {#if row.pr.is_draft}
                        <span class="gp-chip" data-tone="neutral">Draft</span>
                      {/if}
                    </div>
                  </div>
                </button>
              {/each}
            </div>
          </div>
        {/each}
      {/if}
    </div>

    <!-- Bottom Local Cache Status Footer -->
    <footer class="px-3 py-2 bg-elevated/50 flex items-center justify-between gap-2">
      <div class="flex items-center gap-2 min-w-0">
        <span
          class="w-2 h-2 rounded-full shrink-0 {$prInboxStore.stale
            ? 'bg-warn'
            : $prInboxStore.syncing
              ? 'bg-accent'
              : 'bg-ok'}"
        ></span>
        <span class="font-mono text-micro text-textMuted truncate" data-testid="inbox-sync-status">
          {$prInboxStore.syncing ? "Syncing…" : `${lastSyncedLabel} · ${repoCountLabel}`}
        </span>
      </div>
      <button
        type="button"
        class="gp-icon-btn"
        disabled={$prInboxStore.syncing || configuredRepoPaths.length === 0}
        onclick={refreshInbox}
        title="Refresh pull request inbox"
        aria-label="Refresh pull request inbox"
      >
        <RefreshCw size={13} class={$prInboxStore.syncing ? "animate-spin" : ""} />
      </button>
    </footer>
  </section>

  <!-- Right Detail Pane (62% width) -->
  <section class="flex-1 h-full flex flex-col min-w-0 bg-background">
    {#if selectedRow}
      {@const pr = selectedRow.pr}
      <!-- Sticky PR Header -->
      <header class="px-5 py-3.5 bg-surface/50 shrink-0">
        <div class="flex items-center gap-2 mb-1 font-mono text-micro text-textMuted flex-wrap">
          <span>{pr.repo_slug}</span>
          <span>·</span>
          <span>@{pr.author || "unknown"}</span>
          <span>·</span>
          <span class="gp-chip font-mono" data-tone="neutral">
            <GitBranch size={11} />
            {pr.head_ref} → {pr.base_ref}
          </span>
        </div>
        <div class="flex items-center gap-2 min-w-0">
          <GitPullRequest size={16} class="text-accent shrink-0" />
          <h1 class="text-section font-semibold text-textPrimary truncate">
            #{pr.number} {pr.title}
          </h1>
        </div>
      </header>

      <!-- Dedicated Stack Recovery Bar -->
      {#if selectedRow.parentSquashed && selectedRow.mergedParentBranch}
        <div
          class="mx-5 mt-3 px-4 py-2.5 rounded-lg bg-warn/10 flex items-center justify-between gap-4 shrink-0"
          data-testid="stack-recovery-bar"
        >
          <div class="flex items-center gap-2.5 min-w-0 text-meta text-warn">
            <AlertTriangle size={16} class="shrink-0" />
            <span class="truncate">
              Parent {selectedRow.mergedParentPr ? `#${selectedRow.mergedParentPr}` : selectedRow.mergedParentBranch} squash-merged into main · {selectedRow.affectedChildCount} child {selectedRow.affectedChildCount === 1 ? "PR" : "PRs"} ready
            </span>
          </div>
          <button
            type="button"
            class="gp-btn shrink-0 flex items-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={recovering}
            onclick={() => void runStackRecovery(selectedRow)}
            data-testid="retarget-and-restack-btn"
          >
            <Layers size={14} />
            <span>
              {recoveryProgress ??
                `Retarget and restack (${Math.max(selectedRow.affectedChildCount, 1)} ${
                  selectedRow.affectedChildCount === 1 ? "PR" : "PRs"
                })`}
            </span>
          </button>
        </div>
      {/if}

      {#if recoveryError}
        <div class="mx-5 mt-2 px-4 py-2 rounded-lg bg-danger/10 text-danger text-meta" role="alert">
          {recoveryError}
        </div>
      {/if}

      <!-- Embedded PullRequestDetail.svelte -->
      <div class="flex-1 overflow-y-auto px-5 py-3 min-h-0">
        <PullRequestDetail
          repoPath={pr.repo_path}
          number={pr.number}
          slug={pr.repo_slug}
          onChanged={(message) => {
            toastStore.info(message);
            void prInboxStore.sync(configuredRepoPaths);
          }}
          onCheckedOut={(message) => {
            toastStore.info(message);
            void repoStore.refresh();
          }}
          onWorktreeOpened={(message) => {
            toastStore.info(message);
          }}
        />
      </div>
    {:else}
      <div class="flex-1 flex items-center justify-center p-8">
        <EmptyState
          icon={GitPullRequest}
          title="Select a pull request"
          hint="Pick any pull request from the left rail to inspect its diff, CI status, and stack actions."
        />
      </div>
    {/if}
  </section>
</div>
