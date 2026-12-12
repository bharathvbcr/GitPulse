<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import {
    AlertTriangle,
    ArrowDownLeft,
    ArrowUpRight,
    ExternalLink,
    LoaderCircle,
    Lock,
    RefreshCw,
    RotateCcw,
    X,
  } from "@lucide/svelte";
  import { openExternal } from "../desktop/openExternal";
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";
  import { explainError, getTask, WorkbenchError, type Task } from "../workbench/client";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    getGitHubIssueSync,
    linkGitHubIssue,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxPreview,
    type SyncField,
  } from "../workbench/githubSync";
  import {
    buildOutboxIdempotencyKey,
    describeSyncField,
    isActiveOutboxEntry,
    listAllOutboxEntries,
    summarizeOutboxConflicts,
  } from "../workbench/githubSyncUi";

  let {
    task,
    repoPath = "",
    dirty = false,
    disabled = false,
    onTaskUpdated,
    onSyncChanged,
    onAcceptingChange,
  }: {
    task: Task;
    repoPath?: string;
    dirty?: boolean;
    disabled?: boolean;
    onTaskUpdated: (saved: Task) => void;
    onSyncChanged?: () => void;
    onAcceptingChange?: (accepting: boolean) => void;
  } = $props();

  let link = $state<IssueSyncLink | null>(null);
  let outboxEntries = $state<OutboxEntry[]>([]);
  let loading = $state(false);
  let loadError = $state("");
  let outboxLoadError = $state("");
  let actionError = $state("");
  let statusNote = $state("");

  let polling = $state(false);
  let togglingOptIn = $state(false);
  let accepting = $state(false);
  let dismissing = $state(false);
  let previewing = $state(false);
  let delivering = $state(false);
  let retryingId = $state<string | null>(null);
  let cancellingId = $state<string | null>(null);

  let selectedFields = $state<SyncField[]>([]);
  let preview = $state<OutboxPreview | null>(null);
  let previewIdempotencyKey = $state<string | null>(null);
  let pushConfirmed = $state(false);

  let disposed = false;
  let loadTicket = 0;

  onDestroy(() => {
    disposed = true;
    if (accepting) onAcceptingChange?.(false);
  });

  const activeOutbox = $derived(outboxEntries.filter(isActiveOutboxEntry));
  const busy = $derived(
    disabled ||
      loading ||
      polling ||
      togglingOptIn ||
      accepting ||
      dismissing ||
      previewing ||
      delivering ||
      retryingId !== null ||
      cancellingId !== null,
  );
  const previewConflicts = $derived(summarizeOutboxConflicts(preview?.conflicts));
  const canDeliverPreview = $derived(
    Boolean(
      link?.outbound_opt_in &&
        preview?.can_enqueue &&
        preview?.payload_digest &&
        pushConfirmed &&
        repoPath.trim() &&
        !busy &&
        !dirty,
    ),
  );

  function syncSelectedFields(nextLink: IssueSyncLink | null) {
    const applicable = nextLink?.pending_proposal?.applicable_fields ?? [];
    selectedFields = [...applicable];
  }

  async function loadSyncData(taskId: string) {
    const ticket = ++loadTicket;
    loading = true;
    loadError = "";
    outboxLoadError = "";
    try {
      const [linkOutcome, outboxOutcome] = await Promise.allSettled([
        getGitHubIssueSync({ task_id: taskId }).catch((cause: unknown) => {
          if (cause instanceof WorkbenchError && cause.code === "not_found") return null;
          throw cause;
        }),
        listAllOutboxEntries({ task_id: taskId }),
      ]);
      if (disposed || ticket !== loadTicket) return;
      if (linkOutcome.status === "fulfilled") {
        link = linkOutcome.value;
        syncSelectedFields(linkOutcome.value);
      } else {
        loadError = explainError(linkOutcome.reason);
      }
      if (outboxOutcome.status === "fulfilled") {
        outboxEntries = outboxOutcome.value;
        outboxLoadError = "";
      } else {
        outboxLoadError = `Outbox status unavailable: ${explainError(outboxOutcome.reason)}`;
      }
    } finally {
      if (!disposed && ticket === loadTicket) loading = false;
    }
  }

  $effect(() => {
    const id = task.id;
    untrack(() => {
      preview = null;
      previewIdempotencyKey = null;
      pushConfirmed = false;
      actionError = "";
      statusNote = "";
      outboxLoadError = "";
      void loadSyncData(id);
    });
  });

  function toggleField(field: SyncField, checked: boolean) {
    selectedFields = checked
      ? [...new Set([...selectedFields, field])]
      : selectedFields.filter((item) => item !== field);
  }

  function formatProposalValue(field: SyncField, remote: IssueSyncLink["pending_proposal"]): string {
    if (!remote) return "";
    const snap = remote.remote;
    if (field === "title") return snap.title;
    if (field === "state") return snap.state;
    if (field === "labels") return snap.labels.length ? snap.labels.join(", ") : "(no labels)";
    const body = snap.body.trim();
    if (!body) return "(empty body)";
    return body.length > 160 ? `${body.slice(0, 160)}…` : body;
  }

  async function toggleOutboundOptIn(nextValue: boolean) {
    if (!link || busy) return;
    togglingOptIn = true;
    actionError = "";
    statusNote = "";
    try {
      const updated = await linkGitHubIssue({
        id: link.id,
        expected_revision: link.revision,
        task_id: link.task_id,
        repo_slug: link.repo_slug,
        issue_number: link.issue_number,
        issue_url: link.issue_url ?? undefined,
        outbound_opt_in: nextValue,
        last_seen: link.last_seen ?? undefined,
      });
      if (disposed) return;
      link = updated;
      if (!nextValue) {
        preview = null;
        previewIdempotencyKey = null;
        pushConfirmed = false;
      }
      statusNote = nextValue
        ? "Outbound GitHub writes enabled for this linked issue."
        : activeOutbox.length > 0
          ? "Outbound GitHub writes disabled for new pushes. Cancel any queued entries below separately."
          : "Outbound GitHub writes disabled for this linked issue.";
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) togglingOptIn = false;
    }
  }

  async function pollNow() {
    if (!link || busy) return;
    if (!repoPath.trim()) {
      actionError = "Open or link a local checkout for this repository before polling GitHub.";
      return;
    }
    polling = true;
    actionError = "";
    statusNote = "";
    try {
      const updated = await pollGitHubIssue({
        id: link.id,
        repo_path: repoPath,
      });
      if (disposed) return;
      link = updated;
      syncSelectedFields(updated);
      statusNote = updated.pending_proposal
        ? `Remote updates found (${updated.pending_proposal.changed_fields.length} field${updated.pending_proposal.changed_fields.length === 1 ? "" : "s"} changed).`
        : "Up to date with GitHub.";
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) polling = false;
    }
  }

  async function acceptSelected() {
    if (!link?.pending_proposal || busy || selectedFields.length === 0) return;
    if (dirty) {
      actionError = "Save or discard your local task edits before applying an inbound GitHub proposal.";
      return;
    }
    accepting = true;
    onAcceptingChange?.(true);
    actionError = "";
    statusNote = "";
    try {
      const updatedLink = await acceptGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
        expected_task_revision: task.revision,
        fields: selectedFields,
      });
      if (disposed) return;
      link = updatedLink;
      syncSelectedFields(updatedLink);
      const latestTask = await getTask(task.id);
      if (disposed) return;
      onTaskUpdated(latestTask);
      statusNote = "Applied selected GitHub updates to this task.";
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) accepting = false;
      onAcceptingChange?.(false);
    }
  }

  async function dismissProposal() {
    if (!link?.pending_proposal || busy) return;
    dismissing = true;
    actionError = "";
    statusNote = "";
    try {
      const updatedLink = await dismissGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      if (disposed) return;
      link = updatedLink;
      selectedFields = [];
      statusNote = "Dismissed inbound GitHub proposal.";
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) dismissing = false;
    }
  }

  async function previewPush() {
    if (!link || !link.outbound_opt_in || busy) return;
    if (dirty) {
      actionError = "Save your task changes before previewing a push to GitHub.";
      return;
    }
    previewing = true;
    actionError = "";
    statusNote = "";
    pushConfirmed = false;
    try {
      const result = await previewOutboxWrite({
        task_id: task.id,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
      if (disposed) return;
      preview = result;
      previewIdempotencyKey = buildOutboxIdempotencyKey(task.id, result.op, result.payload_digest);
      pushConfirmed = false;
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) previewing = false;
    }
  }

  async function confirmAndDeliver() {
    if (!link || !preview || !canDeliverPreview) return;
    delivering = true;
    actionError = "";
    statusNote = "";
    try {
      const idempotencyKey = previewIdempotencyKey ?? buildOutboxIdempotencyKey(task.id, preview.op, preview.payload_digest);
      const enqueued = await enqueueOutboxWrite({
        task_id: task.id,
        op: preview.op,
        repo_slug: preview.repo_slug,
        fields: preview.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: preview.payload_digest,
        idempotency_key: idempotencyKey,
      });
      if (disposed) return;
      // Once durable enqueue commits, clear the confirmation preview so a
      // delivery failure surfaces the existing outbox entry instead of
      // allowing a duplicate enqueue with a fresh key.
      preview = null;
      previewIdempotencyKey = null;
      pushConfirmed = false;
      const delivered = await deliverOutboxEntry({
        id: enqueued.id,
        repo_path: repoPath,
      });
      if (disposed) return;
      await loadSyncData(task.id);
      if (disposed) return;
      if (delivered.state === "delivered") {
        statusNote = `Delivered update to GitHub #${link.issue_number}.`;
      } else if (delivered.state === "conflict") {
        actionError = "Push halted: GitHub issue changed since last sync. Review the conflict below.";
      } else if (delivered.state === "outcome_unknown") {
        actionError = "Delivery outcome is unknown. Use Retry delivery to reconcile with GitHub.";
      } else if (delivered.state === "failed") {
        actionError = delivered.last_error ?? "Outbound delivery failed.";
      }
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) {
        actionError = explainError(cause);
        await loadSyncData(task.id);
        onSyncChanged?.();
      }
    } finally {
      if (!disposed) delivering = false;
    }
  }

  async function retryOutboxEntry(entry: OutboxEntry) {
    if (busy) return;
    if (!repoPath.trim()) {
      actionError = "Open or link a local checkout for this repository before retrying delivery.";
      return;
    }
    retryingId = entry.id;
    actionError = "";
    statusNote = "";
    try {
      const updated = await deliverOutboxEntry({
        id: entry.id,
        repo_path: repoPath,
      });
      if (disposed) return;
      await loadSyncData(task.id);
      if (disposed) return;
      if (updated.state === "delivered") {
        statusNote = `Reconciled and delivered update to GitHub${updated.issue_number ? ` #${updated.issue_number}` : ""}.`;
      } else if (updated.state === "conflict") {
        actionError = "Delivery halted due to a three-way conflict with GitHub.";
      } else if (updated.state === "outcome_unknown") {
        actionError = "Delivery outcome is still unknown. Try again once GitHub is reachable.";
      } else if (updated.state === "failed") {
        actionError = updated.last_error ?? "Retry failed.";
      }
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) retryingId = null;
    }
  }

  async function cancelEntry(entry: OutboxEntry) {
    if (busy) return;
    cancellingId = entry.id;
    actionError = "";
    statusNote = "";
    try {
      await cancelOutboxEntry({
        id: entry.id,
        expected_revision: entry.revision,
        reason: "Cancelled by user",
      });
      if (disposed) return;
      await loadSyncData(task.id);
      if (disposed) return;
      statusNote = "Cancelled outbox entry.";
      onSyncChanged?.();
    } catch (cause) {
      if (!disposed) actionError = explainError(cause);
    } finally {
      if (!disposed) cancellingId = null;
    }
  }
