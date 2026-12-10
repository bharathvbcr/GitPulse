<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    Check,
    ChevronDown,
    ChevronRight,
    ExternalLink,
    LoaderCircle,
    Lock,
    RefreshCw,
    Upload,
  } from "@lucide/svelte";
  import { openExternal } from "../desktop/openExternal";
  import { explainError, getTask, WorkbenchError, type Task } from "../workbench/client";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    getGitHubIssueSync,
    linkGitHubIssue,
    listOutboxEntries,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxPreview,
    type SyncField,
  } from "../workbench/githubSync";
  import {
    buildOutboxIdempotencyKey,
    formatLockedSkipped,
    formatRelativeSyncTime,
    formatSyncValue,
    parseOutboxConflicts,
    syncFieldLabel,
  } from "../workbench/githubSyncUi";
  import { bounded } from "../workbench/taskActions";

  let {
    task,
    repoPath = "",
    dirty = false,
    disabled = false,
    onTaskUpdated,
    onSyncChanged,
  }: {
    task: Task;
    repoPath?: string;
    dirty?: boolean;
    disabled?: boolean;
    onTaskUpdated: (task: Task) => void;
    onSyncChanged?: () => void;
  } = $props();

  let link = $state<IssueSyncLink | null>(null);
  let outbox = $state<OutboxEntry[]>([]);
  let loading = $state(false);
  let loadError = $state("");
  let actionError = $state("");
  let notice = $state("");
  let expanded = $state(true);

  let polling = $state(false);
  let acting = $state(false);
  let previewing = $state(false);
  let preview = $state<OutboxPreview | null>(null);

  let loadToken = 0;

  const busy = $derived(disabled || loading || polling || acting || previewing);
  const proposal = $derived(link?.pending_proposal ?? null);
  const lockedNotice = $derived(proposal ? formatLockedSkipped(proposal.locked_skipped) : "");
  const previewConflicts = $derived(preview ? parseOutboxConflicts(preview.conflicts) : []);
  const activeOutbox = $derived(
    outbox.filter((entry) =>
      entry.state === "conflict" ||
      entry.state === "outcome_unknown" ||
      entry.state === "failed" ||
      entry.state === "pending" ||
      entry.state === "delivering",
    ),
  );
  const lastDelivered = $derived(
    outbox.find((entry) => entry.state === "delivered") ?? null,
  );
  const checkedAt = $derived(
    proposal?.observed_at ?? link?.updated_at ?? null,
  );
  const checkedLabel = $derived(formatRelativeSyncTime(checkedAt));

  async function loadSyncState(taskId: string) {
    const token = ++loadToken;
    loading = true;
    loadError = "";
    try {
      const found = await bounded(getGitHubIssueSync({ task_id: taskId }));
      if (token !== loadToken) return;
      link = found;
      const entries = await bounded(listOutboxEntries({ task_id: taskId, limit: 20 }));
      if (token !== loadToken) return;
      outbox = entries.items;
    } catch (cause) {
      if (token !== loadToken) return;
      if (cause instanceof WorkbenchError && cause.code === "not_found") {
        link = null;
        outbox = [];
        loadError = "";
      } else {
        loadError = explainError(cause);
      }
    } finally {
      if (token === loadToken) loading = false;
    }
  }

  $effect(() => {
    const taskId = task.id;
    untrack(() => {
      preview = null;
      actionError = "";
      notice = "";
      void loadSyncState(taskId);
    });
  });

  // Invalidate any stale outbound preview whenever the task revision changes.
  $effect(() => {
    task.revision;
    untrack(() => {
      preview = null;
    });
  });

  async function refreshOutbox() {
    if (!link) return;
    try {
      const entries = await bounded(listOutboxEntries({ task_id: task.id, limit: 20 }));
      outbox = entries.items;
    } catch {
      // Keep the last known outbox list if a follow-up read fails.
    }
  }

  async function checkGitHub() {
    if (!link || busy) return;
    if (!repoPath.trim()) {
      actionError = "Open a checkout of this repository in Waylode to check GitHub.";
      return;
    }
    polling = true;
    actionError = "";
    notice = "";
    preview = null;
    try {
      const updated = await bounded(pollGitHubIssue({ id: link.id, repo_path: repoPath }));
      link = updated;
      await refreshOutbox();
      notice = updated.pending_proposal
        ? `Found ${updated.pending_proposal.changed_fields.length} remote change${updated.pending_proposal.changed_fields.length === 1 ? "" : "s"} on GitHub.`
        : "GitHub issue is up to date.";
      onSyncChanged?.();
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      polling = false;
    }
  }

  async function acceptProposal() {
    if (!link || !proposal || busy || dirty) return;
    acting = true;
    actionError = "";
    notice = "";
    preview = null;
    try {
      const updatedLink = await bounded(
        acceptGitHubProposal({
          id: link.id,
          expected_revision: link.revision,
          expected_task_revision: task.revision,
        }),
      );
      link = updatedLink;
      const freshTask = await bounded(getTask(task.id));
      onTaskUpdated(freshTask);
      onSyncChanged?.();
      notice = "Applied remote GitHub changes to this task.";
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      acting = false;
    }
  }

  async function dismissProposal() {
    if (!link || !proposal || busy) return;
    acting = true;
    actionError = "";
    notice = "";
    try {
      const updatedLink = await bounded(
        dismissGitHubProposal({
          id: link.id,
          expected_revision: link.revision,
        }),
      );
      link = updatedLink;
      onSyncChanged?.();
      notice = "Dismissed remote GitHub changes.";
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      acting = false;
    }
  }

  async function toggleOutboundOptIn() {
    if (!link || busy) return;
    acting = true;
    actionError = "";
    notice = "";
    preview = null;
    try {
      const nextOptIn = !link.outbound_opt_in;
      const updatedLink = await bounded(
        linkGitHubIssue({
          id: link.id,
          expected_revision: link.revision,
          task_id: link.task_id,
          repo_slug: link.repo_slug,
          issue_number: link.issue_number,
          issue_url: link.issue_url ?? undefined,
          outbound_opt_in: nextOptIn,
        }),
      );
      link = updatedLink;
      onSyncChanged?.();
      notice = nextOptIn
        ? "Outbound push enabled. Preview and confirm before writing to GitHub."
        : "Outbound push disabled for this issue.";
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      acting = false;
    }
  }

  async function loadPushPreview() {
    if (!link || !link.outbound_opt_in || busy || dirty) return;
    previewing = true;
    actionError = "";
    notice = "";
    try {
      preview = await bounded(
        previewOutboxWrite({
          task_id: task.id,
          op: "update_issue",
          repo_slug: link.repo_slug,
        }),
      );
    } catch (cause) {
      actionError = explainError(cause);
      preview = null;
    } finally {
      previewing = false;
    }
  }

  async function confirmAndPush() {
    if (!link || !preview || !preview.can_enqueue || busy || dirty) return;
    if (!repoPath.trim()) {
      actionError = "Open a checkout of this repository in Waylode to push to GitHub.";
      return;
    }
    acting = true;
    actionError = "";
    notice = "";
    try {
      const queued = await bounded(
        enqueueOutboxWrite({
          task_id: task.id,
          op: preview.op,
          repo_slug: preview.repo_slug,
          fields: preview.payload.fields,
          outbound_opt_in: true,
          confirmed: true,
          confirm_payload_digest: preview.payload_digest,
          idempotency_key: buildOutboxIdempotencyKey(task.id, preview.payload_digest),
        }),
      );
      const delivered = await bounded(
        deliverOutboxEntry({
          id: queued.id,
          repo_path: repoPath,
        }),
      );
      preview = null;
      await loadSyncState(task.id);
      onSyncChanged?.();
      if (delivered.state === "delivered") {
        notice = `Pushed changes to GitHub #${link.issue_number}.`;
      } else if (delivered.state === "conflict") {
        actionError = "Remote GitHub issue changed concurrently. Review the conflict below before pushing.";
      } else if (delivered.state === "outcome_unknown") {
        actionError = "GitHub delivery outcome is uncertain. Reconcile below to check whether the update landed.";
      } else if (delivered.state === "failed") {
        actionError = delivered.last_error || "Couldn't deliver changes to GitHub.";
      }
    } catch (cause) {
      actionError = explainError(cause);
      await refreshOutbox();
      onSyncChanged?.();
    } finally {
      acting = false;
    }
  }

  async function reconcileEntry(entry: OutboxEntry) {
    if (busy) return;
    if (!repoPath.trim()) {
      actionError = "Open a checkout of this repository in Waylode to reconcile with GitHub.";
      return;
    }
    acting = true;
    actionError = "";
    notice = "";
    try {
      const updated = await bounded(
        deliverOutboxEntry({
          id: entry.id,
          repo_path: repoPath,
        }),
      );
      await loadSyncState(task.id);
      onSyncChanged?.();
      if (updated.state === "delivered") {
        notice = `Reconciled and synced GitHub #${link?.issue_number ?? entry.issue_number ?? ""}.`;
      } else if (updated.state === "conflict") {
        actionError = "Remote GitHub issue changed concurrently. Review the conflict below.";
      } else if (updated.state === "outcome_unknown") {
        actionError = "Delivery outcome is still uncertain. Try reconciling again once the connection recovers.";
      } else if (updated.state === "failed") {
        actionError = updated.last_error || "Push failed.";
      }
    } catch (cause) {
      actionError = explainError(cause);
      await refreshOutbox();
      onSyncChanged?.();
    } finally {
      acting = false;
    }
  }

  async function cancelEntry(entry: OutboxEntry) {
    if (busy) return;
    acting = true;
    actionError = "";
    notice = "";
    try {
      await bounded(
        cancelOutboxEntry({
          id: entry.id,
          expected_revision: entry.revision,
          reason: "Cancelled by user in task editor",
        }),
      );
      await refreshOutbox();
      onSyncChanged?.();
      notice = "Cancelled queued GitHub push.";
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      acting = false;
    }
  }

  function labelDiff(currentLabels: readonly string[], remoteLabels: readonly string[]) {
    const currentSet = new Set(currentLabels);
    const remoteSet = new Set(remoteLabels);
    const kept = remoteLabels.filter((l) => currentSet.has(l));
    const added = remoteLabels.filter((l) => !currentSet.has(l));
    const removed = currentLabels.filter((l) => !remoteSet.has(l));
    return { kept, added, removed };
  }

  function localFieldValue(field: SyncField): string {
    switch (field) {
      case "title":
        return task.title;
      case "body":
        return formatSyncValue(task.description, 140);
      case "state":
        return task.status === "done" ? "closed" : "open";
      case "labels":
        return formatSyncValue(task.labels, 140);
    }
  }

  function remoteFieldValue(field: SyncField, remote: { title: string; body: string; state: string; labels: string[] }): string {
    switch (field) {
      case "title":
        return remote.title;
      case "body":
        return formatSyncValue(remote.body, 140);
      case "state":
        return remote.state;
      case "labels":
        return formatSyncValue(remote.labels, 140);
    }
  }
