<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    Check,
    Eye,
    GitPullRequest,
    Link2,
    RefreshCw,
    Send,
    X,
  } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import { newID, type Task } from "../workbench/client";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    getGitHubIssueSync,
    getOutboxEntry,
    linkGitHubIssue,
    listGitHubIssueSync,
    listOutboxEntries,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxOp,
    type OutboxPreview,
    type OutboxState,
    type SyncField,
  } from "../workbench/githubSync";
  import { describeError } from "../ui/copy/describeFailure";

  interface Props {
    task: Task;
    repositoryPath: string;
    disabled?: boolean;
    onTaskUpdated?: () => void;
  }

  let { task, repositoryPath, disabled = false, onTaskUpdated }: Props = $props();

  const ALL_SYNC_FIELDS: readonly SyncField[] = ["title", "body", "state", "labels"];
  const OUTBOX_STATE_LABELS: Record<OutboxState, string> = {
    pending: "Pending",
    delivering: "Delivering",
    delivered: "Delivered",
    outcome_unknown: "Outcome unknown",
    conflict: "Conflict",
    failed: "Failed",
    cancelled: "Cancelled",
  };
  const OUTBOX_STATE_TONES: Record<OutboxState, "neutral" | "accent" | "ok" | "warn" | "danger"> = {
    pending: "accent",
    delivering: "accent",
    delivered: "ok",
    outcome_unknown: "warn",
    conflict: "danger",
    failed: "danger",
    cancelled: "neutral",
  };

  let link = $state<IssueSyncLink | null>(null);
  let allLinks = $state<IssueSyncLink[]>([]);
  let outboxEntries = $state<OutboxEntry[]>([]);
  let inspectedOutbox = $state<OutboxEntry | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Link form
  let repoSlug = $state("");
  let issueNumberText = $state("");
  let issueUrl = $state("");
  let linkOutboundOptIn = $state(false);

  // Outbox preview & confirmation flow (enqueue requires preview + explicit opt-in + confirmation)
  let outboxOp = $state<OutboxOp>("update_issue");
  let selectedFields = $state<SyncField[]>(["title", "body", "state", "labels"]);
  let preview = $state<OutboxPreview | null>(null);
  let outboundOptIn = $state(false);
  let confirmedPreview = $state(false);

  let loadSeq = 0;

  function formatCause(cause: unknown): string {
    if (cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string") {
      return cause.message;
    }
    return describeError(cause, "github");
  }

  function toggleField(field: SyncField, checked: boolean) {
    if (checked) {
      if (!selectedFields.includes(field)) selectedFields = [...selectedFields, field];
    } else {
      selectedFields = selectedFields.filter((f) => f !== field);
    }
    // Changing fields invalidates any prior preview so payload digest must be re-verified.
    preview = null;
    confirmedPreview = false;
  }

  async function refresh() {
    const mine = ++loadSeq;
    loading = true;
    error = null;
    try {
      const [syncPage, outboxPage] = await Promise.all([
        listGitHubIssueSync({ task_id: task.id, limit: 20 }),
        listOutboxEntries({ task_id: task.id, limit: 20 }),
      ]);
      if (mine !== loadSeq) return;
      allLinks = syncPage.items;
      outboxEntries = outboxPage.items;
      const first = syncPage.items[0] ?? null;
      if (first) {
        const fresh = await getGitHubIssueSync({ id: first.id });
        if (mine !== loadSeq) return;
        link = fresh;
        repoSlug = fresh.repo_slug;
        issueNumberText = String(fresh.issue_number);
        issueUrl = fresh.issue_url ?? "";
        linkOutboundOptIn = fresh.outbound_opt_in;
        outboundOptIn = fresh.outbound_opt_in;
        outboxOp = "update_issue";
      } else {
        link = null;
        outboxOp = "create_issue";
      }
    } catch (cause) {
      if (mine === loadSeq) error = formatCause(cause);
    } finally {
      if (mine === loadSeq) loading = false;
    }
  }

  async function handleLink() {
    const slug = repoSlug.trim();
    const num = Number.parseInt(issueNumberText.trim(), 10);
    if (!slug || !Number.isInteger(num) || num <= 0) {
      error = "Enter a repository slug (owner/repo) and a positive issue number.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const saved = await linkGitHubIssue({
        ...(link ? { id: link.id, expected_revision: link.revision } : {}),
        task_id: task.id,
        repo_slug: slug,
        issue_number: num,
        ...(issueUrl.trim() ? { issue_url: issueUrl.trim() } : {}),
        outbound_opt_in: linkOutboundOptIn,
      });
      link = saved;
      outboundOptIn = saved.outbound_opt_in;
      outboxOp = "update_issue";
      notice = `Linked to ${saved.repo_slug}#${saved.issue_number}.`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handlePoll() {
    if (!link) return;
    if (!repositoryPath.trim()) {
      error = "Open a local repository checkout before polling GitHub.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await pollGitHubIssue({ id: link.id, repo_path: repositoryPath });
      link = updated;
      notice = updated.pending_proposal
        ? `Remote updates detected (${updated.pending_proposal.changed_fields.join(", ")}).`
        : "GitHub issue is up to date.";
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleAcceptProposal() {
    if (!link?.pending_proposal) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await acceptGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
        fields: link.pending_proposal.applicable_fields,
        expected_task_revision: task.revision,
      });
      link = updated;
      notice = "Applied inbound GitHub proposal to task.";
      onTaskUpdated?.();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleDismissProposal() {
    if (!link?.pending_proposal) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await dismissGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      link = updated;
      notice = "Dismissed inbound GitHub proposal.";
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handlePreviewOutbox() {
    const slug = (link?.repo_slug ?? repoSlug).trim();
    if (!slug) {
      error = "Specify a repository slug (owner/repo) before previewing an outbound write.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    confirmedPreview = false;
    try {
      const nextPreview = await previewOutboxWrite({
        task_id: task.id,
        op: outboxOp,
        repo_slug: slug,
        fields: selectedFields,
      });
      preview = nextPreview;
      if (nextPreview.outbound_opt_in) outboundOptIn = true;
      notice = "Preview ready. Review the payload digest before confirming.";
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleEnqueueOutbox() {
    if (!preview) {
      error = "Preview the outbound payload before queueing a write.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const entry = await enqueueOutboxWrite({
        task_id: task.id,
        op: preview.op,
        repo_slug: preview.repo_slug,
        fields: preview.payload.fields,
        outbound_opt_in: outboundOptIn,
        confirmed: confirmedPreview,
        confirm_payload_digest: preview.payload_digest,
        idempotency_key: `outbox_${task.id}_${preview.payload_digest.slice(0, 12)}_${newID().slice(0, 6)}`,
      });
      preview = null;
      confirmedPreview = false;
      inspectedOutbox = entry;
      notice = `Queued outbound write (${OUTBOX_STATE_LABELS[entry.state]}).`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleInspectOutbox(id: string) {
    busy = true;
    error = null;
    try {
      inspectedOutbox = await getOutboxEntry(id);
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleDeliverOutbox(entry: OutboxEntry) {
    if (!repositoryPath.trim()) {
      error = "Open a local repository checkout before delivering outbox writes.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await deliverOutboxEntry({ id: entry.id, repo_path: repositoryPath });
      inspectedOutbox = updated;
      notice =
        updated.state === "delivered"
          ? "Outbound GitHub write delivered."
          : `Delivery finished with status: ${OUTBOX_STATE_LABELS[updated.state]}.`;
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  async function handleCancelOutbox(entry: OutboxEntry) {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await cancelOutboxEntry({
        id: entry.id,
        expected_revision: entry.revision,
        reason: "Cancelled by user",
      });
      inspectedOutbox = updated;
      notice = "Cancelled outbound write.";
      await refresh();
    } catch (cause) {
      error = formatCause(cause);
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    const id = task.id;
    void id;
    untrack(() => {
      preview = null;
      confirmedPreview = false;
      inspectedOutbox = null;
      void refresh();
    });
  });
</script>

<div class="gp-card p-3 flex flex-col gap-3 mt-3" data-testid="task-github-sync-panel">
  <div class="flex items-center justify-between gap-2">
    <div class="flex items-center gap-1.5">
      <GitPullRequest size={13} class="text-accent shrink-0" />
      <h4 class="gp-label">GitHub issue sync</h4>
      {#if link?.pending_proposal}
        <span class="gp-chip" data-tone="warn" data-testid="github-sync-pending-badge">Pending update</span>
      {/if}
    </div>
    <div class="flex items-center gap-1.5">
      {#if link}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={disabled || busy || loading}
          onclick={() => void handlePoll()}
          data-testid="github-sync-poll-btn"
        >
          <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
          <span>Poll issue</span>
        </button>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={disabled || busy || loading}
        onclick={() => void refresh()}
        data-testid="github-sync-refresh-btn"
      >
        <span>Refresh</span>
      </button>
    </div>
  </div>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Repository (owner/name)</span>
      <input
        type="text"
        class="gp-field"
        placeholder="owner/repository"
        bind:value={repoSlug}
        disabled={disabled || busy}
        data-testid="github-sync-repo-input"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Issue number</span>
      <input
        type="number"
        min="1"
        class="gp-field"
        placeholder="42"
        bind:value={issueNumberText}
        disabled={disabled || busy}
        data-testid="github-sync-issue-input"
      />
    </label>
  </div>

  <div class="flex items-center justify-between gap-2 flex-wrap">
    <Checkbox
      checked={linkOutboundOptIn}
      disabled={disabled || busy}
      onchange={(next) => {
        linkOutboundOptIn = next;
        outboundOptIn = next;
      }}
      label="Allow outbound GitHub writes for this link"
    />
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={disabled || busy}
      onclick={() => void handleLink()}
      data-testid="github-sync-link-btn"
    >
      <Link2 size={11} />
      <span>{link ? "Update link" : "Link issue"}</span>
    </button>
  </div>

  {#if allLinks.length > 0 && link}
    <div class="text-micro font-mono text-textMuted" data-testid="github-sync-linked-summary">
      Linked: {link.repo_slug}#{link.issue_number} (rev {link.revision})
    </div>
  {/if}

  {#if link?.pending_proposal}
    {@const proposal = link.pending_proposal}
    <div class="gp-notice flex flex-col gap-2" data-tone="warn" data-testid="github-sync-proposal">
      <div class="font-medium text-text">
        Inbound GitHub proposal ({proposal.changed_fields.join(", ")})
      </div>
      <div class="text-micro text-textMuted">
        Remote title: <span class="text-text">{proposal.remote.title}</span> · State: {proposal.remote.state}
      </div>
      {#if proposal.conflicting_fields.length > 0}
        <div class="text-micro text-danger">
          Conflicting fields: {proposal.conflicting_fields.join(", ")}
        </div>
      {/if}
      <div class="flex items-center gap-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={disabled || busy}
          onclick={() => void handleAcceptProposal()}
          data-testid="github-sync-accept-btn"
        >
          <Check size={11} />
          <span>Accept proposal</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={disabled || busy}
          onclick={() => void handleDismissProposal()}
          data-testid="github-sync-dismiss-btn"
        >
          <X size={11} />
          <span>Dismiss</span>
        </button>
      </div>
    </div>
  {/if}

  <div class="flex flex-col gap-2">
    <div class="flex items-center justify-between gap-2 flex-wrap">
      <span class="gp-label">Outbound sync outbox</span>
      <select
        class="gp-select text-micro"
        aria-label="Outbound operation"
        bind:value={outboxOp}
        disabled={disabled || busy}
        onchange={() => {
          preview = null;
          confirmedPreview = false;
        }}
        data-testid="github-outbox-op-select"
      >
        <option value="update_issue">Update linked issue</option>
        <option value="create_issue">Create new issue</option>
      </select>
    </div>

    <div class="flex flex-wrap items-center gap-3">
      {#each ALL_SYNC_FIELDS as field (field)}
        <Checkbox
          checked={selectedFields.includes(field)}
          disabled={disabled || busy}
          onchange={(checked) => toggleField(field, checked)}
          label={field[0].toUpperCase() + field.slice(1)}
        />
      {/each}
    </div>

    <div class="flex items-center gap-2 flex-wrap">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={disabled || busy || selectedFields.length === 0}
        onclick={() => void handlePreviewOutbox()}
        data-testid="github-outbox-preview-btn"
      >
        <Eye size={11} />
        <span>Preview payload</span>
      </button>
    </div>

    {#if preview}
      <div class="gp-card p-2.5 flex flex-col gap-2 text-micro" data-testid="github-outbox-preview-box">
        <div class="font-medium text-text">
          Preview for {preview.repo_slug}{preview.issue_number ? `#${preview.issue_number}` : " (new issue)"}
        </div>
        <div class="font-mono text-textMuted break-all" data-testid="github-outbox-preview-digest">
          Digest: <code>{preview.payload_digest}</code>
        </div>
        <div class="text-textMuted">
          Fields: {preview.payload.fields.join(", ")} · Title: <span class="text-text">{preview.payload.title}</span> · State: {preview.payload.state}
        </div>
        {#if Object.keys(preview.conflicts).length > 0}
          <div class="text-danger">
            Conflicts detected: {Object.keys(preview.conflicts).join(", ")}
          </div>
        {/if}
        <Checkbox
          checked={outboundOptIn}
          disabled={disabled || busy}
          onchange={(next) => {
            outboundOptIn = next;
          }}
          label="Opt in to outbound GitHub write"
          testId="github-outbox-optin-checkbox"
        />
        <Checkbox
          checked={confirmedPreview}
          disabled={disabled || busy}
          onchange={(next) => {
            confirmedPreview = next;
          }}
          label="I reviewed this exact payload and digest"
          testId="github-outbox-confirm-checkbox"
        />
        <div>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={disabled || busy || !outboundOptIn || !confirmedPreview}
            onclick={() => void handleEnqueueOutbox()}
            data-testid="github-outbox-enqueue-btn"
          >
            <Send size={11} />
            <span>Queue outbound write</span>
          </button>
        </div>
      </div>
    {/if}

    {#if outboxEntries.length > 0}
      <div class="flex flex-col gap-1.5" data-testid="github-outbox-list">
        {#each outboxEntries as entry (entry.id)}
          <div class="gp-card p-2 flex flex-col gap-1.5 text-micro" data-testid="github-outbox-row">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="gp-chip" data-tone={OUTBOX_STATE_TONES[entry.state]}>
                  {OUTBOX_STATE_LABELS[entry.state]}
                </span>
                <span class="font-mono truncate">{entry.repo_slug}{entry.issue_number ? `#${entry.issue_number}` : ""}</span>
              </div>
              <div class="flex items-center gap-1">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={disabled || busy}
                  onclick={() => void handleInspectOutbox(entry.id)}
                  data-testid="github-outbox-inspect-btn"
                >
                  <span>Inspect</span>
                </button>
                {#if entry.state === "pending" || entry.state === "failed" || entry.state === "conflict"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={disabled || busy}
                    onclick={() => void handleDeliverOutbox(entry)}
                    data-testid="github-outbox-deliver-btn"
                  >
                    <span>Deliver</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={disabled || busy}
                    onclick={() => void handleCancelOutbox(entry)}
                    data-testid="github-outbox-cancel-btn"
                  >
                    <span>Cancel</span>
                  </button>
                {/if}
              </div>
            </div>
            {#if entry.last_error}
              <div class="text-danger">{entry.last_error}</div>
            {/if}
            {#if entry.conflict}
              <div class="text-danger">
                Conflict on {entry.conflict.fields.join(", ")} (remote title: {entry.conflict.remote.title})
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if inspectedOutbox}
      <div class="gp-notice text-micro font-mono" data-tone="info" data-testid="github-outbox-inspected">
        Entry {inspectedOutbox.id}: {OUTBOX_STATE_LABELS[inspectedOutbox.state]} · Digest {inspectedOutbox.payload_digest} · Deliveries {inspectedOutbox.attempts}/{inspectedOutbox.max_attempts}
      </div>
    {/if}
  </div>

  {#if notice}
    <div class="gp-notice text-micro" data-tone="info" role="status" data-testid="github-sync-notice">
      {notice}
    </div>
  {/if}
  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert" data-testid="github-sync-error">
      <AlertTriangle size={12} class="shrink-0" />
      <span>{error}</span>
    </div>
  {/if}
</div>
