<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import ApprovalRequestCard from "./ApprovalRequestCard.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { MessageSquare } from "@lucide/svelte";
  import { formatDecisionPayload } from "../workbench/formatDecisionPayload";
  import { mergeLoadedPage } from "../workbench/pageMerge";
  import { decisionWrite, decisionQuestions, structuredDecisionAnswer, listAgentDecisions, listPendingDecisions, saveAgentDecision, WorkbenchError, type AgentDecision, type DecisionQuestion, type DecisionWrite, type TaskRun } from "../workbench/client";
  let { run, refreshToken = 0, active = true }: { run: TaskRun; refreshToken?: number; active?: boolean } = $props();
  let rows = $state<AgentDecision[]>([]), total = $state(0), cursor = $state<string | null>(null);
  let loading = $state(false), busy = $state(false), error = $state("");
  let answers = $state<Record<string, string>>({});
  let questions = $state<Record<string, DecisionQuestion[]>>({});
  let structured = $state<Record<string, Record<string, string>>>({});
  let pending = $state<{ source: AgentDecision; input: DecisionWrite } | null>(null);
  let activeDecision = $state<{ id: string; choice: "allow" | "deny" } | null>(null);
  // Set once a "Load more" page has landed, so a head refresh keeps that cursor.
  let pagedBeyond = false;
  let disposed = false;
  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }
  const labels = {
    pending: "Needs review",
    decided: "Saved",
    dispatching: "Sending",
    resolved: "Confirmed",
    cancelled: "Canceled",
  } as const;
  const statusTones = {
    pending: "warn",
    decided: "info",
    dispatching: "info",
    resolved: "ok",
    cancelled: "neutral",
  } as const;
  async function refresh(more = false) {
    if (loading || busy || pending || disposed || !active) return;
    loading = true;
    try {
      // The store lists a run's requests oldest first, so on a long run the
      // ones waiting now sit pages behind those already answered. The first
      // read leads with what is still pending; paging walks the history.
      const [waiting, page] = await Promise.all([
        more ? null : listPendingDecisions(run.id),
        listAgentDecisions(run.id, more ? cursor ?? undefined : undefined),
      ]);
      if (disposed) return;
      const items = [...(waiting?.items ?? []), ...page.items];
      if (items.some((item) => item.task_id !== run.task_id || item.repository_id !== run.repository_id || item.source_revision !== run.source_revision || item.session_id !== run.session_id)) throw new WorkbenchError("protocol_error", "A request does not belong to this run.");
      const sets = Object.fromEntries(items.map((item) => [item.id, decisionQuestions(item)]));
      // One row per request. A refresh folds the fresh pages into the rows the
      // reader has paged in rather than replacing them. A loaded request that
      // is no longer in the pending list has been answered since and its history
      // page may not be loaded, so it is dropped rather than shown as "Needs
      // review"; with more than a page pending the list cannot prove that.
      rows = mergeLoadedPage(rows, items, { more, dropStale: waiting && !waiting.has_more ? (item) => item.state === "pending" : undefined });
      const kept = new Set(rows.map((item) => item.id));
      questions = Object.fromEntries(Object.entries({ ...questions, ...sets }).filter(([id]) => kept.has(id)));
      if (more) pagedBeyond = true;
      total = page.total; error = "";
      if (more || !pagedBeyond) cursor = page.next_cursor;
    } catch (cause) { if (!disposed) error = failure("load", "agent requests", cause); }
    finally { if (!disposed) loading = false; }
  }
  $effect(() => { void refreshToken; if (active) untrack(() => { void refresh(); }); });
  onDestroy(() => { disposed = true; });
  async function decide(source: AgentDecision, choice: DecisionWrite["decision"]) {
    if (busy || !active) return;
    busy = true;
    activeDecision = { id: source.id, choice: choice === "deny" ? "deny" : "allow" };
    error = "";
    try {
      if (!pending) {
        const answer = choice === "answer" ? questions[source.id]?.length ? structuredDecisionAnswer(source, structured[source.id] ?? {}) : answers[source.id] : undefined;
        pending = { source, input: await decisionWrite(source, choice, answer) };
      }
      if (disposed) return;
      const result = await saveAgentDecision(pending.source, pending.input);
      if (disposed) return;
      rows = rows.map((row) => row.id === result.id ? result : row); pending = null;
    } catch (cause) {
      if (!disposed) {
        error = failure("save", "the decision", cause);
        if (cause instanceof WorkbenchError && !["transport_error", "worker_error", "store_error", "protocol_error", "timeout"].includes(cause.code)) pending = null;
      }
    } finally {
      if (!disposed) {
        busy = false;
        activeDecision = null;
      }
    }
  }
</script>

