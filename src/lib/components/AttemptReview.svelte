<script lang="ts">
  import { onDestroy } from "svelte";
  import { AlertTriangle, CheckCircle2, ChevronDown, ChevronRight, LoaderCircle, RotateCw, Send } from "@lucide/svelte";
  import type { TaskRun } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import Toggle from "./Toggle.svelte";
  import {
    acknowledgeAttemptPreReview,
    preReviewFindingsToComments,
    readAttemptReview,
    recordAttemptReview,
    retryAttemptPreReview,
    reviewSummary,
    setPreReviewGate,
    setReviewGate,
    severityCounts,
    unacknowledgedCriticalCount,
    type AttemptReview,
    type PreReviewFinding,
    type ReviewDecision,
  } from "../workbench/attemptReview";
  import {
    attemptDirtyFiles,
    mergeAttemptWorktree,
    openAttemptDiff,
    openAttemptDiffAtFinding,
    reviewAttemptUncommitted,
    type AttemptDiffOpening,
  } from "../workbench/attemptWorktree";
  import { formatReviewCommentsForAgent } from "../diff/reviewComments";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import { askConfirm } from "../stores/modalStore";
  import { plural } from "../format";
  import { diagnostics, formatDiagnosticFailure } from "../diagnostics/diagnostics";

  /** `onlanded` is told once the worktree is gone, so the page around this can stop offering it. */
  let { run, onlanded }: { run: TaskRun; onlanded?: () => void } = $props();
  let view = $state<AttemptReview | null>(null), note = $state(""), busy = $state(false), error = $state("");
  /** Files the checkout holds uncommitted: null when they could not be counted, which is not "none". */
  let dirty = $state<number | null>(null);
  let opening = $state<AttemptDiffOpening | null>(null);
  let landed = $state("");
  let expandedFindings = $state<Record<string, boolean>>({});
  let agentDispatchNote = $state("");
  let disposed = false;

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }
  async function step(body: () => Promise<AttemptReview | void>, action: { verb: string; object: string } = { verb: "update", object: "the merge review" }) {
    if (busy) return;
    busy = true; error = "";
    try { const next = await body(); if (!disposed && next) view = next; }
    catch (cause) { if (!disposed) error = failure(action.verb, action.object, cause); }
    finally { if (!disposed) busy = false; }
  }
  async function read(): Promise<AttemptReview> {
    const next = await readAttemptReview(run.id);
    // Counted with the review so "Uncommitted files" is offered for what is there; a count that fails is unknown, not zero.
    const count = await attemptDirtyFiles(run).catch((cause: unknown) => {
      diagnostics.warn("attempt-review", `Uncommitted files of ${run.cwd} couldn't be counted: ${formatDiagnosticFailure(cause)}`);
      return null;
    });
    if (!disposed) dirty = count;
    return next;
  }
  const load = () => step(read, { verb: "read", object: "the merge review" });

  async function decide(decision: ReviewDecision) {
    if (decision === "approve" && unackedCritical > 0 && !note.trim()) {
      const proceed = await askConfirm({
        title: "Approve with unacknowledged critical findings?",
        message: `${plural(unackedCritical, "critical finding")} from automated pre-review ${unackedCritical === 1 ? "has" : "have"} not been acknowledged yet. Approve anyway, or cancel to acknowledge findings or add a review note.`,
        confirmLabel: "Approve anyway",
        destructive: true,
      });
      if (!proceed) return;
    }
    return step(async () => { const next = await recordAttemptReview(run.id, decision, note); note = ""; return next; }, { verb: "record", object: "the review decision" });
  }

  function toggle(enabled: boolean) {
    return step(async () => { await setReviewGate(run.cwd, enabled); return readAttemptReview(run.id); }, { verb: "change", object: "the review requirement" });
  }
  function togglePreReview(enabled: boolean) {
    return step(async () => { await setPreReviewGate(run.cwd, enabled); return readAttemptReview(run.id); }, { verb: "change", object: "the automatic pre-review setting" });
  }
  function retryPreReview() {
    return step(() => retryAttemptPreReview(run.id), { verb: "run", object: "the automated pre-review" });
  }
  function toggleAcknowledge(finding: PreReviewFinding) {
    return step(
      () => acknowledgeAttemptPreReview(run.id, finding.id, !finding.acknowledged),
      { verb: "update", object: "the finding acknowledgment" },
    );
  }
  function toggleExpanded(findingId: string) {
    expandedFindings = { ...expandedFindings, [findingId]: !expandedFindings[findingId] };
  }
  function viewDiff() {
    const current = view;
    if (!current) return;
    return step(async () => { const result = await openAttemptDiff(run, current); if (!disposed) opening = result; }, { verb: "open", object: "the diff" });
  }
  function viewFindingInDiff(finding: PreReviewFinding) {
    const current = view;
    if (!current) return;
    return step(
      async () => { const result = await openAttemptDiffAtFinding(run, current, finding); if (!disposed) opening = result; },
      { verb: "open", object: "the finding in diff" },
    );
  }
  async function sendFindingsToAgent() {
    const current = view;
    const findings = current?.pre_review?.findings ?? [];
    if (!current || findings.length === 0) return;
    agentDispatchNote = "";
    const comments = preReviewFindingsToComments(findings, `attempt:${current.run_id}:${current.head_oid}`);
    const prompt = formatReviewCommentsForAgent(comments, {
      label: `${current.branch} @ ${current.head_oid.slice(0, 8)} pre-review`,
    });
    if (!prompt) return;
    const ok = await sendToAgentFromPage(prompt, run.cwd);
    if (!disposed) {
      agentDispatchNote = ok
        ? `Sent ${plural(findings.length, "finding")} to the agent session.`
        : "No active agent session was available for this worktree.";
    }
  }
  const viewUncommitted = () => step(() => reviewAttemptUncommitted(run), { verb: "open", object: "the uncommitted files" });
  /** Lands exactly the commit that was approved, so approval and landing bind the same one. */
  function land() {
    const current = view;
    if (!current) return;
    return step(async () => {
      const result = await mergeAttemptWorktree(run, { expectedTip: current.head_oid });
      if (!result) return;
      // Told even when this view is gone: the worktree is removed either way.
      // A merge whose removal did not complete leaves it, and says nothing.
      if (result.worktreeRemoved) onlanded?.();
      if (!disposed) landed = result.message;
    }, { verb: "land", object: "the run" });
  }

  const undecided = $derived(view?.ended === true && (view.review.status === "unreviewed" || view.review.status === "stale"));
  const hasCommits = $derived(view !== null && view.head_oid !== view.base_oid);
  const landable = $derived(view?.ended === true && view.review.status === "approved");
  const preReview = $derived(view?.pre_review ?? null);
  const preReviewActive = $derived(preReview?.status === "queued" || preReview?.status === "running");
  const counts = $derived(preReview?.status === "completed" ? severityCounts(preReview.findings) : []);
  const unackedCritical = $derived(unacknowledgedCriticalCount(preReview));
  const shortHead = $derived(view ? view.head_oid.slice(0, 8) : "");
  // A notice belongs to the range it was made for; a refresh that moved the head retires it.
  const notices = $derived(view !== null && opening !== null && opening.to === view.head_oid && opening.from === view.base_oid ? opening.notices : []);

  // Poll gently while a background pre-review is queued or running so status updates live.
  $effect(() => {
    if (!preReviewActive || !view) return;
    const targetRunId = run.id;
    const timer = setInterval(() => {
      if (disposed || busy) return;
      void readAttemptReview(targetRunId)
        .then((next) => {
          if (!disposed) view = next;
        })
        .catch(() => {});
    }, 2000);
    return () => clearInterval(timer);
  });

  onDestroy(() => { disposed = true; });
