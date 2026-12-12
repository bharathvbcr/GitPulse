<script lang="ts">
  import { untrack } from "svelte";
  import { TriangleAlert, Check, GitBranch, ShieldAlert, Trash, X } from "@lucide/svelte";
  import { formatError } from "../../ui/formatError";
  import {
    acceptRunnerQuarantine,
    rejectRunnerQuarantine,
    truncationNotice,
    type RunnerQuarantineAcceptOutcome,
    type SnapshotReview,
  } from "../../runners/client";

  let {
    review,
    repoPath = null,
    onAccepted,
    onDiscarded,
    onClose,
  }: {
    review: SnapshotReview;
    repoPath?: string | null;
    onAccepted?: (outcome: RunnerQuarantineAcceptOutcome) => void;
    onDiscarded?: (id: string) => void;
    onClose?: () => void;
  } = $props();

  function defaultBranchFor(r: SnapshotReview): string {
    const shortId = r.id.split("-").pop()?.slice(0, 8) || r.id.slice(0, 8);
    const tail = r.lane.split("/").pop()?.replace(/[^A-Za-z0-9._-]/g, "-") || "session";
    return r.diverged ? `runner/rebased-${tail}-${shortId}` : `runner/${tail}-${shortId}`;
  }

  let targetBranch = $state(untrack(() => defaultBranchFor(review)));
  let lastReviewId = $state(untrack(() => review.id));
  let busy = $state<"accept" | "discard" | null>(null);
  let actionError = $state<string | null>(null);
  let diffExpanded = $state(true);

  $effect(() => {
    if (review.id !== untrack(() => lastReviewId)) {
      lastReviewId = review.id;
      targetBranch = defaultBranchFor(review);
      actionError = null;
      busy = null;
    }
  });

  const partial = $derived(truncationNotice(review));
  const diffLines = $derived(review.diff ? review.diff.split("\n") : []);
  const canAct = $derived(Boolean(repoPath && repoPath.trim().length > 0));

  function diffLineClass(line: string): string {
    if (line.startsWith("+++") || line.startsWith("---")) return "text-textMuted font-semibold";
    if (line.startsWith("@@")) return "text-accent";
    if (line.startsWith("+")) return "text-ok bg-ok/10";
    if (line.startsWith("-")) return "text-danger bg-danger/10";
    return "text-textPrimary";
  }

  async function handleAccept() {
    if (!repoPath || busy) return;
    const branch = targetBranch.trim();
    if (!branch) {
      actionError = "Enter a target branch name.";
      return;
    }
    busy = "accept";
    actionError = null;
    try {
      const outcome = await acceptRunnerQuarantine(repoPath, review.id, branch);
      onAccepted?.(outcome);
    } catch (err) {
      actionError = formatError(err);
    } finally {
      busy = null;
    }
  }

  async function handleDiscard() {
    if (!repoPath || busy) return;
    busy = "discard";
    actionError = null;
    try {
      await rejectRunnerQuarantine(repoPath, review.id);
      onDiscarded?.(review.id);
    } catch (err) {
      actionError = formatError(err);
    } finally {
      busy = null;
    }
  }
</script>

