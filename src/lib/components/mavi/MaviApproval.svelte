<script lang="ts">
  /**
   * Compact read-only inline status card for an open permission request or
   * question inside the conversation timeline.
   *
   * All interactive review and modal keyboard triage live in `MaviReviewDrawer`
   * docked above `MaviComposer`. This inline card registers zero `window`
   * listeners and exposes only a "Focus in queue" action.
   */
  import { ArrowDownRight, MessageCircleQuestion, ShieldAlert, ShieldQuestion } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import { ASK_TOOL, parseQuestions } from "../../mavi/questions";
  import { describeTool, isEditTool } from "../../mavi/rows";

  let {
    tool,
    root,
    bypass = false,
    queuePosition = null,
    queueTotal = null,
    onFocusQueue,
  }: {
    tool: ToolItem;
    root: string | null;
    /** The thread runs in Bypass, so this request came from a check Bypass does not switch off. */
    bypass?: boolean;
    /** 1-based FIFO queue position, when known. */
    queuePosition?: number | null;
    /** Total pending items in the pane queue, when known. */
    queueTotal?: number | null;
    /** Focuses this request in the docked MaviReviewDrawer. */
    onFocusQueue?: (requestId: string) => void;
    /** Legacy optional prop kept for backwards type compatibility; inline card is read-only. */
    onAnswer?: (decision: "allow" | "deny", message?: string) => Promise<void>;
    compact?: boolean;
  } = $props();

  let questions = $derived(tool.name === ASK_TOOL ? parseQuestions(tool.input) : null);
  let isQuestion = $derived(questions !== null && questions.length > 0);
  let subject = $derived(describeTool(tool, root));
  let requestId = $derived(tool.approval?.requestId ?? "");
  let hiddenBytes = $derived(tool.approval?.hiddenBytes);
  let grantable = $derived(tool.approval?.grantable !== false);
  let title = $derived.by(() => {
    if (isQuestion && questions?.[0]) {
      return questions[0].question;
    }
    if (tool.name === "Bash") return `Run command: ${subject}`;
    if (isEditTool(tool.name)) return `${tool.name === "Write" ? "Write" : "Edit"} ${subject}`;
    return `Use ${tool.name}: ${subject}`;
  });
</script>

<section
  class="mavi-approval mavi-approval-inline gp-card overflow-hidden"
  class:mavi-approval-question={isQuestion}
  class:mavi-approval-danger={!isQuestion && (!grantable || hiddenBytes !== undefined)}
  aria-label={isQuestion ? "Pending question in queue" : `Pending permission request: ${tool.name}`}
  data-request={requestId}
  data-testid="mavi-inline-approval-status"
  data-readonly="true"
>
  <div class="mavi-approval-inline-row flex items-center gap-2 text-xs">
    {#if isQuestion}
      <MessageCircleQuestion size={14} class="text-info shrink-0" aria-hidden="true" />
    {:else if !grantable || hiddenBytes !== undefined}
      <ShieldAlert size={14} class="text-danger shrink-0" aria-hidden="true" />
    {:else}
      <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    {/if}

    <span class="font-medium text-textPrimary truncate min-w-0 flex-1">{title}</span>

    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}

    <span class="gp-chip shrink-0 font-mono" data-tone={isQuestion ? "info" : "warn"}>
      {#if queuePosition !== null && queueTotal !== null}
        Queued {queuePosition} of {queueTotal}
      {:else}
        Pending review
      {/if}
    </span>

    {#if onFocusQueue && requestId}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-focus-in-queue"
        onclick={() => onFocusQueue(requestId)}
      >
        <ArrowDownRight size={12} aria-hidden="true" />
        Focus in queue
      </button>
    {/if}
  </div>

  {#if bypass && tool.name !== ASK_TOOL}
    <p class="mavi-approval-inline-note text-meta text-textMuted" data-bypass-note>
      This thread is in Bypass, and Claude Code still asked: some of its own safety checks stay on in Bypass. Review it in the queue before allowing.
    </p>
  {/if}
</section>

<style>
  .mavi-approval {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-approval-question {
    border-color: rgb(var(--c-info) / 0.65);
  }
  .mavi-approval-danger {
    border-color: rgb(var(--c-danger) / 0.65);
  }
  .mavi-approval-inline-row {
    padding: 8px 12px;
    background: rgb(var(--c-warn) / 0.08);
  }
  .mavi-approval-question .mavi-approval-inline-row {
    background: rgb(var(--c-info) / 0.08);
  }
  .mavi-approval-danger .mavi-approval-inline-row {
    background: rgb(var(--c-danger) / 0.08);
  }
  .mavi-approval-inline-note {
    padding: 6px 12px 8px;
    margin: 0;
    border-top: 1px solid rgb(var(--c-warn) / 0.35);
  }
</style>
