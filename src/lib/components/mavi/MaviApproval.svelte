<script lang="ts">
  /**
   * One permission request, answered in place. What the agent wants to run is
   * shown in full before the answer: the command, the URL, or for an edit
   * the change itself (built from the request's own input). The host echoes
   * that same input back when allowed, so what is shown is what runs.
   *
   * Wraps `ApprovalRequestCard.svelte` for shared keyboard guards, warning
   * header, copy action, and denial note handling, and adds an inline
   * time-boxed capability grant menu (`Allow for…`) on local repositories.
   */
  import { ChevronDown, Clock } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import { hunksFromInput } from "../../mavi/changes";
  import { describeTool, isEditTool } from "../../mavi/rows";
  import {
    INLINE_GRANT_DURATIONS,
    deriveMaviGrantScope,
    type InlineGrantDuration,
  } from "../../mavi/grantScope";
  import { createCapabilityGrant } from "../../harness/policySimulator";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import ApprovalRequestCard from "../ApprovalRequestCard.svelte";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    tool,
    root,
    onAnswer,
    compact = false,
    bypass = false,
    remote = false,
  }: {
    tool: ToolItem;
    root: string | null;
    onAnswer: (decision: "allow" | "deny", message?: string) => Promise<void>;
    compact?: boolean;
    /** The thread runs in Bypass, so this request came from a check Bypass does not switch off. */
    bypass?: boolean;
    /** Remote SSH threads cannot enforce Waylode's local command gate, so inline grants are hidden. */
    remote?: boolean;
  } = $props();

  let cardRef: ApprovalRequestCard | undefined = $state();
  let busy = $state(false);
  let pendingDecision = $state<"allow" | "deny" | null>(null);
  let denying = $state(false);
  let note = $state("");
  let error = $state<string | null>(null);
  let grantMenuOpen = $state(false);

  let hunks = $derived(isEditTool(tool.name) ? hunksFromInput(tool) : []);
  let subject = $derived(describeTool(tool, root));
  let command = $derived(tool.name === "Bash" && typeof tool.input.command === "string" ? tool.input.command : null);
  let why = $derived(
    tool.name === "Bash" && typeof tool.input.description === "string" ? tool.input.description : null,
  );
  let title = $derived(
    tool.name === "Bash"
      ? "Run a command?"
      : isEditTool(tool.name)
        ? `${tool.name === "Write" ? "Write" : "Edit"} ${subject}?`
        : `Use ${tool.name}?`,
  );
  let derivedScope = $derived(
    !remote && tool.approval?.hiddenBytes === undefined ? deriveMaviGrantScope(tool, root) : null,
  );
  let canInlineGrant = $derived(Boolean(!remote && root && derivedScope));

  $effect(() => {
    if (denying && grantMenuOpen) grantMenuOpen = false;
  });

  async function answer(decision: "allow" | "deny", message?: string) {
    if (busy) return;
    busy = true;
    pendingDecision = decision;
    error = null;
    try {
      await onAnswer(decision, decision === "deny" ? (message ?? note) : undefined);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      pendingDecision = null;
    }
  }

  async function allowWithGrant(duration: InlineGrantDuration) {
    if (busy || remote || !root || !derivedScope) return;
    busy = true;
    pendingDecision = "allow";
    error = null;
    try {
      await createCapabilityGrant({
        repoPath: root,
        ttlSecs: duration.ttlSecs,
        pathGlobs: [...derivedScope.pathGlobs],
        argvPrefixes: [...derivedScope.argvPrefixes],
        reason: derivedScope.reason,
        grantedBy: "human",
      });
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      busy = false;
      pendingDecision = null;
      return;
    }

    try {
      await onAnswer("allow");
      grantMenuOpen = false;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      pendingDecision = null;
    }
  }

  /** The keymap's `mavi.approve` / `mavi.deny` actions, answered as the buttons would. */
  function onKeymapAction(rawEvent: Event) {
    if (busy || rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
      rawEvent.preventDefault();
      void answer(denying ? "deny" : "allow");
    } else if (action === "mavi.deny") {
      rawEvent.preventDefault();
      if (!denying) {
        denying = true;
        cardRef?.focusDenyNote();
      } else {
        void answer("deny");
      }
    }
  }

  // Only registers the listener: the handler runs on events, outside this
  // effect, so the state it reads and writes is never tracked here.
  $effect(() => {
    if (typeof window === "undefined") return;
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });
</script>

