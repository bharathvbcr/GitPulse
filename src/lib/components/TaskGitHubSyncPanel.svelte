<script lang="ts">
  import {
    AlertTriangle,
    Check,
    ExternalLink,
    Link2,
    LoaderCircle,
    RefreshCw,
    Upload,
    X,
  } from "@lucide/svelte";
  import { openExternal } from "../desktop/openExternal";
  import { askConfirm } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { explainError, getTask, type Task } from "../workbench/client";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    linkGitHubIssue,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
  } from "../workbench/githubSync";
  import {
    formatOutboxUpdateConfirmation,
    isAttentionOutboxState,
    isValidRepoSlug,
    outboxIdempotencyKey,
  } from "../workbench/githubSyncHelpers";
  import { linkedIssueNumber } from "../workbench/issueTask";

  let {
    task,
    syncLink = null,
    outboxEntries = [],
    checkoutPath = null,
    repoSlug = null,
    onSyncChanged,
    onTaskReloaded,
  }: {
    task: Task;
    syncLink?: IssueSyncLink | null;
    outboxEntries?: readonly OutboxEntry[];
    checkoutPath?: string | null;
    repoSlug?: string | null;
    onSyncChanged: () => void;
    onTaskReloaded: (task: Task) => void;
  } = $props();

  let busy = $state<string | null>(null);
  let notice = $state<{ text: string; tone: "info" | "danger" } | null>(null);

  const legacyIssueNumber = $derived(syncLink ? null : linkedIssueNumber(task));
  const attentionOutbox = $derived(outboxEntries.filter((entry) => isAttentionOutboxState(entry.state)));
  const visible = $derived(Boolean(syncLink || legacyIssueNumber !== null || attentionOutbox.length > 0));
  const proposal = $derived(syncLink?.pending_proposal ?? null);

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, explainError(cause));
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  async function openIssueUrl(url: string) {
    try {
      await openExternal(url);
    } catch (err) {
      notice = { text: failure("open", "the GitHub issue", err), tone: "danger" };
    }
  }

  async function syncFromGitHub() {
    if (!syncLink || busy) return;
    if (!checkoutPath) {
      notice = { text: "No working checkout is available for this repository. Open it in Waylode first.", tone: "danger" };
      return;
    }
    busy = "poll";
    notice = null;
    try {
      const updated = await pollGitHubIssue({ id: syncLink.id, repo_path: checkoutPath });
      onSyncChanged();
      if (updated.pending_proposal) {
        const count = updated.pending_proposal.changed_fields.length;
        notice = {
          text: `GitHub #${updated.issue_number} changed on ${count} ${count === 1 ? "field" : "fields"}. Review the proposal below.`,
          tone: "info",
        };
      } else {
        notice = { text: `GitHub #${updated.issue_number} is up to date.`, tone: "info" };
      }
    } catch (err) {
      notice = { text: failure("sync", `GitHub issue #${syncLink.issue_number}`, err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function acceptProposal() {
    if (!syncLink || !proposal || busy || proposal.applicable_fields.length === 0) return;
    busy = "accept";
    notice = null;
    try {
      await acceptGitHubProposal({
        id: syncLink.id,
        expected_revision: syncLink.revision,
        fields: proposal.applicable_fields,
        expected_task_revision: task.revision,
      });
      const fresh = await getTask(task.id);
      onTaskReloaded(fresh);
      onSyncChanged();
      toastStore.success(`Applied GitHub #${syncLink.issue_number} updates to task`);
      notice = { text: `Applied ${proposal.applicable_fields.join(", ")} from GitHub #${syncLink.issue_number}.`, tone: "info" };
    } catch (err) {
      notice = { text: failure("apply", "the GitHub proposal", err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function dismissProposal() {
    if (!syncLink || !proposal || busy) return;
    busy = "dismiss";
    notice = null;
    try {
      await dismissGitHubProposal({
        id: syncLink.id,
        expected_revision: syncLink.revision,
      });
      onSyncChanged();
      notice = { text: `Dismissed pending remote changes for GitHub #${syncLink.issue_number}.`, tone: "info" };
    } catch (err) {
      notice = { text: failure("dismiss", "the GitHub proposal", err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function toggleOutboundOptIn() {
    if (!syncLink || busy) return;
    const nextOptIn = !syncLink.outbound_opt_in;
    busy = "opt-in";
    notice = null;
    try {
      await linkGitHubIssue({
        id: syncLink.id,
        expected_revision: syncLink.revision,
        task_id: task.id,
        repo_slug: syncLink.repo_slug,
        issue_number: syncLink.issue_number,
        issue_url: syncLink.issue_url ?? undefined,
        outbound_opt_in: nextOptIn,
        last_seen: syncLink.last_seen ?? undefined,
      });
      onSyncChanged();
      notice = {
        text: nextOptIn
          ? "Outbound GitHub updates enabled for this task. Every push still requires confirmation."
          : "Outbound GitHub updates disabled for this task.",
        tone: "info",
      };
    } catch (err) {
      notice = { text: failure("update", "outbound sync opt-in", err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function pushUpdateToGitHub() {
    if (!syncLink || !syncLink.outbound_opt_in || busy) return;
    if (!checkoutPath) {
      notice = { text: "No working checkout is available for this repository. Open it in Waylode first.", tone: "danger" };
      return;
    }
    busy = "push";
    notice = null;
    try {
      const preview = await previewOutboxWrite({
        task_id: task.id,
        op: "update_issue",
        repo_slug: syncLink.repo_slug,
      });
      if (!preview.can_enqueue) {
        notice = {
          text: "Cannot push update: resolve pending conflicts or opt-in requirements first.",
          tone: "danger",
        };
        return;
      }
      const confirmed = await askConfirm({
        title: `Push update to GitHub #${syncLink.issue_number}`,
        message: formatOutboxUpdateConfirmation(preview),
        confirmLabel: "Push update",
      });
      if (!confirmed) return;

      const entry = await enqueueOutboxWrite({
        task_id: task.id,
        op: "update_issue",
        repo_slug: preview.repo_slug,
        fields: preview.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: preview.payload_digest,
        idempotency_key: outboxIdempotencyKey("update_issue", task.id, preview.payload_digest),
      });
      const delivered = await deliverOutboxEntry({
        id: entry.id,
        repo_path: checkoutPath,
      });
      onSyncChanged();
      if (delivered.state === "delivered") {
        toastStore.success(`Pushed updates to GitHub #${syncLink.issue_number}`);
        notice = { text: `Pushed updates to ${syncLink.repo_slug}#${syncLink.issue_number}.`, tone: "info" };
      } else if (delivered.state === "outcome_unknown") {
        notice = {
          text: delivered.last_error || "Delivery outcome is unknown. Use Reconcile & deliver below to check GitHub safely.",
          tone: "danger",
        };
      } else if (delivered.state === "conflict") {
        notice = {
          text: "Push paused by a 3-way conflict with remote changes. Sync from GitHub first, then cancel or re-push.",
          tone: "danger",
        };
      } else {
        notice = {
          text: delivered.last_error || `Outbox delivery ended in state "${delivered.state}".`,
          tone: "danger",
        };
      }
    } catch (err) {
      notice = { text: failure("push", `updates to GitHub #${syncLink.issue_number}`, err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function linkLegacyTask() {
    if (legacyIssueNumber === null || busy) return;
    if (!isValidRepoSlug(repoSlug)) {
      notice = {
        text: "Cannot link for sync: this repository has no GitHub owner/repo remote recorded.",
        tone: "danger",
      };
      return;
    }
    busy = "link-legacy";
    notice = null;
    try {
      await linkGitHubIssue({
        task_id: task.id,
        repo_slug: repoSlug,
        issue_number: legacyIssueNumber,
        issue_url: `https://github.com/${repoSlug}/issues/${legacyIssueNumber}`,
        outbound_opt_in: false,
      });
      onSyncChanged();
      toastStore.success(`Linked task to GitHub #${legacyIssueNumber} for two-way sync`);
      notice = { text: `Linked to ${repoSlug}#${legacyIssueNumber}. You can now sync from GitHub.`, tone: "info" };
    } catch (err) {
      notice = { text: failure("link", `issue #${legacyIssueNumber} for sync`, err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function deliverPendingOutbox(entry: OutboxEntry) {
    if (busy) return;
    if (!checkoutPath) {
      notice = { text: "No working checkout is available to reconcile this outbox entry.", tone: "danger" };
      return;
    }
    busy = `deliver:${entry.id}`;
    notice = null;
    try {
      const delivered = await deliverOutboxEntry({ id: entry.id, repo_path: checkoutPath });
      onSyncChanged();
      if (delivered.state === "delivered") {
        const fresh = await getTask(task.id);
        onTaskReloaded(fresh);
        toastStore.success(`Outbox ${entry.op} reconciled and delivered`);
        notice = { text: `Outbox entry reconciled and delivered${delivered.issue_number ? ` (#${delivered.issue_number})` : ""}.`, tone: "info" };
      } else {
        notice = {
          text: delivered.last_error || `Outbox entry is now in state "${delivered.state}".`,
          tone: "danger",
        };
      }
    } catch (err) {
      notice = { text: failure("deliver", "the outbox entry", err), tone: "danger" };
    } finally {
      busy = null;
    }
  }

  async function cancelOutbox(entry: OutboxEntry) {
    if (busy) return;
    busy = `cancel:${entry.id}`;
    notice = null;
    try {
      await cancelOutboxEntry({
        id: entry.id,
        expected_revision: entry.revision,
        reason: "Cancelled by user from task detail panel",
      });
      onSyncChanged();
      notice = { text: `Cancelled outbox ${entry.op} entry.`, tone: "info" };
    } catch (err) {
      notice = { text: failure("cancel", "the outbox entry", err), tone: "danger" };
    } finally {
      busy = null;
    }
  }
</script>

{#if visible}
  <section class="gh-sync-panel gp-card" data-testid="task-github-sync-panel" aria-label="GitHub issue sync">
    {#if syncLink}
      <div class="gh-sync-row">
        <div class="gh-sync-title">
          <span class="gp-label">GitHub Sync</span>
          <span class="gp-chip" data-kind="label" data-tone="accent">
            {syncLink.repo_slug}#{syncLink.issue_number}
          </span>
          {#if syncLink.issue_url}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              title="Open issue on GitHub"
              aria-label={`Open GitHub issue #${syncLink.issue_number}`}
              onclick={() => void openIssueUrl(syncLink.issue_url!)}
            >
              <ExternalLink size={12} />
            </button>
          {/if}
        </div>
        <div class="gh-sync-actions">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="task-sync-poll"
            disabled={busy !== null}
            onclick={() => void syncFromGitHub()}
          >
            {#if busy === "poll"}
              <LoaderCircle size={12} class="animate-spin" />
              <span>Syncing…</span>
            {:else}
              <RefreshCw size={12} />
              <span>Sync from GitHub</span>
            {/if}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            data-testid="task-sync-outbound-toggle"
            aria-pressed={syncLink.outbound_opt_in}
            disabled={busy !== null}
            onclick={() => void toggleOutboundOptIn()}
            title="Toggle explicit opt-in for outbound GitHub updates"
          >
            {syncLink.outbound_opt_in ? "Outbound: On" : "Outbound: Off"}
          </button>
          {#if syncLink.outbound_opt_in}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="task-sync-push"
              disabled={busy !== null}
              onclick={() => void pushUpdateToGitHub()}
            >
              {#if busy === "push"}
                <LoaderCircle size={12} class="animate-spin" />
                <span>Pushing…</span>
              {:else}
                <Upload size={12} />
                <span>Push update to GitHub</span>
              {/if}
            </button>
          {/if}
        </div>
      </div>

      {#if proposal}
        <div class="gh-sync-proposal gp-notice" data-tone="info" data-testid="task-sync-proposal" role="region" aria-label="Pending GitHub changes">
          <div class="gh-sync-proposal-body">
            <div class="gh-sync-proposal-head">
              <strong>Remote changes from GitHub #{syncLink.issue_number}</strong>
              <span class="gp-chip" data-kind="label" data-tone="accent">
                {proposal.changed_fields.join(", ")}
              </span>
            </div>
            <dl class="gh-sync-diffs">
              {#if proposal.changed_fields.includes("title")}
                <div>
                  <dt>Title</dt>
                  <dd>{proposal.remote.title}</dd>
                </div>
              {/if}
              {#if proposal.changed_fields.includes("state")}
                <div>
                  <dt>State</dt>
                  <dd>{proposal.remote.state}</dd>
                </div>
              {/if}
              {#if proposal.changed_fields.includes("labels")}
                <div>
                  <dt>Labels</dt>
                  <dd>{proposal.remote.labels.length ? proposal.remote.labels.join(", ") : "(none)"}</dd>
                </div>
              {/if}
              {#if proposal.changed_fields.includes("body")}
                <div>
                  <dt>Body</dt>
                  <dd class="gh-sync-body-diff">{proposal.remote.body || "(empty)"}</dd>
                </div>
              {/if}
            </dl>
            {#if proposal.locked_skipped.length > 0}
              <p class="gh-sync-warn" data-testid="task-sync-locked-warning">
                <AlertTriangle size={12} aria-hidden="true" />
                Locked fields skipped: {proposal.locked_skipped.join(", ")}.
              </p>
            {/if}
            {#if proposal.conflicting_fields.length > 0}
              <p class="gh-sync-warn" data-testid="task-sync-conflict-warning">
                <AlertTriangle size={12} aria-hidden="true" />
                Conflicting local &amp; remote edits on: {proposal.conflicting_fields.join(", ")}.
              </p>
            {/if}
            <div class="gh-sync-proposal-actions">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                data-testid="task-sync-accept"
                disabled={busy !== null || proposal.applicable_fields.length === 0}
                onclick={() => void acceptProposal()}
              >
                <Check size={12} />
                <span>Accept changes</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-sync-dismiss"
                disabled={busy !== null}
                onclick={() => void dismissProposal()}
              >
                <X size={12} />
                <span>Dismiss</span>
              </button>
            </div>
          </div>
        </div>
      {/if}
    {:else if legacyIssueNumber !== null}
      <div class="gh-sync-row" data-testid="task-sync-legacy-bar">
        <div class="gh-sync-title">
          <span class="gp-label">GitHub Issue #{legacyIssueNumber}</span>
          <span class="gh-sync-muted">Imported before two-way sync was enabled.</span>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="task-sync-link-legacy"
          disabled={busy !== null}
          onclick={() => void linkLegacyTask()}
        >
          {#if busy === "link-legacy"}
            <LoaderCircle size={12} class="animate-spin" />
            <span>Linking…</span>
          {:else}
            <Link2 size={12} />
            <span>Link for sync</span>
          {/if}
        </button>
      </div>
    {/if}

    {#if attentionOutbox.length > 0}
      <div class="gh-outbox-list" data-testid="task-outbox-recovery">
        {#each attentionOutbox as entry (entry.id)}
          <div
            class="gp-notice gh-outbox-row"
            data-tone={entry.state === "outcome_unknown" ? "unknown" : "danger"}
            data-testid={`task-outbox-entry-${entry.state}`}
          >
            <AlertTriangle size={14} class="shrink-0" aria-hidden="true" />
            <div class="gh-outbox-info">
              <div class="gh-outbox-head">
                <strong>Outbox {entry.op === "create_issue" ? "issue creation" : "issue update"}</strong>
                <span class="gp-chip" data-kind="label" data-tone={entry.state === "outcome_unknown" ? "warn" : "danger"}>
                  {entry.state}
                </span>
                <span class="gh-sync-muted">{entry.repo_slug}{entry.issue_number ? `#${entry.issue_number}` : ""}</span>
              </div>
              {#if entry.last_error}
                <p class="gh-outbox-detail">{entry.last_error}</p>
              {/if}
              {#if entry.conflict}
                <p class="gh-outbox-detail">
                  Conflict on: {entry.conflict.fields.join(", ")}. Sync from GitHub to reconcile local state.
                </p>
              {/if}
            </div>
            <div class="gh-outbox-actions">
              {#if entry.state === "outcome_unknown" || entry.state === "pending"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  data-testid="task-outbox-deliver"
                  disabled={busy !== null}
                  onclick={() => void deliverPendingOutbox(entry)}
                >
                  {#if busy === `deliver:${entry.id}`}
                    <LoaderCircle size={12} class="animate-spin" />
                    <span>Reconciling…</span>
                  {:else}
                    <RefreshCw size={12} />
                    <span>{entry.state === "outcome_unknown" ? "Reconcile & deliver" : "Deliver now"}</span>
                  {/if}
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="task-outbox-cancel"
                disabled={busy !== null}
                onclick={() => void cancelOutbox(entry)}
              >
                Cancel
              </button>
            </div>
          </div>
        {/each}
      </div>
    {/if}

    {#if notice}
      <div class="gp-notice" data-tone={notice.tone} role="status" data-testid="task-sync-notice">
        <span>{notice.text}</span>
      </div>
    {/if}
  </section>
{/if}

<style>
  .gh-sync-panel {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    margin: 0.5rem 0.75rem 0;
    padding: 0.625rem 0.75rem;
  }
  .gh-sync-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }
  .gh-sync-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.375rem;
  }
  .gh-sync-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.375rem;
  }
  .gh-sync-muted {
    font-size: 0.75rem;
    color: var(--gp-text-muted, var(--color-text-muted));
  }
  .gh-sync-proposal {
    align-items: flex-start;
  }
  .gh-sync-proposal-body {
    display: flex;
    flex-direction: column;
    gap: 0.375rem;
    width: 100%;
    min-width: 0;
  }
  .gh-sync-proposal-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.375rem;
    font-size: 0.8125rem;
  }
  .gh-sync-diffs {
    display: grid;
    gap: 0.25rem;
    margin: 0;
    font-size: 0.75rem;
  }
  .gh-sync-diffs > div {
    display: grid;
    grid-template-columns: 4.5rem minmax(0, 1fr);
    gap: 0.5rem;
  }
  .gh-sync-diffs dt {
    font-weight: 600;
    color: var(--gp-text-muted, var(--color-text-muted));
  }
  .gh-sync-diffs dd {
    margin: 0;
    word-break: break-word;
  }
  .gh-sync-body-diff {
    max-height: 6rem;
    overflow: auto;
    white-space: pre-wrap;
  }
  .gh-sync-warn {
    display: flex;
    align-items: center;
    gap: 0.25rem;
    margin: 0;
    font-size: 0.75rem;
    color: var(--gp-warn, #d97706);
  }
  .gh-sync-proposal-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.375rem;
    margin-top: 0.125rem;
  }
  .gh-outbox-list {
    display: flex;
    flex-direction: column;
    gap: 0.375rem;
  }
  .gh-outbox-row {
    align-items: flex-start;
    justify-content: space-between;
    gap: 0.5rem;
  }
  .gh-outbox-info {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    min-width: 0;
    flex: 1;
  }
  .gh-outbox-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.375rem;
    font-size: 0.8125rem;
  }
  .gh-outbox-detail {
    margin: 0;
    font-size: 0.75rem;
    word-break: break-word;
  }
  .gh-outbox-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.375rem;
    flex-shrink: 0;
  }
</style>