</script>

{#if link || activeOutbox.length > 0 || loadError || outboxLoadError}
  <section class="gh-sync" data-testid="task-github-sync" data-ephemeral>
    <div class="gh-sync-head">
      <h3 class="gh-sync-title">
        <RefreshCw size={13} class="text-accent" aria-hidden="true" />
        <span>GitHub sync</span>
      </h3>
      {#if link}
        <span class="gp-chip" data-kind="label" data-tone={link.pending_proposal ? "warn" : "ok"} data-testid="task-sync-state">
          #{link.issue_number} {link.pending_proposal ? "Update pending" : "Synced"}
        </span>
      {/if}
    </div>

    {#if loadError}
      <div class="gp-notice" data-tone="danger" role="alert">{loadError}</div>
    {/if}
    {#if outboxLoadError}
      <div class="gp-notice" data-tone="warn" role="status" data-testid="task-sync-outbox-error">
        <span>{outboxLoadError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={busy} onclick={() => void loadSyncData(task.id)}>
          Refresh
        </button>
      </div>
    {/if}

    {#if link}
      <div class="gh-link-bar">
        <div class="gh-link-meta">
          {#if link.issue_url}
            <button
              type="button"
              class="gp-btn font-mono min-w-0"
              data-variant="ghost"
              data-size="inline"
              data-testid="task-sync-issue-link"
              onclick={() => void openExternal(link!.issue_url!)}
              title={`Open ${link.repo_slug} #${link.issue_number} on GitHub`}
            >
              <span class="truncate">{link.repo_slug} #{link.issue_number}</span>
              <ExternalLink size={11} aria-hidden="true" />
            </button>
          {:else}
            <span class="gh-issue-ref" data-testid="task-sync-issue-link">{link.repo_slug} #{link.issue_number}</span>
          {/if}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            data-testid="task-sync-poll-btn"
            disabled={busy || !repoPath.trim()}
            title={repoPath.trim() ? "Poll GitHub for issue updates" : "Local repository checkout required to poll GitHub"}
            onclick={() => void pollNow()}
          >
            {#if polling}
              <LoaderCircle size={12} class="animate-spin" />
              <span>Polling…</span>
            {:else}
              <RefreshCw size={12} />
              <span>Poll now</span>
            {/if}
          </button>
        </div>

        <div class="gh-optin" data-testid="task-sync-outbound-optin" data-ephemeral>
          <Toggle
            label="Opt in to outbound writes"
            checked={link.outbound_opt_in}
            disabled={busy}
            onchange={(next) => void toggleOutboundOptIn(next)}
          />
        </div>
      </div>

      {#if link.pending_proposal}
        {@const proposal = link.pending_proposal}
        <div class="gh-card" data-testid="task-sync-proposal">
          <div class="gh-card-head gh-card-head-warn">
            <span class="gh-card-title">
              <ArrowDownLeft size={13} aria-hidden="true" />
              <span>Inbound proposal</span>
            </span>
            <span class="gh-card-meta">
              {proposal.changed_fields.length} field{proposal.changed_fields.length === 1 ? "" : "s"} changed
            </span>
          </div>
          <div class="gh-card-body">
            {#each proposal.changed_fields as field (field)}
              {@const isLocked = proposal.locked_skipped.includes(field)}
              {@const isApplicable = proposal.applicable_fields.includes(field)}
              {@const isConflicting = proposal.conflicting_fields.includes(field)}
              {#if isLocked}
                <div class="gh-locked-row" data-testid="task-sync-locked-{field}">
                  <Lock size={12} aria-hidden="true" />
                  <span>{describeSyncField(field)} locked locally</span>
                </div>
              {:else if isApplicable}
                <div class="gh-field-choice" data-testid="task-sync-field-{field}" data-ephemeral>
                  <Checkbox
                    ariaLabel={`Accept ${describeSyncField(field)}`}
                    testId={`task-sync-field-check-${field}`}
                    checked={selectedFields.includes(field)}
                    disabled={busy}
                    onchange={(next) => toggleField(field, next)}
                  />
                  <span class="gh-field-copy">
                    <span class="gh-field-name">
                      {describeSyncField(field)}
                      {#if isConflicting}
                        <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="task-sync-conflict-{field}">Conflict</span>
                      {/if}
                    </span>
                    <span class="gh-field-value">{formatProposalValue(field, proposal)}</span>
                  </span>
                </div>
              {:else}
                <div class="gh-locked-row" data-testid="task-sync-field-{field}">
                  <AlertTriangle size={12} aria-hidden="true" />
                  <span>{describeSyncField(field)} changed ({formatProposalValue(field, proposal)})</span>
                </div>
              {/if}
            {/each}

            <div class="gh-actions">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                data-testid="task-sync-accept-btn"
                disabled={busy || dirty || selectedFields.length === 0}
                title={dirty ? "Save or discard unsaved task edits first" : "Apply selected fields from GitHub"}
                onclick={() => void acceptSelected()}
              >
                {#if accepting}<LoaderCircle size={12} class="animate-spin" />{/if}
                <span>Accept selected</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-sync-dismiss-btn"
                disabled={busy}
                onclick={() => void dismissProposal()}
              >
                {#if dismissing}<LoaderCircle size={12} class="animate-spin" />{/if}
                <span>Dismiss</span>
              </button>
            </div>
          </div>
        </div>
      {/if}

      <div class="gh-outbound-bar">
        {#if link.outbound_opt_in}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="task-sync-preview-push-btn"
            disabled={busy || dirty}
            title={dirty ? "Save your task changes before previewing push" : "Preview exact fields that will be pushed to GitHub"}
            onclick={() => void previewPush()}
          >
            {#if previewing}
              <LoaderCircle size={12} class="animate-spin" />
              <span>Previewing…</span>
            {:else}
              <ArrowUpRight size={12} />
              <span>Preview push</span>
            {/if}
          </button>
          {#if dirty}
            <span class="gh-hint">Save task edits before pushing.</span>
          {/if}
        {:else}
          <span class="gh-hint">Enable outbound writes above to push local task edits back to GitHub.</span>
        {/if}
      </div>

      {#if preview}
        <div class="gh-card" data-testid="task-sync-outbound-preview">
          <div class="gh-card-head">
            <span class="gh-card-title">
              <ArrowUpRight size={13} class="text-accent" aria-hidden="true" />
              <span>Outbound push preview</span>
            </span>
            {#if link.last_seen && link.last_seen.state !== preview.payload.state}
              <span class="gh-card-meta text-ok">{link.last_seen.state} → {preview.payload.state}</span>
            {:else}
              <span class="gh-card-meta">{preview.payload.state}</span>
            {/if}
          </div>
          <div class="gh-card-body">
            <div class="gh-diff-box" data-testid="task-sync-preview-diff">
              {#if preview.payload.fields.includes("title")}
                {#if link.last_seen && link.last_seen.title !== preview.payload.title}
                  <div class="gh-diff-del">- {link.last_seen.title}</div>
                {/if}
                <div class="gh-diff-add">+ Title: {preview.payload.title}</div>
              {/if}
              {#if preview.payload.fields.includes("body")}
                <div class="gh-diff-add">
                  <span>+ Body:</span>
                  <pre class="gh-diff-body" data-testid="task-sync-preview-body">{preview.payload.body.trim() ? preview.payload.body : "(empty)"}</pre>
                </div>
              {/if}
              {#if preview.payload.fields.includes("labels")}
                <div class="gh-diff-add">
                  + Labels: {preview.payload.labels.length ? preview.payload.labels.join(", ") : "(none)"}
                </div>
              {/if}
              {#if preview.payload.fields.includes("state")}
                <div class="gh-diff-add">+ State: {preview.payload.state}</div>
              {/if}
              <div class="gh-digest">Digest: <code>{preview.payload_digest.slice(0, 16)}</code></div>
            </div>

            {#if previewConflicts.length > 0}
              <div class="gp-notice" data-tone="warn" role="status" data-testid="task-sync-preview-conflicts">
                <AlertTriangle size={13} class="shrink-0" aria-hidden="true" />
                <div class="min-w-0 flex-1">
                  <strong>Potential conflicts detected:</strong>
                  <ul class="gh-conflict-list">
                    {#each previewConflicts as item (item)}
                      <li>{item}</li>
                    {/each}
                  </ul>
                </div>
              </div>
            {/if}

            <div class="gh-confirm-check" data-ephemeral>
              <Checkbox
                label={`Confirm push to GitHub #${link.issue_number}`}
                testId="task-sync-confirm-push"
                checked={pushConfirmed}
                disabled={busy || !preview.can_enqueue}
                onchange={(next) => { pushConfirmed = next; }}
              />
            </div>

            <div class="gh-actions">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                data-testid="task-sync-deliver-btn"
                disabled={!canDeliverPreview}
                onclick={() => void confirmAndDeliver()}
              >
                {#if delivering}
                  <LoaderCircle size={12} class="animate-spin" />
                  <span>Delivering…</span>
                {:else}
                  <span>Confirm and deliver</span>
                {/if}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-sync-cancel-preview-btn"
                disabled={delivering}
                onclick={() => { preview = null; previewIdempotencyKey = null; pushConfirmed = false; }}
              >
                Cancel
              </button>
            </div>
          </div>
        </div>
      {/if}
    {/if}

    {#if activeOutbox.length > 0}
      <div class="gh-outbox-list" data-testid="task-sync-outbox">
        {#each activeOutbox as entry (entry.id)}
          <div class="gh-card" data-testid="task-sync-outbox-entry" data-outbox-state={entry.state}>
            <div class="gh-card-head" class:gh-card-head-danger={entry.state === "conflict" || entry.state === "failed"} class:gh-card-head-warn={entry.state === "outcome_unknown"}>
              <span class="gh-card-title">
                <AlertTriangle size={13} aria-hidden="true" />
                <span>
                  {#if entry.state === "outcome_unknown"}
                    Interrupted delivery (outcome unknown)
                  {:else if entry.state === "conflict"}
                    Outbound three-way conflict
                  {:else if entry.state === "failed"}
                    Outbound delivery failed
                  {:else if entry.state === "delivering"}
                    Delivering to GitHub…
                  {:else}
                    Queued outbound write
                  {/if}
                </span>
              </span>
              <span class="gh-card-meta">{entry.attempts}/{entry.max_attempts} runs</span>
            </div>
            <div class="gh-card-body">
              {#if entry.last_error}
                <p class="gh-entry-note">{entry.last_error}</p>
              {/if}
              {#if entry.conflict}
                <div class="gh-conflict-snapshot" data-testid="task-sync-outbox-conflict">
                  <div><strong>Conflicting fields:</strong> {entry.conflict.fields.join(", ")}</div>
                  <div><strong>Remote title:</strong> {entry.conflict.remote.title}</div>
                  <div><strong>Remote state:</strong> {entry.conflict.remote.state}</div>
                </div>
              {/if}
              {#if entry.state === "outcome_unknown"}
                <p class="gh-entry-note">
                  Reconcile with GitHub first. Cancelling only clears local tracking and does not undo updates already applied on GitHub.
                </p>
              {:else if entry.state === "pending" && link && !link.outbound_opt_in}
                <p class="gh-entry-note">
                  Outbound writes are disabled for new pushes. Cancel this queued entry or re-enable outbound writes to deliver it.
                </p>
              {/if}
              <div class="gh-actions">
                {#if entry.state === "outcome_unknown" || (entry.state === "pending" && (!link || link.outbound_opt_in))}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="task-sync-outbox-retry"
                    disabled={busy || !repoPath.trim()}
                    onclick={() => void retryOutboxEntry(entry)}
                  >
                    {#if retryingId === entry.id}
                      <LoaderCircle size={12} class="animate-spin" />
                      <span>Reconciling…</span>
                    {:else}
                      <RotateCcw size={12} />
                      <span>Retry delivery</span>
                    {/if}
                  </button>
                {/if}
                {#if entry.state !== "delivering"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="task-sync-outbox-cancel"
                    disabled={busy}
                    title={entry.state === "outcome_unknown" ? "Clears local tracking only; does not undo changes already applied on GitHub" : "Cancel this queued outbox entry"}
                    onclick={() => void cancelEntry(entry)}
                  >
                    {#if cancellingId === entry.id}
                      <LoaderCircle size={12} class="animate-spin" />
                    {:else}
                      <X size={12} />
                    {/if}
                    <span>{entry.state === "outcome_unknown" ? "Cancel entry (local only)" : "Cancel entry"}</span>
                  </button>
                {/if}
              </div>
            </div>
          </div>
        {/each}
      </div>
    {/if}

    {#if actionError}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="task-sync-error">{actionError}</div>
    {/if}
    {#if statusNote}
      <p class="gh-status-note" role="status" data-testid="task-sync-status">{statusNote}</p>
    {/if}
  </section>
{/if}

<style>
  .gh-sync {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 12px;
    border-top: 1px solid rgb(var(--c-border) / 0.65);
  }
  .gh-sync-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .gh-sync-title {
    margin: 0;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--text-meta);
    font-weight: 600;
    color: rgb(var(--c-text));
  }
  .gh-link-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-bg) / 0.55);
    border: 1px solid var(--gp-edge-soft);
  }
  .gh-link-meta {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex: 1;
  }
  .gh-issue-ref {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-meta);
    color: rgb(var(--c-text));
  }
  .gh-optin {
    flex: 0 0 auto;
  }
  .gh-card {
    border-radius: var(--gp-r-md);
    border: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-bg) / 0.45);
    overflow: hidden;
  }
  .gh-card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface-hover) / 0.35);
    font-size: var(--text-meta);
    font-weight: 500;
  }
  .gh-card-head-warn {
    background: rgb(var(--c-warn) / 0.14);
    color: rgb(var(--c-warn));
  }
  .gh-card-head-danger {
    background: rgb(var(--c-danger) / 0.14);
    color: rgb(var(--c-danger));
  }
  .gh-card-title {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .gh-card-meta {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
  }
  .gh-card-body {
    padding: 10px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .gh-field-choice {
    display: flex;
    flex-direction: row;
    align-items: flex-start;
    gap: 8px;
    margin: 0;
  }
  .gh-field-copy {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    flex: 1;
  }
  .gh-field-name {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--text-meta);
    font-weight: 500;
    color: rgb(var(--c-text));
  }
  .gh-field-value {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
    overflow-wrap: anywhere;
  }
  .gh-locked-row {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.5);
    border: 1px solid var(--gp-edge-soft);
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .gh-outbound-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .gh-hint {
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .gh-diff-box {
    padding: 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.75);
    border: 1px solid var(--gp-edge-soft);
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
    display: flex;
    flex-direction: column;
    gap: 3px;
    overflow-wrap: anywhere;
  }
  .gh-diff-del {
    color: rgb(var(--c-danger));
  }
  .gh-diff-add {
    color: rgb(var(--c-ok));
  }
  .gh-diff-body {
    margin: 2px 0 0;
    padding: 4px 6px;
    max-height: 180px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    font-family: inherit;
    font-size: inherit;
  }
  .gh-digest {
    margin-top: 4px;
    color: rgb(var(--c-text-muted));
  }
  .gh-conflict-list {
    margin: 4px 0 0;
    padding-left: 16px;
  }
  .gh-confirm-check {
    display: flex;
    align-items: center;
  }
  .gh-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .gh-outbox-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .gh-entry-note {
    margin: 0;
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
    overflow-wrap: anywhere;
  }
  .gh-conflict-snapshot {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge-soft);
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
  }
  .gh-status-note {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
</style>