<ApprovalRequestCard
  bind:this={cardRef}
  {title}
  ariaLabel="Permission request: {tool.name}"
  dataRequest={tool.approval?.requestId}
  subtitle={tool.approval?.reason && tool.approval.reason !== subject ? tool.approval.reason : null}
  copyText={tool.approval?.hiddenBytes === undefined ? command : null}
  copyLabel="Copy command"
  allowDenyNote={true}
  bind:denying
  bind:denyNote={note}
  {busy}
  {pendingDecision}
  {error}
  onAllow={() => answer("allow")}
  onDeny={(denyMessage) => answer("deny", denyMessage)}
>
  {#snippet badges()}
    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}
  {/snippet}

  {#if bypass && tool.name !== "AskUserQuestion"}
    <p class="text-meta text-textMuted mb-2" data-bypass-note>
      This thread is in Bypass, and Claude Code still asked: some of its own safety checks stay on in Bypass. Read it before you allow it.
    </p>
  {/if}
  {#if tool.approval?.hiddenBytes !== undefined}
    <p class="text-meta text-warn">
      This request's input ({tool.approval.hiddenBytes.toLocaleString()} bytes) was too large to show safely. Allowing runs it exactly as the agent sent it; deny it if you can't tell what it does.
    </p>
  {:else if command}
    {#if why}<p class="text-meta text-textMuted mb-2">{why}</p>{/if}
    <pre class="mavi-command font-mono text-meta select-text">{command}</pre>
  {:else if hunks.length}
    <div class="mavi-proposed" class:mavi-proposed-compact={compact}>
      <MaviHunks {hunks} numbered={false} maxLines={compact ? 40 : 200} />
    </div>
  {:else if !isEditTool(tool.name)}
    <pre class="mavi-command font-mono text-meta select-text">{JSON.stringify(tool.input, null, 2).slice(0, 2000)}</pre>
  {/if}

  {#snippet extraActions()}
    {#if canInlineGrant}
      <button
        type="button"
        class="gp-btn"
        disabled={busy}
        aria-expanded={grantMenuOpen}
        aria-haspopup="true"
        data-testid="mavi-allow-for-trigger"
        onclick={() => (grantMenuOpen = !grantMenuOpen)}
        title="Allow this scoped capability for a limited time"
      >
        <Clock size={12} aria-hidden="true" />
        Allow for…
        <ChevronDown size={11} aria-hidden="true" />
      </button>
    {/if}
  {/snippet}

  {#snippet belowActions()}
    {#if canInlineGrant && grantMenuOpen && derivedScope && !denying}
      <div
        class="mavi-grant-menu mt-2.5"
        role="region"
        aria-label="Allow with time-boxed capability grant"
        data-testid="mavi-allow-for-menu"
      >
        <div class="text-meta text-textMuted flex flex-wrap items-center gap-1.5">
          <span>{derivedScope.kindLabel}:</span>
          <code class="mavi-grant-scope font-mono text-textPrimary">{derivedScope.value}</code>
        </div>
        <div class="flex flex-wrap items-center gap-2 mt-2">
          {#each INLINE_GRANT_DURATIONS as duration (duration.ttlSecs)}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="mavi-grant-{duration.ttlSecs}"
              disabled={busy}
              onclick={() => allowWithGrant(duration)}
            >
              Allow for {duration.label}
            </button>
          {/each}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            disabled={busy}
            onclick={() => (grantMenuOpen = false)}
          >
            Cancel
          </button>
        </div>
      </div>
    {/if}
  {/snippet}
</ApprovalRequestCard>

<style>
  .mavi-command {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    white-space: pre-wrap;
    word-break: break-all;
    max-height: 14rem;
    overflow: auto;
  }
  .mavi-proposed {
    max-height: 22rem;
    overflow: auto;
  }
  .mavi-proposed-compact {
    max-height: 9rem;
  }
  .mavi-grant-menu {
    padding: 10px 12px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
  }
  .mavi-grant-scope {
    padding: 1px 6px;
    border-radius: var(--gp-r-xs);
    background: rgb(var(--c-surface));
    border: 1px solid var(--gp-edge-soft);
    word-break: break-all;
  }
</style>