</script>

{#if link || loadError}
  <section
    class="sync-card"
    data-ephemeral
    data-testid="task-github-sync"
    aria-label="GitHub Sync"
  >
    {#if link}
      <div class="sync-head">
        <button
          type="button"
          class="sync-disclosure"
          data-testid="github-sync-toggle"
          aria-expanded={expanded}
          onclick={() => { expanded = !expanded; }}
        >
          {#if expanded}
            <ChevronDown size={13} aria-hidden="true" />
          {:else}
            <ChevronRight size={13} aria-hidden="true" />
          {/if}
          <span class="sync-title">GitHub Sync</span>
          <span class="sync-meta">· #{link.issue_number} · {checkedLabel}</span>
        </button>
        <div class="sync-head-actions">
          {#if link.issue_url}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              title={`Open ${link.repo_slug}#${link.issue_number} on GitHub`}
              aria-label={`Open issue #${link.issue_number} on GitHub`}
              onclick={() => void openExternal(link!.issue_url!)}
            >
              <ExternalLink size={12} />
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            data-testid="github-sync-check"
            disabled={busy || !repoPath.trim()}
            title={repoPath.trim() ? `Poll ${link.repo_slug}#${link.issue_number} from GitHub` : "Open a checkout of this repository to check GitHub"}
            onclick={() => void checkGitHub()}
          >
            {#if polling}
              <LoaderCircle size={12} class="animate-spin" />
              <span>Checking…</span>
            {:else}
              <RefreshCw size={12} />
              <span>Check GitHub</span>
            {/if}
          </button>
        </div>
      </div>

      {#if expanded}
        <div class="sync-body">
          {#if proposal}
            {@const labels = labelDiff(task.labels, proposal.remote.labels)}
            <div class="proposal-box" data-testid="github-sync-proposal">
              <div class="proposal-head">
                <span class="dot dot-warn" aria-hidden="true"></span>
                <h4>Remote changes detected on GitHub</h4>
              </div>

              <div class="diff-list">
                {#each proposal.changed_fields as field (field)}
                  <div class="diff-row" data-testid={`github-sync-diff-${field}`}>
                    <span class="diff-label">{syncFieldLabel(field)}</span>
                    {#if field === "labels"}
                      <div class="label-diff">
                        {#each labels.kept as lbl}<span class="gp-chip" data-kind="label" data-tone="neutral">{lbl}</span>{/each}
                        {#each labels.added as lbl}<span class="gp-chip" data-kind="label" data-tone="ok">+ {lbl}</span>{/each}
                        {#each labels.removed as lbl}<span class="gp-chip" data-kind="label" data-tone="danger">− {lbl}</span>{/each}
                        {#if !labels.kept.length && !labels.added.length && !labels.removed.length}
                          <span class="diff-muted">(none)</span>
                        {/if}
                      </div>
                    {:else}
                      <div class="diff-values">
                        <span class="diff-old">{localFieldValue(field)}</span>
                        <span class="diff-new">{remoteFieldValue(field, proposal.remote)}</span>
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>

              {#if lockedNotice}
                <p class="locked-note" data-testid="github-sync-locked-notice">
                  <Lock size={12} aria-hidden="true" />
                  <span>{lockedNotice}</span>
                </p>
              {/if}

              {#if proposal.conflicting_fields.length > 0}
                <p class="conflict-hint" data-testid="github-sync-proposal-conflicts">
                  <AlertTriangle size={12} aria-hidden="true" />
                  <span>Also edited locally: {proposal.conflicting_fields.map(syncFieldLabel).join(", ")}</span>
                </p>
              {/if}

              <div class="proposal-actions">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  data-testid="github-sync-accept"
                  disabled={busy || dirty || proposal.applicable_fields.length === 0}
                  title={dirty ? "Save or discard your local edits before accepting remote changes" : proposal.applicable_fields.length === 0 ? "All changed fields are locked" : "Apply remote GitHub changes to this task"}
                  onclick={() => void acceptProposal()}
                >
                  Accept changes
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="github-sync-dismiss"
                  disabled={busy}
                  onclick={() => void dismissProposal()}
                >
                  Dismiss
                </button>
                {#if dirty}
                  <span class="inline-hint">Save local edits first</span>
                {/if}
              </div>
            </div>
          {/if}

          {#each activeOutbox as entry (entry.id)}
            <div
              class="outbox-box"
              data-state={entry.state}
              data-testid={`github-sync-outbox-${entry.state}`}
            >
              <div class="outbox-head">
                <span
                  class="dot"
                  class:dot-danger={entry.state === "conflict" || entry.state === "failed" || entry.state === "outcome_unknown"}
                  class:dot-accent={entry.state === "pending" || entry.state === "delivering"}
                  aria-hidden="true"
                ></span>
                <h4>
                  {#if entry.state === "conflict"}
                    Outbound push conflict
                  {:else if entry.state === "outcome_unknown"}
                    Push delivery outcome uncertain
                  {:else if entry.state === "failed"}
                    Outbound push failed
                  {:else if entry.state === "delivering"}
                    Pushing to GitHub…
                  {:else}
                    Outbound push queued
                  {/if}
                </h4>
              </div>

              {#if entry.last_error}
                <p class="outbox-detail">{entry.last_error}</p>
              {/if}

              {#if entry.state === "conflict" && entry.conflict}
                {@const rows = parseOutboxConflicts(entry.conflict.details)}
                <div class="diff-list">
                  {#if rows.length > 0}
                    {#each rows as row (row.field)}
                      <div class="diff-row">
                        <span class="diff-label">{syncFieldLabel(row.field)}</span>
                        <div class="diff-values">
                          <span class="diff-muted">Local: {formatSyncValue(row.local, 120)}</span>
                          <span class="diff-warn">Remote: {formatSyncValue(row.remote, 120)}</span>
                        </div>
                      </div>
                    {/each}
                  {:else}
                    {#each entry.conflict.fields as field (field)}
                      <div class="diff-row">
                        <span class="diff-label">{syncFieldLabel(field)}</span>
                        <div class="diff-values">
                          <span class="diff-muted">Local: {localFieldValue(field)}</span>
                          <span class="diff-warn">Remote: {remoteFieldValue(field, entry.conflict.remote)}</span>
                        </div>
                      </div>
                    {/each}
                  {/if}
                </div>
              {/if}

              <div class="proposal-actions">
                {#if entry.state === "outcome_unknown" || entry.state === "pending"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="github-sync-reconcile"
                    disabled={busy || !repoPath.trim()}
                    onclick={() => void reconcileEntry(entry)}
                  >
                    {entry.state === "outcome_unknown" ? "Reconcile & try again" : "Deliver now"}
                  </button>
                {/if}
                {#if entry.state === "conflict"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy || !repoPath.trim()}
                    onclick={() => void checkGitHub()}
                  >
                    <RefreshCw size={12} /> Check GitHub
                  </button>
                {/if}
                {#if entry.state !== "delivering"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="github-sync-cancel-outbox"
                    disabled={busy}
                    onclick={() => void cancelEntry(entry)}
                  >
                    Cancel push
                  </button>
                {/if}
              </div>
            </div>
          {/each}

          <div class="outbound-section">
            <div class="outbound-row">
              <span class="outbound-label" id="github-push-optin-{task.id}">Allow push to GitHub</span>
              <button
                type="button"
                role="switch"
                aria-checked={link.outbound_opt_in}
                aria-labelledby="github-push-optin-{task.id}"
                class="sync-switch"
                class:is-on={link.outbound_opt_in}
                data-testid="github-sync-optin-toggle"
                disabled={busy}
                onclick={() => void toggleOutboundOptIn()}
              >
                <span class="sync-switch-knob" aria-hidden="true"></span>
              </button>
            </div>

            <div class="outbound-footer">
              <p class="outbound-copy">
                {#if dirty}
                  Save local task edits before previewing a push to GitHub.
                {:else}
                  Changes require explicit confirmation before writing to GitHub
                {/if}
              </p>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-testid="github-sync-preview-btn"
                disabled={busy || !link.outbound_opt_in || dirty}
                title={!link.outbound_opt_in ? "Enable Allow push to GitHub first" : dirty ? "Save task changes first" : "Preview the exact payload before pushing"}
                onclick={() => void loadPushPreview()}
              >
                {#if previewing}
                  <LoaderCircle size={12} class="animate-spin" />
                  <span>Previewing…</span>
                {:else}
                  <Upload size={12} />
                  <span>Preview push to GitHub</span>
                {/if}
              </button>
            </div>

            {#if preview}
              <div class="preview-box" data-testid="github-sync-preview">
                <div class="proposal-head">
                  <Upload size={12} aria-hidden="true" />
                  <h4>Confirm push to {preview.repo_slug}#{preview.issue_number ?? link.issue_number}</h4>
                </div>
                <div class="diff-list">
                  <div class="diff-row">
                    <span class="diff-label">Title</span>
                    <span class="diff-plain">{formatSyncValue(preview.payload.title, 180)}</span>
                  </div>
                  <div class="diff-row">
                    <span class="diff-label">Status</span>
                    <span class="diff-plain">{preview.payload.state}</span>
                  </div>
                  <div class="diff-row">
                    <span class="diff-label">Description</span>
                    <span class="diff-plain">{formatSyncValue(preview.payload.body, 180)}</span>
                  </div>
                  <div class="diff-row">
                    <span class="diff-label">Labels</span>
                    <span class="diff-plain">{formatSyncValue(preview.payload.labels, 160)}</span>
                  </div>
                </div>

                {#if previewConflicts.length > 0}
                  <div class="preview-conflicts" data-testid="github-sync-preview-conflicts">
                    <p class="conflict-hint">
                      <AlertTriangle size={12} aria-hidden="true" />
                      <span>Three-way conflict detected. Resolve or check GitHub before pushing:</span>
                    </p>
                    {#each previewConflicts as row (row.field)}
                      <div class="diff-row">
                        <span class="diff-label">{syncFieldLabel(row.field)}</span>
                        <div class="diff-values">
                          <span class="diff-muted">Local: {formatSyncValue(row.local, 100)}</span>
                          <span class="diff-warn">Remote: {formatSyncValue(row.remote, 100)}</span>
                        </div>
                      </div>
                    {/each}
                  </div>
                {/if}

                <div class="proposal-actions">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="github-sync-confirm-push"
                    disabled={busy || !preview.can_enqueue || !repoPath.trim()}
                    onclick={() => void confirmAndPush()}
                  >
                    {acting ? "Pushing…" : "Confirm & push to GitHub"}
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => { preview = null; }}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            {/if}

            {#if !activeOutbox.length && lastDelivered && !proposal}
              <p class="delivered-note" data-testid="github-sync-delivered">
                <Check size={12} aria-hidden="true" />
                <span>Last push delivered to GitHub #{link.issue_number}</span>
              </p>
            {/if}
          </div>

          {#if notice}
            <p class="sync-notice" role="status" data-testid="github-sync-notice">{notice}</p>
          {/if}
          {#if actionError}
            <p class="sync-error" role="alert" data-testid="github-sync-error">{actionError}</p>
          {/if}
        </div>
      {/if}
    {:else if loadError}
      <div class="sync-body">
        <p class="sync-error" role="alert">Couldn't load GitHub sync state: {loadError}</p>
      </div>
    {/if}
  </section>
{/if}

<style>
  .sync-card {
    border: 1px solid rgb(var(--c-border) / 0.65);
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-surface-alt) / 0.55);
    overflow: hidden;
  }
  .sync-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 12px;
    border-bottom: 1px solid rgb(var(--c-border) / 0.35);
  }
  .sync-disclosure {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    background: transparent;
    border: 0;
    padding: 0;
    color: inherit;
    cursor: pointer;
    text-align: left;
  }
  .sync-title {
    font-size: var(--text-xs);
    font-weight: 600;
    color: rgb(var(--c-text));
  }
  .sync-meta {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .sync-head-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .sync-body {
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .proposal-box {
    border: 1px solid rgb(var(--c-warn) / 0.35);
    background: rgb(var(--c-warn) / 0.06);
    border-radius: var(--gp-r-md);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .outbox-box {
    border: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-bg) / 0.45);
    border-radius: var(--gp-r-md);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .outbox-box[data-state="conflict"],
  .outbox-box[data-state="failed"],
  .outbox-box[data-state="outcome_unknown"] {
    border-color: rgb(var(--c-danger) / 0.35);
    background: rgb(var(--c-danger) / 0.06);
  }
  .outbox-box[data-state="pending"],
  .outbox-box[data-state="delivering"] {
    border-color: rgb(var(--c-accent) / 0.35);
    background: rgb(var(--c-accent) / 0.06);
  }
  .proposal-head,
  .outbox-head {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .proposal-head h4,
  .outbox-head h4 {
    margin: 0;
    font-size: var(--text-xs);
    font-weight: 600;
    color: rgb(var(--c-text));
  }
  .proposal-box .proposal-head h4 {
    color: rgb(var(--c-warn));
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: var(--gp-r-full);
    flex-shrink: 0;
  }
  .dot-warn {
    background: rgb(var(--c-warn));
  }
  .dot-danger {
    background: rgb(var(--c-danger));
  }
  .dot-accent {
    background: rgb(var(--c-accent));
  }
  .diff-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .diff-row {
    display: grid;
    grid-template-columns: 64px 1fr;
    gap: 8px;
    align-items: baseline;
    padding: 6px 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.55);
    border: 1px solid rgb(var(--c-border) / 0.35);
    font-size: var(--text-meta);
  }
  .diff-label {
    font-size: var(--text-micro);
    font-weight: 500;
    color: rgb(var(--c-text-muted));
  }
  .diff-values {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .diff-old {
    color: rgb(var(--c-text-muted));
    text-decoration: line-through;
  }
  .diff-new {
    color: rgb(var(--c-ok));
  }
  .diff-muted {
    color: rgb(var(--c-text-muted));
  }
  .diff-warn {
    color: rgb(var(--c-warn));
  }
  .diff-plain {
    color: rgb(var(--c-text));
    overflow-wrap: anywhere;
  }
  .label-diff {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-items: center;
  }
  .locked-note,
  .conflict-hint,
  .delivered-note {
    margin: 0;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .conflict-hint {
    color: rgb(var(--c-warn));
  }
  .delivered-note {
    color: rgb(var(--c-ok));
  }
  .outbox-detail {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
    overflow-wrap: anywhere;
  }
  .proposal-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .inline-hint {
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .outbound-section {
    padding-top: 10px;
    border-top: 1px solid rgb(var(--c-border) / 0.35);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .outbound-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  .outbound-label {
    font-size: var(--text-xs);
    font-weight: 500;
    color: rgb(var(--c-text));
  }
  .sync-switch {
    position: relative;
    display: inline-flex;
    align-items: center;
    width: 34px;
    height: 18px;
    padding: 2px;
    border-radius: var(--gp-r-full);
    border: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-surface-hover) / 0.9);
    cursor: pointer;
    flex-shrink: 0;
  }
  .sync-switch.is-on {
    background: rgb(var(--c-accent));
    border-color: rgb(var(--c-accent));
  }
  .sync-switch-knob {
    width: 12px;
    height: 12px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-text));
    transform: translateX(0);
  }
  .sync-switch.is-on .sync-switch-knob {
    transform: translateX(16px);
    background: rgb(var(--c-on-accent, 255 255 255));
  }
  .outbound-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  .outbound-copy {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
    line-height: 1.35;
  }
  .preview-box {
    border: 1px solid rgb(var(--c-accent) / 0.35);
    background: rgb(var(--c-accent) / 0.05);
    border-radius: var(--gp-r-md);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .preview-conflicts {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .sync-notice {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .sync-error {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-danger));
  }
</style>
