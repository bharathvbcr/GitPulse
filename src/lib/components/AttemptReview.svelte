<script lang="ts">
  import { onDestroy } from "svelte";
  import type { TaskRun } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import Toggle from "./Toggle.svelte";
  import {
    readAttemptReview,
    recordAttemptReview,
    reviewSummary,
    runAttemptPreReviewScan,
    setReviewGate,
    type AttemptReview,
    type PreReviewReport,
    type ReviewDecision,
  } from "../workbench/attemptReview";
  import { attemptDirtyFiles, mergeAttemptWorktree, openAttemptDiff, reviewAttemptUncommitted, type AttemptDiffOpening } from "../workbench/attemptWorktree";
  import { plural } from "../format";
  import { diagnostics, formatDiagnosticFailure } from "../diagnostics/diagnostics";
  /** `onlanded` is told once the worktree is gone, so the page around this can stop offering it. */
  let { run, onlanded }: { run: TaskRun; onlanded?: () => void } = $props();
  let view = $state<AttemptReview | null>(null), note = $state(""), busy = $state(false), error = $state("");
  /** Files the checkout holds uncommitted: null when they could not be counted, which is not "none". */
  let dirty = $state<number | null>(null);
  let opening = $state<AttemptDiffOpening | null>(null);
  let preReview = $state<PreReviewReport | null>(null);
  let scanning = $state(false);
  let scanError = $state("");
  let landed = $state("");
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
  async function scanPreReview() {
    const current = view;
    if (!current || scanning || busy) return;
    scanning = true;
    scanError = "";
    try {
      const report = await runAttemptPreReviewScan({
        branch: current.branch,
        baseOid: current.base_oid,
        headOid: current.head_oid,
        diffText: "",
        repoPath: run.cwd,
      });
      if (!disposed) preReview = report;
    } catch (cause) {
      if (!disposed) scanError = failure("run", "the pre-review scan", cause);
    } finally {
      if (!disposed) scanning = false;
    }
  }
  function decide(decision: ReviewDecision) {
    return step(async () => {
      const next = await recordAttemptReview(run.id, decision, note, activePreReview);
      note = "";
      return next;
    }, { verb: "record", object: "the review decision" });
  }
  function toggle(enabled: boolean) {
    return step(async () => { await setReviewGate(run.cwd, enabled); return readAttemptReview(run.id); }, { verb: "change", object: "the review requirement" });
  }
  function viewDiff() {
    const current = view;
    if (!current) return;
    return step(async () => { const result = await openAttemptDiff(run, current); if (!disposed) opening = result; }, { verb: "open", object: "the diff" });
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
  // A notice belongs to the range it was made for; a refresh that moved the head retires it.
  const notices = $derived(view !== null && opening !== null && opening.to === view.head_oid && opening.from === view.base_oid ? opening.notices : []);
  // A pre-review report belongs to the exact commit range it scanned.
  const activePreReview = $derived(
    view !== null && preReview !== null && preReview.base_oid === view.base_oid && preReview.head_oid === view.head_oid
      ? preReview
      : null,
  );
  const approveBlocked = $derived(activePreReview?.recommendation === "deny");
  onDestroy(() => { disposed = true; });
</script>

<section class="attempt-review flex flex-col items-start gap-2" aria-label="Merge review" data-testid="attempt-review">
  {#if landed}
    <!-- The worktree is gone: nothing else here can act on it. -->
    <p role="status" data-testid="attempt-landed">{landed}</p>
  {:else if !view}
    <button class="gp-btn" type="button" onclick={load} disabled={busy} title="Shows whether this run's commits were reviewed, and whether this repository requires that before a merge.">Merge review</button>
  {:else}
    <p>{reviewSummary(view)}</p>
    <div class="actions flex flex-wrap items-center gap-2">
      {#if hasCommits}
        <button class="gp-btn" type="button" onclick={viewDiff} disabled={busy} data-testid="attempt-view-diff" title="Opens what this run committed, against the commit it started from, in the repository view.">View diff ({plural(view.files_changed, "file")})</button>
        {#if view.ended}
          <button
            class="gp-btn"
            type="button"
            onclick={() => void scanPreReview()}
            disabled={busy || scanning}
            data-testid="attempt-pre-review-btn"
            title="Runs a local read-only pre-review scan (devcouncil pr-gate or static diff fallback) on this commit range."
          >
            {scanning ? "Scanning…" : "Run pre-review scan"}
          </button>
        {/if}
      {:else}
        <span data-testid="attempt-no-commits">This run has not committed anything.</span>
      {/if}
      {#if dirty === null || dirty > 0}
        <button class="gp-btn" type="button" onclick={viewUncommitted} disabled={busy} data-testid="attempt-view-uncommitted" title={dirty === null ? "The uncommitted files couldn't be counted." : "Opens the files this run left uncommitted. The review does not cover them."}>Uncommitted files{dirty === null ? "" : ` (${dirty})`}</button>
      {/if}
    </div>
    {#if scanError}
      <div class="gp-notice w-full" data-tone="warn" role="alert" data-testid="attempt-pre-review-error">{scanError}</div>
    {/if}
    {#if activePreReview}
      <div class="w-full rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2 text-micro" data-testid="attempt-pre-review-panel">
        {#if activePreReview.degraded}
          <div class="gp-notice" data-tone="warn" role="alert" data-testid="attempt-pre-review-degraded">
            <span>{activePreReview.degraded_reason || "Pre-review ran in degraded static-diff fallback mode."}</span>
          </div>
        {/if}
        <div class="flex flex-wrap items-center gap-2" data-testid="attempt-pre-review-summary">
          <span
            class="gp-chip"
            data-tone={activePreReview.recommendation === "deny" ? "danger" : activePreReview.degraded || activePreReview.recommendation === "request_changes" ? "warn" : "ok"}
            data-testid="attempt-pre-review-recommendation"
          >
            {activePreReview.degraded ? `degraded · ${activePreReview.recommendation}` : activePreReview.recommendation}
          </span>
          <span class="font-mono text-textMuted" data-testid="attempt-pre-review-counts">
            {activePreReview.counts.critical ?? 0} critical · {activePreReview.counts.error ?? 0} error · {activePreReview.counts.warning ?? 0} warning · {activePreReview.counts.info ?? 0} info
          </span>
        </div>
        {#if activePreReview.findings.length > 0}
          <div class="space-y-1.5" data-testid="attempt-pre-review-findings">
            {#each activePreReview.findings as finding, idx (`${finding.file}:${finding.line}:${idx}`)}
              <div class="rounded-md border border-edgeSoft bg-background/50 px-2 py-1.5 space-y-0.5" data-testid="attempt-pre-review-finding">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="gp-chip" data-tone={finding.severity === "critical" || finding.severity === "error" ? "danger" : finding.severity === "warning" ? "warn" : "neutral"}>
                    {finding.severity}
                  </span>
                  <span class="font-mono text-textMuted">{finding.category}</span>
                  <span class="font-mono text-textPrimary">{finding.file}:{finding.line}</span>
                </div>
                <div class="text-meta text-textPrimary/90">{finding.message}</div>
                {#if finding.suggestion}
                  <div class="text-micro text-textMuted">{finding.suggestion}</div>
                {/if}
              </div>
            {/each}
          </div>
        {:else if !activePreReview.degraded}
          <div class="text-textMuted" data-testid="attempt-pre-review-clean">No findings reported for this range.</div>
        {/if}
      </div>
    {/if}
    {#each notices as notice, idx (`notice:${idx}:${notice}`)}<div class="gp-notice" data-tone="warn" role="alert" data-testid="attempt-diff-notice">{notice}</div>{/each}
    <Toggle checked={view.gate_on === true} disabled={busy || view.gate_on === null} label="Require a review before agent runs are merged in this repository" onchange={(next) => void toggle(next)} />
    {#if view.gate_error}<div class="gp-notice" data-tone="unknown" role="alert">Couldn't check whether reviews are required, so merges of agent runs are refused. {view.gate_error}</div>{/if}
    {#if undecided}
      <textarea class="gp-field gp-field-multi w-full" rows="2" aria-label="Review note" placeholder="Note (required to merge without review)" bind:value={note}></textarea>
      <div class="actions flex flex-wrap items-center gap-2">
        <button
          class="gp-btn"
          data-variant="primary"
          type="button"
          onclick={() => decide("approve")}
          disabled={busy || approveBlocked}
          data-testid="attempt-approve-btn"
          title={approveBlocked ? "Blocked by pre-review: resolve critical or security-error findings before approving." : "Approves exactly this commit range. A later commit needs a new review."}
        >Approve for merge</button>
        <button class="gp-btn" type="button" onclick={() => decide("request_changes")} disabled={busy}>Request changes</button>
        <button class="gp-btn" type="button" onclick={() => decide("deny")} disabled={busy}>Deny</button>
        <button class="gp-btn" type="button" onclick={() => decide("merge_unreviewed")} disabled={busy || !note.trim()} title="Records that this exact range is merged without review, and why.">Merge without review</button>
      </div>
    {/if}
    {#if landable}
      <div class="actions flex flex-wrap items-center gap-2">
        <button class="gp-btn" data-variant="primary" type="button" onclick={land} disabled={busy} data-testid="attempt-land" title="Merges or squashes exactly the approved commit into the main worktree's branch, then removes this worktree and its branch.">Land and clean up</button>
      </div>
    {/if}
    <button class="gp-btn" type="button" onclick={load} disabled={busy}>Refresh review</button>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</section>