<div class="gp-card p-3.5 bg-background/80 flex flex-col gap-3" data-testid="runner-bringback-review">
  <div class="flex items-start justify-between gap-2">
    <div class="min-w-0 flex flex-col gap-0.5">
      <div class="text-xs font-semibold text-textPrimary flex items-center gap-1.5 flex-wrap">
        <span>Runner quarantine review</span>
        <span class="gp-chip" data-kind="label" data-tone="neutral">{review.files_total} file(s)</span>
        {#if review.diverged}
          <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="runner-bringback-diverged-chip">History rewritten</span>
        {/if}
        {#if review.secrets.length > 0}
          <span class="gp-chip" data-kind="label" data-tone="danger" data-testid="runner-bringback-secrets-chip">
            {review.secrets.length} secret finding(s)
          </span>
        {/if}
      </div>
      <div class="text-micro font-mono text-textMuted truncate">
        <code class="font-mono">{review.quarantine_ref}</code>
        · base {review.merge_base.slice(0, 10)} → tip {review.manifest.tip_oid.slice(0, 10)}
      </div>
    </div>
    {#if onClose}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={onClose}
        aria-label="Close quarantine review"
        data-testid="runner-bringback-close"
      >
        <X size={12} />
      </button>
    {/if}
  </div>

  {#if review.diverged}
    <div class="gp-notice text-meta flex items-start gap-2" data-tone="warn" role="status" data-testid="runner-bringback-diverged">
      <TriangleAlert size={14} class="shrink-0 mt-0.5" />
      <span>
        Remote history diverged (amended or rebased) from the session's starting commit. Bundled against common ancestor
        <code class="font-mono">{review.merge_base.slice(0, 12)}</code>. Accept onto a fresh branch so existing local history is preserved.
        {#if review.divergence_note}
          <span class="block mt-1" data-testid="runner-bringback-divergence-note">{review.divergence_note}</span>
        {/if}
      </span>
    </div>
  {/if}

  {#if review.secrets.length > 0 || review.secrets_scan_incomplete}
    <div class="gp-notice text-meta flex flex-col gap-1.5" data-tone={review.secrets.length > 0 ? "danger" : "warn"} role="alert" data-testid="runner-bringback-secrets">
      <div class="flex items-center gap-1.5 font-medium">
        <ShieldAlert size={14} class="shrink-0" />
        <span>
          {#if review.secrets.length > 0}
            Inbound secret scan flagged {review.secrets.length} potential secret(s)
          {:else}
            Inbound secret scan was incomplete
          {/if}
        </span>
      </div>
      {#if review.secrets_scan_incomplete}
        <div class="text-micro">{review.secrets_scan_incomplete}</div>
      {/if}
      {#if review.secrets.length > 0}
        <ul class="text-micro font-mono space-y-0.5 max-h-32 overflow-y-auto">
          {#each review.secrets as finding, idx (`${finding.path}:${finding.line ?? 0}:${idx}`)}
            <li>
              {finding.line !== null ? `${finding.path}:${finding.line}` : finding.path} — {finding.reason}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}

  {#if partial}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-partial">{partial}</div>
  {/if}

  <div class="flex flex-col gap-1">
    <div class="gp-label">Changed files ({review.files_total})</div>
    <ul class="text-micro font-mono text-textMuted max-h-36 overflow-y-auto space-y-0.5 border border-border rounded p-2 bg-surface/40" data-testid="runner-bringback-files">
      {#each review.files as f (f.path)}
        <li class="truncate">[{f.status}] {f.path}</li>
      {/each}
    </ul>
  </div>

  <div class="flex flex-col gap-1">
    <div class="flex items-center justify-between gap-2">
      <div class="gp-label">Unified diff</div>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => {
          diffExpanded = !diffExpanded;
        }}
      >
        {diffExpanded ? "Hide diff" : "Show diff"}
      </button>
    </div>
    {#if review.diff_truncated}
      <div class="gp-notice text-micro" data-tone="warn" data-testid="runner-bringback-diff-truncated">
        Diff output was truncated for display. Inspect the full diff with <code class="font-mono">git diff {review.merge_base}..{review.quarantine_ref}</code>.
      </div>
    {/if}
    {#if diffExpanded}
      {#if review.diff}
        <pre class="text-micro font-mono max-h-72 overflow-auto border border-border rounded p-2 bg-surface/40 leading-snug" data-testid="runner-bringback-diff">{#each diffLines as line, idx (idx)}<span class={`block whitespace-pre ${diffLineClass(line)}`}>{line || " "}</span>{/each}</pre>
      {:else}
        <div class="text-micro text-textMuted italic" data-testid="runner-bringback-diff-empty">No textual diff output (binary or mode-only change).</div>
      {/if}
    {/if}
  </div>

  {#if actionError}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runner-bringback-error">{actionError}</div>
  {/if}

  <div class="flex flex-wrap items-end justify-between gap-2 pt-1">
    <label class="flex flex-col gap-1 text-micro text-textMuted flex-1 min-w-44">
      <span class="flex items-center gap-1">
        <GitBranch size={11} />
        Target branch
      </span>
      <input
        type="text"
        class="gp-field font-mono text-xs"
        bind:value={targetBranch}
        disabled={busy !== null || !canAct}
        placeholder="runner/branch-name"
        data-testid="runner-bringback-branch-input"
      />
    </label>
    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        onclick={() => void handleAccept()}
        disabled={busy !== null || !canAct || !targetBranch.trim()}
        data-testid="runner-bringback-accept"
      >
        <Check size={12} />
        <span>{busy === "accept" ? "Accepting…" : "Accept"}</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="danger"
        data-size="sm"
        onclick={() => void handleDiscard()}
        disabled={busy !== null || !canAct}
        data-testid="runner-bringback-discard"
      >
        <Trash size={12} />
        <span>{busy === "discard" ? "Discarding…" : "Discard"}</span>
      </button>
    </div>
  </div>
</div>