</script>

<section class="attempt-review flex w-full flex-col items-start gap-2.5" aria-label="Merge review" data-testid="attempt-review">
  {#if landed}
    <!-- The worktree is gone: nothing else here can act on it. -->
    <p role="status" data-testid="attempt-landed">{landed}</p>
  {:else if !view}
    <button class="gp-btn" type="button" onclick={load} disabled={busy} title="Shows whether this run's commits were reviewed, and whether this repository requires that before a merge.">Merge review</button>
  {:else}
    <p class="text-xs font-medium">{reviewSummary(view)}</p>
    <div class="actions flex flex-wrap items-center gap-2">
      {#if hasCommits}
        <button class="gp-btn" type="button" onclick={viewDiff} disabled={busy} data-testid="attempt-view-diff" title="Opens what this run committed, against the commit it started from, in the repository view.">View diff ({plural(view.files_changed, "file")})</button>
      {:else}
        <span data-testid="attempt-no-commits">This run has not committed anything.</span>
      {/if}
      {#if dirty === null || dirty > 0}
        <button class="gp-btn" type="button" onclick={viewUncommitted} disabled={busy} data-testid="attempt-view-uncommitted" title={dirty === null ? "The uncommitted files couldn't be counted." : "Opens the files this run left uncommitted. The review does not cover them."}>Uncommitted files{dirty === null ? "" : ` (${dirty})`}</button>
      {/if}
    </div>
    {#each notices as notice}<div class="gp-notice w-full" data-tone="warn" role="alert" data-testid="attempt-diff-notice">{notice}</div>{/each}
    <div class="flex flex-wrap items-center gap-x-4 gap-y-1.5">
      <Toggle checked={view.gate_on === true} disabled={busy || view.gate_on === null} label="Require a review before agent runs are merged in this repository" onchange={(next) => void toggle(next)} />
      <Toggle checked={view.pre_review_on === true} disabled={busy || view.pre_review_on === null} label="Auto pre-review ended runs" onchange={(next) => void togglePreReview(next)} />
    </div>
    {#if view.gate_error}<div class="gp-notice w-full" data-tone="unknown" role="alert">Couldn't check whether reviews are required, so merges of agent runs are refused. {view.gate_error}</div>{/if}

    {#if view.ended && hasCommits}
      <section class="pre-review-card flex w-full flex-col gap-1.5 overflow-hidden rounded-lg border border-edge bg-surface/60 p-2" aria-label="Automated pre-review" data-testid="attempt-pre-review">
        <div class="flex flex-wrap items-center justify-between gap-2 rounded bg-surface px-2.5 py-2">
          <div class="flex flex-wrap items-center gap-2">
            {#if preReviewActive}
              <LoaderCircle size={14} class="animate-spin text-accent" />
              <span class="text-xs font-medium" data-testid="pre-review-status">Running pre-review for <code class="font-mono">{shortHead}</code>…</span>
            {:else if preReview?.status === "completed"}
              <CheckCircle2 size={14} class="text-ok" />
              <span class="text-xs font-medium" data-testid="pre-review-status">Automated pre-review · Completed for <code class="font-mono">{shortHead}</code></span>
              {#if counts.length > 0}
                <div class="flex items-center gap-1.5" data-testid="pre-review-severity-counts">
                  {#each counts as item (item.severity)}
                    <span class="pre-review-badge" data-severity={item.severity}>{item.count} {item.label}</span>
                  {/each}
                </div>
              {:else}
                <span class="pre-review-badge" data-severity="clean">No issues found</span>
              {/if}
            {:else if preReview?.status === "failed"}
              <AlertTriangle size={14} class="text-danger" />
              <span class="text-xs font-medium" data-testid="pre-review-status">Automated pre-review failed for <code class="font-mono">{shortHead}</code></span>
            {:else if preReview?.status === "stale"}
              <AlertTriangle size={14} class="text-warn" />
              <span class="text-xs font-medium" data-testid="pre-review-status">Pre-review is stale for <code class="font-mono">{shortHead}</code></span>
            {:else}
              <span class="text-xs font-medium text-textMuted" data-testid="pre-review-status">Automated pre-review not yet run for <code class="font-mono">{shortHead}</code></span>
            {/if}
          </div>
          <div class="flex items-center gap-1.5">
            {#if preReview?.status === "completed" && preReview.findings.length > 0}
              <button class="gp-btn" data-size="sm" type="button" onclick={sendFindingsToAgent} disabled={busy} data-testid="pre-review-send-agent">
                <Send size={12} /> Send findings to agent
              </button>
            {/if}
            {#if !preReviewActive}
              <button class="gp-btn" data-size="sm" type="button" onclick={retryPreReview} disabled={busy} data-testid="pre-review-retry">
                <RotateCw size={12} /> {preReview?.status === "failed" ? "Try again" : preReview ? "Re-run" : "Run pre-review"}
              </button>
            {/if}
          </div>
        </div>

        {#if preReview?.status === "failed" && preReview.error}
          <div class="px-2.5 py-1.5 text-xs text-danger" role="alert" data-testid="pre-review-error">{preReview.error}</div>
        {/if}

        {#if preReview?.status === "completed" && preReview.findings.length > 0}
          <div class="flex flex-col gap-1" data-testid="pre-review-findings">
            {#each preReview.findings as finding (finding.id)}
              {@const isExpanded = expandedFindings[finding.id] === true}
              <div class="flex flex-col gap-1.5 rounded bg-background/70 px-2.5 py-2" data-testid="pre-review-finding">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex min-w-0 flex-1 items-center gap-2">
                    <button
                      type="button"
                      class="flex shrink-0 items-center text-textMuted hover:text-textPrimary"
                      aria-expanded={isExpanded}
                      aria-label={isExpanded ? "Collapse finding details" : "Expand finding details"}
                      onclick={() => toggleExpanded(finding.id)}
                    >
                      {#if isExpanded}<ChevronDown size={14} />{:else}<ChevronRight size={14} />{/if}
                    </button>
                    <span class="truncate font-mono text-xs">{finding.file_path}</span>
                    <span class="shrink-0 font-mono text-meta text-textMuted">L{finding.line}{finding.end_line && finding.end_line > finding.line ? `-${finding.end_line}` : ""}</span>
                    <span class="pre-review-badge shrink-0" data-severity={finding.severity}>{finding.severity[0].toUpperCase()}{finding.severity.slice(1)}</span>
                    <span class="truncate text-xs text-textMuted">{finding.title}</span>
                  </div>
                  <div class="flex shrink-0 items-center gap-2">
                    <button type="button" class="text-xs font-medium text-accent hover:underline" onclick={() => viewFindingInDiff(finding)} disabled={busy} data-testid="pre-review-open-diff">Open in diff</button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pre-review-acknowledge"
                      onclick={() => toggleAcknowledge(finding)}
                      disabled={busy}
                    >
                      {finding.acknowledged ? "Acknowledged" : "Acknowledge"}
                    </button>
                  </div>
                </div>
                {#if isExpanded && finding.detail}
                  <div class="ml-6 rounded bg-surface/80 px-2.5 py-1.5 text-xs text-textMuted" data-testid="pre-review-finding-detail">
                    {finding.detail}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        {#if preReview?.warnings.length}
          <div class="px-2.5 py-1 text-meta text-textMuted">
            {#each preReview.warnings as warning}<p>{warning}</p>{/each}
          </div>
        {/if}
        {#if agentDispatchNote}
          <div class="px-2.5 py-1 text-xs text-textMuted" role="status" data-testid="pre-review-dispatch-note">{agentDispatchNote}</div>
        {/if}
      </section>
    {/if}

    {#if undecided}
      {#if unackedCritical > 0}
        <div class="gp-notice flex w-full items-center gap-2" data-tone="danger" role="alert" data-testid="pre-review-critical-banner">
          <AlertTriangle size={14} class="shrink-0" />
          <span>{plural(unackedCritical, "critical finding")} {unackedCritical === 1 ? "has" : "have"} not been acknowledged yet</span>
        </div>
      {/if}
      <textarea class="gp-field gp-field-multi w-full" rows="2" aria-label="Review note" placeholder="Note (required to merge without review)" bind:value={note}></textarea>
      <div class="actions flex w-full flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <button class="gp-btn" data-variant="primary" type="button" onclick={() => void decide("approve")} disabled={busy} title="Approves exactly this commit range. A later commit needs a new review.">Approve for merge</button>
          <button class="gp-btn" type="button" onclick={() => void decide("request_changes")} disabled={busy}>Request changes</button>
          <button class="gp-btn" type="button" onclick={() => void decide("deny")} disabled={busy}>Deny</button>
        </div>
        <button class="gp-btn" type="button" onclick={() => void decide("merge_unreviewed")} disabled={busy || !note.trim()} title="Records that this exact range is merged without review, and why.">Merge without review</button>
      </div>
    {/if}
    {#if landable}
      <div class="actions flex flex-wrap items-center gap-2">
        <button class="gp-btn" data-variant="primary" type="button" onclick={land} disabled={busy} data-testid="attempt-land" title="Merges or squashes exactly the approved commit into the main worktree's branch, then removes this worktree and its branch.">Land and clean up</button>
      </div>
    {/if}
    <button class="gp-btn" type="button" onclick={load} disabled={busy}>Refresh review</button>
  {/if}
  {#if error}<div class="gp-notice w-full" data-tone="danger" role="alert">{error}</div>{/if}
</section>

<style>
  .pre-review-badge {
    display: inline-flex;
    align-items: center;
    padding: 0.125rem 0.4rem;
    border-radius: var(--gp-r-sm);
    font-size: var(--text-meta);
    font-weight: 500;
    line-height: 1.25;
  }
  .pre-review-badge[data-severity="critical"] {
    background: color-mix(in srgb, rgb(var(--c-danger)) 18%, transparent);
    color: rgb(var(--c-danger));
    border: 1px solid color-mix(in srgb, rgb(var(--c-danger)) 35%, transparent);
  }
  .pre-review-badge[data-severity="high"] {
    background: color-mix(in srgb, rgb(var(--c-warn)) 18%, transparent);
    color: rgb(var(--c-warn));
    border: 1px solid color-mix(in srgb, rgb(var(--c-warn)) 35%, transparent);
  }
  .pre-review-badge[data-severity="medium"] {
    background: color-mix(in srgb, rgb(var(--c-accent)) 18%, transparent);
    color: rgb(var(--c-accent));
    border: 1px solid color-mix(in srgb, rgb(var(--c-accent)) 35%, transparent);
  }
  .pre-review-badge[data-severity="low"],
  .pre-review-badge[data-severity="clean"] {
    background: color-mix(in srgb, rgb(var(--c-ok)) 16%, transparent);
    color: rgb(var(--c-ok));
    border: 1px solid color-mix(in srgb, rgb(var(--c-ok)) 30%, transparent);
  }
</style>