<section class="agent-decisions gp-card" aria-label="Agent requests">
  <div class="heading"><h4>Agent requests</h4><button class="gp-btn" data-size="sm" type="button" onclick={() => refresh()} disabled={loading || busy || !!pending}>Refresh requests</button></div>
  <p>Decisions apply to the exact request below. Saving a decision does not prove that the provider received it or accept the task.</p>
  <p>{rows.length} shown / {total} requests</p>
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
  {#if pending}<div class="gp-notice" data-tone="unknown" role="status"><span class="min-w-0 flex-1">Couldn't confirm the save. Try again with this exact decision before choosing another.</span><button class="gp-btn shrink-0" data-size="sm" type="button" onclick={() => { if (pending) void decide(pending.source, pending.input.decision); }} disabled={busy}>Try again</button></div>{/if}
  {#if !rows.length && loading}<Skeleton variant="text" count={3} />
  {:else if !rows.length && !error}<EmptyState compact icon={MessageSquare} title="No agent requests" hint="Terminal handoffs ask in the provider’s terminal." />{/if}
  {#each rows as item (item.id)}
    {@const formatted = formatDecisionPayload(item.payload, item.kind)}
    {@const canAct = item.state === "pending" && item.actionable && Date.now() < item.expires_at * 1000}
    {@const hasStructuredQuestions = Boolean(questions[item.id]?.length)}
    {@const questionIncomplete = item.kind === "question" && (hasStructuredQuestions
      ? !questions[item.id].every((q) => structured[item.id]?.[q.id]?.trim())
      : !answers[item.id]?.trim())}
    <ApprovalRequestCard
      title={formatted.title}
      ariaLabel="{item.kind === 'permission' ? 'Permission request' : 'Question'}: {formatted.title}"
      tone={item.state === "pending" ? "warn" : "neutral"}
      statusLabel={labels[item.state]}
      statusTone={statusTones[item.state]}
      copyText={formatted.copyText}
      copyLabel={formatted.kind === "command" ? "Copy command" : "Copy request"}
      actionable={canAct}
      busy={busy || !!pending || !active}
      pendingDecision={activeDecision?.id === item.id ? activeDecision.choice : null}
      allowLabel={item.kind === "question" ? (hasStructuredQuestions ? "Save answers" : "Save answer") : "Allow once"}
      denyLabel="Deny"
      allowDisabled={questionIncomplete}
      onAllow={() => decide(item, item.kind === "question" ? "answer" : "allow_once")}
      onDeny={() => decide(item, "deny")}
    >
      {#if formatted.description}
        <p class="text-meta text-textMuted mb-2">{formatted.description}</p>
      {/if}

      {#if formatted.kind === "command" && formatted.command}
        <pre class="decision-payload font-mono text-meta select-text">{formatted.command}</pre>
      {:else if item.kind !== "question" || !hasStructuredQuestions}
        <pre class="decision-payload font-mono text-meta select-text">{formatted.prettyJson}</pre>
      {/if}

      {#if canAct && item.kind === "question"}
        <div class="question-inputs mt-3">
          {#if hasStructuredQuestions}
            {#each questions[item.id] as question (question.id)}
              <label class="question-field">
                <span class="gp-label">{question.question}</span>
                <textarea
                  class="gp-field gp-field-multi"
                  value={structured[item.id]?.[question.id] ?? ""}
                  oninput={(event) => { structured[item.id] = { ...structured[item.id], [question.id]: event.currentTarget.value }; }}
                  maxlength="4096"
                  rows="3"
                ></textarea>
              </label>
              {#if question.options.length}
                <div class="question-options">
                  {#each question.options as option}
                    <button
                      class="gp-btn"
                      data-size="sm"
                      type="button"
                      title={option.description}
                      onclick={() => { structured[item.id] = { ...structured[item.id], [question.id]: option.label }; }}
                    >
                      {option.label}
                    </button>
                  {/each}
                </div>
              {/if}
            {/each}
          {:else}
            <label class="question-field">
              <span class="gp-label">Answer</span>
              <textarea
                class="gp-field gp-field-multi"
                bind:value={answers[item.id]}
                maxlength="16384"
                rows="3"
              ></textarea>
            </label>
          {/if}
        </div>
      {:else if item.state === "pending" && !canAct}
        <p class="text-meta text-textMuted mt-2">This request expired or its target changed. Return to the provider for a current request.</p>
      {/if}

      {#if item.reason}<p class="text-meta text-textMuted mt-2">{item.reason}</p>{/if}
      {#if item.decision}<p class="text-meta text-textMuted mt-2">Saved response: {item.decision === "allow_once" ? "Allow once" : item.decision === "deny" ? "Deny" : item.answer}</p>{/if}

      {#snippet details()}
        <p>Repository {item.repository_id} · saved task revision {item.source_revision} · policy revision {item.policy_revision}</p>
        <p>Working directory {item.cwd}</p>
        <p>Expires {new Date(item.expires_at * 1000).toLocaleString()}</p>
        <p>Run {item.run_id} · session {item.session_id}</p>
        <p>Provider task {item.provider_thread_id} · turn {item.provider_turn_id} · request {item.protocol_request_id}</p>
        <p>SHA-256 {item.payload_digest}</p>
        <pre class="decision-raw font-mono text-micro select-text" aria-label="Raw request payload">{formatted.raw}</pre>
      {/snippet}
    </ApprovalRequestCard>
  {/each}
  {#if cursor && rows.length >= 180}<p>Showing {rows.length} of {total} requests. The rest are not loaded here.</p>
  {:else if cursor}<button class="gp-btn" type="button" onclick={() => refresh(true)} disabled={loading || busy || !!pending}>Load more requests</button>{/if}
</section>

<style>
  .agent-decisions{margin:12px 0;padding:12px;display:flex;flex-direction:column;gap:8px}
  .heading{display:flex;align-items:center;justify-content:space-between;gap:8px}
  h4{margin:0}
  p{margin:0;color:rgb(var(--c-text-muted));line-height:1.5;overflow-wrap:anywhere}
  .decision-payload,.decision-raw{margin:0;padding:8px 10px;border-radius:var(--gp-r-sm);background:rgb(var(--c-bg) / 0.65);border:1px solid var(--gp-edge);white-space:pre-wrap;overflow-wrap:anywhere;max-height:14rem;overflow:auto}
  .question-inputs{display:flex;flex-direction:column;gap:8px}
  .question-field{display:grid;gap:6px}
  .question-options{display:flex;flex-wrap:wrap;gap:6px}
  textarea{font:inherit;width:100%}
</style>
