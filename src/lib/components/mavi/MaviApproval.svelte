<script lang="ts">
  /**
   * One permission request, answered in place. What the agent wants to run is
   * shown in full before the answer: the command, the URL, or for an edit
   * the change itself (built from the request's own input). The host echoes
   * that same input back when allowed, so what is shown is what runs.
   *
   * Answers are buttons only, with no single-key shortcut: a reader who lands
   * on the card and starts typing must never allow a command by accident.
   * The card can take focus (the composer's "Review" moves it here) so a
   * screen reader starts at the request, but focus alone answers nothing.
   */
  import { onDestroy, tick } from "svelte";
  import { ShieldQuestion, ShieldAlert, ShieldCheck, ShieldOff, Check, X, Copy, LoaderCircle } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import type { PolicyStatus } from "../../stores/harnessStore";
  import { hunksFromInput } from "../../mavi/changes";
  import { describeTool, isEditTool } from "../../mavi/rows";
  import { createCopyFlash } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    tool,
    root,
    onAnswer,
    compact = false,
    bypass = false,
  }: {
    tool: ToolItem;
    root: string | null;
    onAnswer: (decision: "allow" | "deny", message?: string) => Promise<void>;
    compact?: boolean;
    /** The thread runs in Bypass, so this request came from a check Bypass does not switch off. */
    bypass?: boolean;
  } = $props();

  let busy = $state(false);
  let pendingDecision = $state<"allow" | "deny" | null>(null);
  let denying = $state(false);
  let note = $state("");
  let error = $state<string | null>(null);
  let copied = $state(false);
  let denyNoteEl: HTMLTextAreaElement | undefined = $state();
  const commandCopy = createCopyFlash((value) => (copied = value), 1600);

  onDestroy(commandCopy.dispose);

  let hunks = $derived(isEditTool(tool.name) ? hunksFromInput(tool) : []);
  let subject = $derived(describeTool(tool, root));
  let command = $derived(tool.name === "Bash" && typeof tool.input.command === "string" ? tool.input.command : null);
  let why = $derived(
    tool.name === "Bash" && typeof tool.input.description === "string" ? tool.input.description : null,
  );

  const VERDICT_META: Record<
    PolicyStatus,
    { label: string; tone: "ok" | "warn" | "danger" | "accent" | "neutral" }
  > = {
    allowed: { label: "Allowed", tone: "ok" },
    demoted: { label: "Demoted", tone: "warn" },
    granted: { label: "Granted", tone: "accent" },
    widened: { label: "Widened", tone: "warn" },
    degraded: { label: "Degraded", tone: "warn" },
    warned: { label: "Warned", tone: "warn" },
    blocked: { label: "Blocked", tone: "danger" },
    unchecked: { label: "Unchecked", tone: "neutral" },
  };

  let verdict = $derived(tool.approval?.policyVerdict ?? null);
  let verdictMeta = $derived(verdict ? VERDICT_META[verdict.status] : null);
  let gateFailed = $derived(tool.approval?.gateFailed === true);
  let autoDenied = $derived(tool.approval?.autoDenied === true);
  let isBlocked = $derived(verdict?.status === "blocked" || gateFailed);
  let allowForbidden = $derived(isBlocked || autoDenied);
  let verdictSummary = $derived.by(() => {
    if (!verdict) return null;
    if (verdict.status === "blocked") {
      return verdict.reason || verdict.detail || "Blocked by Manvi policy.";
    }
    if (gateFailed) {
      return verdict.detail || "Manvi policy check did not complete; execution is blocked.";
    }
    if (verdict.status === "unchecked") {
      return verdict.detail || "Manvi is not installed; review manually before allowing.";
    }
    if (verdict.status === "demoted") {
      return verdict.demoted || verdict.reason || "Demoted to manual review.";
    }
    if (verdict.status === "granted") {
      return verdict.grant_id
        ? `Cleared by grant ${verdict.grant_id}${verdict.granted_by ? ` (${verdict.granted_by})` : ""}.`
        : verdict.reason || "Cleared by capability grant.";
    }
    if (verdict.status === "widened") {
      return verdict.widened || verdict.reason || "Authorized by widened task scope.";
    }
    if (verdict.status === "degraded") {
      return verdict.degraded.length > 0
        ? `Some checks did not run: ${verdict.degraded.join(", ")}.`
        : verdict.detail || "Policy check ran in degraded mode.";
    }
    if (verdict.status === "warned") {
      return verdict.reason || verdict.detail || "Policy warning raised.";
    }
    return verdict.reason || null;
  });

  async function answer(decision: "allow" | "deny") {
    if (busy) return;
    if (decision === "allow" && allowForbidden) return;
    if (autoDenied) return;
    busy = true;
    pendingDecision = decision;
    error = null;
    try {
      await onAnswer(decision, decision === "deny" ? note : undefined);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      pendingDecision = null;
    }
  }

  async function copyCommand() {
    if (!command) return;
    await commandCopy.copy(command);
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || busy || autoDenied) return;
    if (event.key === "Escape" && denying) {
      event.preventDefault();
      event.stopPropagation();
      denying = false;
      return;
    }
    const mod = event.metaKey || event.ctrlKey;
    if (!mod || event.altKey || event.shiftKey) return;
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      if (!denying && allowForbidden) return;
      void answer(denying ? "deny" : "allow");
      return;
    }
    if (event.key === "Backspace" || event.key === "Delete") {
      event.preventDefault();
      event.stopPropagation();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
      } else {
        void answer("deny");
      }
    }
  }

  /** The keymap's `mavi.approve` / `mavi.deny` actions, answered as the buttons would. */
  function onKeymapAction(rawEvent: Event) {
    if (busy || autoDenied || rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
      if (!denying && allowForbidden) return;
      rawEvent.preventDefault();
      void answer(denying ? "deny" : "allow");
    } else if (action === "mavi.deny") {
      rawEvent.preventDefault();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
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

<!-- Justified: Cmd/Ctrl+Enter, Cmd/Ctrl+Backspace and Escape on the card are
     shortcuts for its Allow / Deny buttons, which stay the keyboard route; the
     card takes focus only programmatically (tabindex -1, the composer's Review). -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  class="mavi-approval gp-card overflow-hidden"
  class:mavi-approval-blocked={isBlocked}
  aria-label="Permission request: {tool.name}"
  data-request={tool.approval?.requestId}
  data-policy-status={verdict?.status ?? ""}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header
    class="mavi-approval-head flex items-center gap-2 text-xs"
    class:bg-danger-tint={isBlocked}
    class:bg-warn-tint={!isBlocked}
  >
    {#if isBlocked}
      <ShieldOff size={14} class="text-danger shrink-0" aria-hidden="true" />
    {:else if verdict?.status === "allowed" || verdict?.status === "granted"}
      <ShieldCheck size={14} class="text-ok shrink-0" aria-hidden="true" />
    {:else if verdict}
      <ShieldAlert size={14} class="text-warn shrink-0" aria-hidden="true" />
    {:else}
      <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    {/if}
    <span class="font-medium text-textPrimary truncate">
      {tool.name === "Bash" ? "Run a command?" : isEditTool(tool.name) ? `${tool.name === "Write" ? "Write" : "Edit"} ${subject}?` : `Use ${tool.name}?`}
    </span>
    {#if verdictMeta}
      <span
        class="gp-chip shrink-0"
        data-tone={verdictMeta.tone}
        data-testid="mavi-policy-badge"
        title={verdict?.rule ? `Manvi rule: ${verdict.rule}` : `Manvi policy: ${verdictMeta.label}`}
      >
        {verdictMeta.label}
      </span>
    {/if}
    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}
    {#if tool.approval?.reason && tool.approval.reason !== subject}
      <span class="text-meta text-textMuted truncate ml-auto">{tool.approval.reason}</span>
    {/if}
  </header>

  <div class="mavi-approval-body">
    {#if verdict && (verdict.rule || verdictSummary)}
      <div
        class="mavi-policy-banner flex flex-col gap-1 mb-2.5 text-meta"
        class:mavi-policy-banner-danger={isBlocked}
        data-testid="mavi-policy-detail"
      >
        <div class="flex flex-wrap items-center gap-1.5">
          {#if verdict.rule}
            <span class="font-mono text-micro font-medium text-textPrimary">{verdict.rule}</span>
          {/if}
          {#if verdict.severity}
            <span class="text-micro text-textMuted">· {verdict.severity}</span>
          {/if}
          {#if verdict.task_id}
            <span class="text-micro font-mono text-textMuted">· {verdict.task_id}</span>
          {/if}
        </div>
        {#if verdictSummary}
          <p class={isBlocked ? "text-danger" : "text-textMuted"}>{verdictSummary}</p>
        {/if}
      </div>
    {/if}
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
      <div class="relative">
        <pre class="mavi-command mavi-command-bash font-mono text-meta select-text">{command}</pre>
        <span class="mavi-copy-anchor">
          <button
            type="button"
            class="gp-icon-btn bg-surface/90"
            data-size="sm"
            aria-label={copied ? "Copied command" : "Copy command"}
            title={copied ? "Copied" : "Copy command"}
            onclick={copyCommand}
          >
            {#if copied}
              <Check size={12} class="text-ok" aria-hidden="true" />
            {:else}
              <Copy size={12} aria-hidden="true" />
            {/if}
          </button>
        </span>
      </div>
    {:else if hunks.length}
      <div class="mavi-proposed" class:mavi-proposed-compact={compact}>
        <MaviHunks {hunks} numbered={false} maxLines={compact ? 40 : 200} />
      </div>
    {:else if !isEditTool(tool.name)}
      <pre class="mavi-command font-mono text-meta select-text">{JSON.stringify(tool.input, null, 2).slice(0, 2000)}</pre>
    {/if}

    {#if denying}
      <label class="block mt-3">
        <span class="gp-label">Tell the agent why (optional)</span>
        <textarea
          bind:this={denyNoteEl}
          class="gp-field gp-field-multi w-full mt-1.5"
          rows="2"
          bind:value={note}
          placeholder="Not that file; edit the test instead"
        ></textarea>
      </label>
    {/if}

    <footer class="flex items-center gap-2 mt-3.5">
      {#if autoDenied}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          disabled
          data-testid="mavi-allow-btn"
          title="Blocked by Manvi policy"
        >
          <Check size={12} aria-hidden="true" />
          Allow
        </button>
        <span class="gp-chip" data-tone="danger">Auto-denied by Manvi policy</span>
      {:else if denying}
        <button class="gp-btn" data-variant="danger" disabled={busy} onclick={() => answer("deny")} title="Confirm deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          {#if busy && pendingDecision === "deny"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <X size={12} aria-hidden="true" />
          {/if}
          Deny
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
        <button class="gp-btn" data-variant="ghost" disabled={busy} onclick={() => (denying = false)}>Back</button>
      {:else}
        <button
          class="gp-btn"
          data-variant="primary"
          disabled={busy || allowForbidden}
          data-testid="mavi-allow-btn"
          onclick={() => answer("allow")}
          title={allowForbidden ? "Blocked by Manvi policy" : `Allow (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`}
        >
          {#if busy && pendingDecision === "allow"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <Check size={12} aria-hidden="true" />
          {/if}
          Allow
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘↵", $hostPlatform.os)}</span>
        </button>
        <button class="gp-btn" disabled={busy} onclick={() => { denying = true; void tick().then(() => denyNoteEl?.focus()); }} title="Deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          Deny
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
      {/if}
      {#if error}<span class="text-meta text-danger" role="alert">{error}</span>{/if}
    </footer>
  </div>
</section>

<style>
  .mavi-approval {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-approval-blocked {
    border-color: rgb(var(--c-danger) / 0.65);
  }
  .mavi-approval:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-approval-head {
    padding: 10px 16px;
    border-bottom: 1px solid rgb(var(--c-warn) / 0.35);
  }
  .bg-warn-tint {
    background: rgb(var(--c-warn) / 0.1);
  }
  .bg-danger-tint {
    background: rgb(var(--c-danger) / 0.12);
    border-bottom-color: rgb(var(--c-danger) / 0.35);
  }
  .mavi-policy-banner {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-surface) / 0.6);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-policy-banner-danger {
    background: rgb(var(--c-danger) / 0.08);
    border-color: rgb(var(--c-danger) / 0.35);
  }
  .mavi-approval-body {
    padding: 14px 16px;
  }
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
  .mavi-command-bash {
    padding-right: 36px;
  }
  .mavi-copy-anchor {
    position: absolute;
    top: 4px;
    right: 4px;
  }
  .mavi-proposed {
    max-height: 22rem;
    overflow: auto;
  }
  .mavi-proposed-compact {
    max-height: 9rem;
  }
</style>
