<script lang="ts">
  import { onDestroy } from "svelte";
  import type { TaskRun } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import Toggle from "./Toggle.svelte";
  import {
    readAttemptReview,
    recordAttemptReview,
    reviewSummary,
    runAttemptByokPreReview,
    runAttemptPreReviewScan,
    setReviewGate,
    type AttemptReview,
    type ReviewDecision,
  } from "../workbench/attemptReview";
  import type { PreReviewFinding, PreReviewReport } from "../github/types";
  import { invoke } from "../ipc/invoke";
  import type { AiStatus } from "../stores/harnessStore";
  import { attemptDirtyFiles, mergeAttemptWorktree, openAttemptDiff, reviewAttemptUncommitted, type AttemptDiffOpening } from "../workbench/attemptWorktree";
  import { plural } from "../format";
  import { diagnostics, formatDiagnosticFailure } from "../diagnostics/diagnostics";
  /** `onlanded` is told once the worktree is gone, so the page around this can stop offering it. */
  let { run, onlanded }: { run: TaskRun; onlanded?: () => void } = $props();
  let view = $state<AttemptReview | null>(null), note = $state(""), busy = $state(false), error = $state("");
  /** Files the checkout holds uncommitted: null when they could not be counted, which is not "none". */
  let dirty = $state<number | null>(null);
  let opening = $state<AttemptDiffOpening | null>(null);
  let landed = $state("");
  let preReview = $state<PreReviewReport | null>(null);
  let preReviewBusy = $state(false);
  let byokConfigured = $state(false);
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
    const ai = await invoke<AiStatus>("cmd_ai_status", {}).catch(() => null);
    if (!disposed) {
      dirty = count;
      byokConfigured = ai?.ready === true;
    }
    return next;
  }
  const load = () => step(read, { verb: "read", object: "the merge review" });
  async function runTier1PreReview() {
    const current = view;
    if (!current || preReviewBusy) return;
    preReviewBusy = true;
    error = "";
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
      if (!disposed) error = failure("run", "the deterministic pre-review", cause);
    } finally {
      if (!disposed) preReviewBusy = false;
    }
  }
  async function runTier2ByokPreReview() {
    const current = view;
    if (!current || preReviewBusy) return;
    preReviewBusy = true;
    error = "";
    try {
      const report = await runAttemptByokPreReview({
        branch: current.branch,
        base_oid: current.base_oid,
        head_oid: current.head_oid,
        diff_text: "",
        repo_path: run.cwd,
      });
      if (!disposed) preReview = report;
    } catch (cause) {
      if (!disposed) error = failure("run", "the read-only AI pre-review", cause);
    } finally {
      if (!disposed) preReviewBusy = false;
    }
  }
  function findingSourceLabel(source: PreReviewFinding["source"]): string {
    if (source === "byok_inspect") return "byok_inspect";
    return `deterministic · ${source}`;
  }
  function decide(decision: ReviewDecision) {
    return step(async () => { const next = await recordAttemptReview(run.id, decision, note, preReview); note = ""; return next; }, { verb: "record", object: "the review decision" });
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
  const approveBlocked = $derived(preReview?.recommendation === "deny");
  // A notice belongs to the range it was made for; a refresh that moved the head retires it.
  const notices = $derived(view !== null && opening !== null && opening.to === view.head_oid && opening.from === view.base_oid ? opening.notices : []);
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
      {:else}
        <span data-testid="attempt-no-commits">This run has not committed anything.</span>
      {/if}
      {#if dirty === null || dirty > 0}
        <button class="gp-btn" type="button" onclick={viewUncommitted} disabled={busy} data-testid="attempt-view-uncommitted" title={dirty === null ? "The uncommitted files couldn't be counted." : "Opens the files this run left uncommitted. The review does not cover them."}>Uncommitted files{dirty === null ? "" : ` (${dirty})`}</button>
      {/if}
    </div>
    {#if hasCommits}
      <div class="w-full rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2" data-testid="attempt-pre-review">
        <div class="flex flex-wrap items-center gap-2">
          <span class="text-meta font-medium text-textPrimary">Pre-review (inspect · read-only)</span>
          <button
            class="gp-btn"
            data-size="sm"
            type="button"
            onclick={() => void runTier1PreReview()}
            disabled={busy || preReviewBusy}
            data-testid="attempt-pre-review-scan-btn"
          >
            {preReviewBusy ? "Scanning…" : "Run pre-review"}
          </button>
          <button
            class="gp-btn"
            data-size="sm"
            type="button"
            onclick={() => void runTier2ByokPreReview()}
            disabled={busy || preReviewBusy || !byokConfigured}
            title={byokConfigured
              ? "Run optional read-only AI pre-review using your local or BYOK model"
              : "Configure a local or BYOK model in Settings to enable read-only AI pre-review"}
            data-testid="attempt-pre-review-byok-btn"
          >
            {preReviewBusy ? "Inspecting…" : "Run AI pre-review (read-only)"}
          </button>
        </div>
        {#if !byokConfigured && !preReview}
          <p class="text-micro text-textMuted" data-testid="attempt-byok-unconfigured">
            No local or BYOK model configured — deterministic pre-review runs offline with zero model calls.
          </p>
        {/if}
        {#if preReview}
          <div class="flex flex-wrap items-center gap-1.5 text-micro">
            <span
              class="gp-chip"
              data-tone={preReview.recommendation === "deny" ? "danger" : preReview.recommendation === "request_changes" ? "warn" : "ok"}
              data-testid="attempt-pre-review-recommendation"
            >
              {preReview.recommendation}
            </span>
            {#if preReview.byok_backend}
              <span class="gp-chip font-mono" data-tone="neutral">{preReview.byok_backend}</span>
            {/if}
            <span class="text-textMuted">{preReview.findings.length} finding{preReview.findings.length === 1 ? "" : "s"}</span>
          </div>
          {#if preReview.degraded && preReview.degraded_reason}
            <div class="gp-notice" data-tone="warn" role="alert" data-testid="attempt-pre-review-degraded">
              <span>{preReview.degraded_reason}</span>
            </div>
          {/if}
          {#if preReview.byok_degraded && preReview.byok_degraded_reason}
            <div class="gp-notice" data-tone="warn" role="alert" data-testid="attempt-pre-review-byok-degraded">
              <span>AI pre-review degraded: {preReview.byok_degraded_reason}</span>
            </div>
          {/if}
          {#if preReview.findings.length > 0}
            <div class="space-y-1.5" data-testid="attempt-pre-review-findings">
              {#each preReview.findings as finding, idx (`${finding.source}:${finding.file}:${finding.line}:${idx}`)}
                <div class="rounded-md border border-edgeSoft bg-background/50 px-2 py-1.5 text-micro space-y-0.5" data-testid="attempt-pre-review-finding">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="gp-chip" data-tone={finding.severity === "critical" || finding.severity === "error" ? "danger" : finding.severity === "warning" ? "warn" : "neutral"}>
                      {finding.severity}
                    </span>
                    <span class="gp-chip font-mono" data-tone={finding.source === "byok_inspect" ? "accent" : "neutral"}>
                      {findingSourceLabel(finding.source)}
                    </span>
                    <span class="font-mono text-textPrimary">{finding.file}:{finding.line}</span>
                  </div>
                  <div class="text-meta text-textPrimary/90">{finding.message}</div>
                </div>
              {/each}
            </div>
          {/if}
        {/if}
      </div>
    {/if}
    {#each notices as notice, idx (`${idx}:${notice}`)}<div class="gp-notice" data-tone="warn" role="alert" data-testid="attempt-diff-notice">{notice}</div>{/each}
    <Toggle checked={view.gate_on === true} disabled={busy || view.gate_on === null} label="Require a review before agent runs are merged in this repository" onchange={(next) => void toggle(next)} />
    {#if view.gate_error}<div class="gp-notice" data-tone="unknown" role="alert">Couldn't check whether reviews are required, so merges of agent runs are refused. {view.gate_error}</div>{/if}
    {#if undecided}
      <textarea class="gp-field gp-field-multi w-full" rows="2" aria-label="Review note" placeholder="Note (required to merge without review)" bind:value={note}></textarea>
      <div class="actions flex flex-wrap items-center gap-2">
        <button class="gp-btn" data-variant="primary" type="button" onclick={() => decide("approve")} disabled={busy || approveBlocked} title={approveBlocked ? "Blocked by pre-review critical or security-error findings." : "Approves exactly this commit range. A later commit needs a new review."}>Approve for merge</button>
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
