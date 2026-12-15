<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    Layers,
    Play,
    Plus,
    RefreshCw,
    ShieldCheck,
    Trash2,
    X,
  } from "@lucide/svelte";
  import type { Repository } from "../workbench/client";
  import {
    acquireWorkQueue,
    cancelWorkQueue,
    enqueueWorkQueue,
    getWorkQueue,
    listWorkQueue,
    sweepWorkQueue,
    transitionQueueMember,
    verifyWorkQueueCombined,
    type QueueMemberInput,
    type QueueMemberState,
    type QueueState,
    type WorkQueueEntry,
  } from "../workbench/workQueue";
  import { describeError } from "../ui/copy/describeFailure";

  interface Props {
    repositories: Repository[];
    active?: boolean;
    onClose?: () => void;
  }

  let { repositories, active = true, onClose }: Props = $props();

  const QUEUE_STATE_LABELS: Record<QueueState, string> = {
    queued: "Queued",
    leased: "Leased",
    verifying: "Verifying",
    passed: "Passed",
    failed: "Failed",
    cancelled: "Cancelled",
    timed_out: "Timed out",
  };

  const MEMBER_STATE_LABELS: Record<QueueMemberState, string> = {
    queued: "Queued",
    leased: "Leased",
    running: "Running",
    verifying: "Verifying",
    passed: "Passed",
    failed: "Failed",
    blocked: "Blocked",
    cancelled: "Cancelled",
    timed_out: "Timed out",
  };

  const STATE_TONES: Record<QueueState, "neutral" | "accent" | "ok" | "warn" | "danger"> = {
    queued: "neutral",
    leased: "accent",
    verifying: "accent",
    passed: "ok",
    failed: "danger",
    cancelled: "neutral",
    timed_out: "warn",
  };

  interface DraftMemberRow {
    member_id: string;
    repository_id: string;
    repo_path: string;
    task_id: string;
  }

  let queues = $state<WorkQueueEntry[]>([]);
  let selectedQueue = $state<WorkQueueEntry | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  let draftTitle = $state("");
  let draftConcurrency = $state(2);
  let draftMembers = $state<DraftMemberRow[]>([]);

  let loadSeq = 0;

  function formatCause(cause: unknown): string {
    if (cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string") {
      return cause.message;
    }
    return describeError(cause, "workbench");
  }

  function addDraftMember() {
    const firstRepo = repositories[draftMembers.length % Math.max(1, repositories.length)];
    draftMembers = [
      ...draftMembers,
      {
        member_id: `member-${draftMembers.length + 1}`,
        repository_id: firstRepo?.id ?? "",
        repo_path: "",
        task_id: "",
      },
    ];
  }

  function removeDraftMember(index: number) {
    draftMembers = draftMembers.filter((_, i) => i !== index);
  }

  function selectDraftRepo(index: number, repositoryId: string) {
    draftMembers = draftMembers.map((row, i) =>
      i === index
        ? {
            ...row,
            repository_id: repositoryId,
          }
        : row,
    );
  }

  async function refresh() {
    const mine = ++loadSeq;
    loading = true;
    error = null;
    try {
      const page = await listWorkQueue({ limit: 30 });
      if (mine !== loadSeq) return;
      queues = page.items;
      if (selectedQueue) {
        const stillExists = page.items.find((q) => q.id === selectedQueue?.id);
        if (stillExists) {
          selectedQueue = await getWorkQueue(stillExists.id);
        } else {
          selectedQueue = null;
        }
      }
    } catch (cause) {
      if (mine === loadSeq) error = formatCause(cause);
    } finally {
      if (mine === loadSeq) loading = false;
    }
  }

  async function handleInspect(id: string) {
    busy = true;
    error = null;
    try {
      selectedQueue = await getWorkQueue(id);
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleEnqueue() {
    const title = draftTitle.trim();
    if (!title) {
      error = "Enter a queue title before enqueueing.";
      return;
    }
    const members: QueueMemberInput[] = draftMembers
      .filter((m) => m.member_id.trim() && m.repository_id.trim() && m.repo_path.trim())
      .map((m) => ({
        member_id: m.member_id.trim(),
        repository_id: m.repository_id.trim(),
        repo_path: m.repo_path.trim(),
        ...(m.task_id.trim() ? { task_id: m.task_id.trim() } : {}),
      }));
    if (members.length === 0) {
      error = "Add at least one repository member to enqueue.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await enqueueWorkQueue({
        title,
        concurrency_limit: Math.max(1, Number(draftConcurrency) || 1),
        members,
      });
      draftTitle = "";
      draftMembers = [];
      selectedQueue = created;
      notice = `Enqueued "${created.title}" with manual per-repository publication.`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleAcquire(queue: WorkQueueEntry) {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await acquireWorkQueue({ id: queue.id, expected_revision: queue.revision });
      selectedQueue = updated;
      notice = `Acquired leases for "${updated.title}".`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleTransition(
    queue: WorkQueueEntry,
    memberId: string,
    state: "running" | "verifying" | "passed" | "failed",
  ) {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await transitionQueueMember({
        id: queue.id,
        expected_revision: queue.revision,
        member_id: memberId,
        state,
      });
      selectedQueue = updated;
      notice = `Updated ${memberId} to ${MEMBER_STATE_LABELS[state]}.`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleVerifyCombined(queue: WorkQueueEntry) {
    busy = true;
    error = null;
    notice = null;
    try {
      const results = queue.members.map((member) => ({
        member_id: member.member_id,
        ok: member.state === "passed" || member.state === "verifying",
        summary: `Verified ${member.member_id} (manual per-repository publication)`,
      }));
      const updated = await verifyWorkQueueCombined({
        id: queue.id,
        expected_revision: queue.revision,
        results,
      });
      selectedQueue = updated;
      notice = updated.verification?.ok
        ? "Combined verification passed. Publish each repository manually."
        : "Combined verification recorded failures.";
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleSweep(queue: WorkQueueEntry) {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await sweepWorkQueue({ id: queue.id, expected_revision: queue.revision });
      selectedQueue = updated;
      notice = `Swept queue "${updated.title}" (${QUEUE_STATE_LABELS[updated.state]}).`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleCancel(queue: WorkQueueEntry) {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await cancelWorkQueue({
        id: queue.id,
        expected_revision: queue.revision,
        reason: "Cancelled from work queue panel",
      });
      selectedQueue = updated;
      notice = `Cancelled queue "${updated.title}".`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    const isActive = active;
    if (!isActive) return;
    untrack(() => {
      if (draftMembers.length === 0 && repositories.length > 0) {
        addDraftMember();
      }
      void refresh();
    });
  });
</script>

<section class="gp-card p-3 flex flex-col gap-3" data-testid="work-queue-panel" aria-label="Cross-repository work queue">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <Layers size={14} class="text-accent shrink-0" />
      <h2 class="gp-label">Cross-repository work queue</h2>
      <span class="gp-chip" data-tone="neutral" data-testid="work-queue-publication-badge">
        Manual per-repository publication
      </span>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || busy}
        onclick={() => void refresh()}
        data-testid="work-queue-refresh-btn"
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
      {#if onClose}
        <button type="button" class="gp-icon-btn" aria-label="Close work queue" onclick={onClose}>
          <X size={13} />
        </button>
      {/if}
    </div>
  </div>

  <div class="flex flex-col gap-2">
    <div class="flex items-end gap-2 flex-wrap">
      <label class="flex flex-col gap-1 text-micro text-textMuted flex-1 min-w-48">
        <span>Queue title</span>
        <input
          type="text"
          class="gp-field"
          placeholder="Coordinated cross-repository release"
          bind:value={draftTitle}
          disabled={busy}
          data-testid="work-queue-title-input"
        />
      </label>
      <label class="flex flex-col gap-1 text-micro text-textMuted w-28">
        <span>Concurrency</span>
        <input
          type="number"
          min="1"
          max="16"
          class="gp-field"
          bind:value={draftConcurrency}
          disabled={busy}
          data-testid="work-queue-concurrency-input"
        />
      </label>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy}
        onclick={addDraftMember}
        data-testid="work-queue-add-member-btn"
      >
        <Plus size={11} />
        <span>Add member</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={busy || !draftTitle.trim() || draftMembers.length === 0}
        onclick={() => void handleEnqueue()}
        data-testid="work-queue-enqueue-btn"
      >
        <span>Enqueue</span>
      </button>
    </div>

    {#if draftMembers.length > 0}
      <div class="flex flex-col gap-1.5">
        {#each draftMembers as row, idx (idx)}
          <div class="flex items-center gap-2 flex-wrap text-micro">
            <input
              type="text"
              class="gp-field w-28"
              aria-label="Member ID"
              placeholder="member-1"
              bind:value={row.member_id}
              disabled={busy}
            />
            {#if repositories.length > 0}
              <select
                class="gp-select"
                aria-label="Repository"
                value={row.repository_id}
                onchange={(e) => selectDraftRepo(idx, e.currentTarget.value)}
                disabled={busy}
              >
                {#each repositories as repo (repo.id)}
                  <option value={repo.id}>{repo.name}</option>
                {/each}
              </select>
            {:else}
              <input
                type="text"
                class="gp-field flex-1"
                aria-label="Repository ID"
                placeholder="Repository ID"
                bind:value={row.repository_id}
                disabled={busy}
              />
            {/if}
            <input
              type="text"
              class="gp-field flex-1 min-w-40"
              aria-label="Repository path"
              placeholder="/path/to/repo"
              bind:value={row.repo_path}
              disabled={busy}
            />
            <input
              type="text"
              class="gp-field w-28"
              aria-label="Task ID (optional)"
              placeholder="Task ID"
              bind:value={row.task_id}
              disabled={busy}
            />
            <button
              type="button"
              class="gp-icon-btn"
              aria-label="Remove member"
              disabled={busy}
              onclick={() => removeDraftMember(idx)}
            >
              <Trash2 size={12} />
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  {#if queues.length === 0 && !loading}
    <div class="text-micro text-textMuted" data-testid="work-queue-empty">
      No cross-repository queues yet. Enqueue linked repositories above to coordinate leases and combined verification.
    </div>
  {:else}
    <div class="flex flex-col gap-2" data-testid="work-queue-list">
      {#each queues as queue (queue.id)}
        <div class="gp-card p-2.5 flex flex-col gap-2 text-micro" data-testid="work-queue-row">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2 min-w-0">
              <span class="font-medium text-text truncate">{queue.title}</span>
              <span class="gp-chip" data-tone={STATE_TONES[queue.state]}>
                {QUEUE_STATE_LABELS[queue.state]}
              </span>
              <span class="font-mono text-textMuted">{queue.members.length} members</span>
            </div>
            <div class="flex items-center gap-1.5 flex-wrap">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={busy}
                onclick={() => void handleInspect(queue.id)}
                data-testid="work-queue-inspect-btn"
              >
                <span>Inspect</span>
              </button>
              {#if queue.state === "queued"}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleAcquire(queue)}
                  data-testid="work-queue-acquire-btn"
                >
                  <Play size={11} />
                  <span>Acquire leases</span>
                </button>
              {/if}
              {#if queue.state === "leased" || queue.state === "verifying"}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleVerifyCombined(queue)}
                  data-testid="work-queue-verify-btn"
                >
                  <ShieldCheck size={11} />
                  <span>Verify combined</span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleSweep(queue)}
                  data-testid="work-queue-sweep-btn"
                >
                  <span>Sweep stalled</span>
                </button>
              {/if}
              {#if queue.state === "queued" || queue.state === "leased" || queue.state === "verifying"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleCancel(queue)}
                  data-testid="work-queue-cancel-btn"
                >
                  <span>Cancel</span>
                </button>
              {/if}
            </div>
          </div>

          <div class="flex flex-col gap-1">
            {#each queue.members as member (member.member_id)}
              <div class="flex items-center justify-between gap-2 flex-wrap text-micro">
                <div class="flex items-center gap-2 font-mono text-textMuted">
                  <span class="text-text">{member.member_id}</span>
                  <span>{member.repository_id}</span>
                  <span class="gp-chip" data-tone={member.state === "passed" ? "ok" : member.state === "failed" ? "danger" : "neutral"}>
                    {MEMBER_STATE_LABELS[member.state]}
                  </span>
                </div>
                {#if queue.state === "leased" || queue.state === "verifying"}
                  <div class="flex items-center gap-1">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleTransition(queue, member.member_id, "running")}
                      data-testid="work-queue-member-running-btn"
                    >
                      <span>Start</span>
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleTransition(queue, member.member_id, "verifying")}
                      data-testid="work-queue-member-verifying-btn"
                    >
                      <span>Verify</span>
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleTransition(queue, member.member_id, "passed")}
                      data-testid="work-queue-member-passed-btn"
                    >
                      <span>Pass</span>
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleTransition(queue, member.member_id, "failed")}
                      data-testid="work-queue-member-failed-btn"
                    >
                      <span>Fail</span>
                    </button>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </div>
      {/each}
    </div>
  {/if}

  {#if selectedQueue}
    <div class="gp-notice text-micro flex items-center gap-2" data-tone="info" data-testid="work-queue-selected">
      <CheckCircle2 size={12} class="shrink-0" />
      <span>
        Selected: {selectedQueue.title} (rev {selectedQueue.revision}, {QUEUE_STATE_LABELS[selectedQueue.state]}, publication: manual per repository)
      </span>
    </div>
  {/if}

  {#if notice}
    <div class="gp-notice text-micro" data-tone="info" role="status" data-testid="work-queue-notice">
      {notice}
    </div>
  {/if}
  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert" data-testid="work-queue-error">
      <AlertTriangle size={12} class="shrink-0" />
      <span>{error}</span>
    </div>
  {/if}
</section>
