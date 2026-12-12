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
  import { ShieldAlert, ShieldCheck, ShieldQuestion, Check, X, Copy, LoaderCircle, TriangleAlert } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import type { PolicyStatus, PolicyVerdict } from "../../stores/harnessStore";
  import { verdictDetail } from "../../stores/harnessStore";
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
  let policy = $derived(tool.approval?.policy ?? null);
  let gateFailed = $derived(
    policy !== null && policy.status === "unchecked" && policy.detail_code !== "not_installed",
  );
  let allowBlocked = $derived(policy !== null && (policy.status === "blocked" || gateFailed));

  const POLICY_BADGE_LABEL: Record<PolicyStatus, string> = {
    allowed: "Allowed",
    demoted: "Demoted",
    granted: "Granted",
    widened: "Widened",
    degraded: "Degraded",
    warned: "Warned",
    blocked: "Blocked",
    unchecked: "Unchecked",
  };

  function policyTone(v: PolicyVerdict): "ok" | "accent" | "warn" | "danger" | "neutral" {
    switch (v.status) {
      case "allowed":
        return "ok";
      case "granted":
        return "accent";
      case "demoted":
      case "widened":
      case "degraded":
      case "warned":
        return "warn";
      case "blocked":
        return "danger";
      case "unchecked":
        return v.detail_code === "not_installed" ? "neutral" : "danger";
    }
  }

  function policySummary(v: PolicyVerdict): string {
    if (v.status === "unchecked" && v.detail_code === "not_installed") {
      return "Manvi is not installed. This action was not policy-checked and stays manually answerable.";
    }
    if (v.status === "unchecked") {
      return `Manvi policy gate failed closed${v.detail_code ? ` (${v.detail_code})` : ""}${v.detail ? `: ${v.detail}` : "."}`;
    }
    if (v.status === "warned" && v.rule) {
      return v.reason ? `${v.rule}: ${v.reason}` : `Rule ${v.rule} warned on this action.`;
    }
    return verdictDetail(v);
  }

  async function answer(decision: "allow" | "deny") {
    if (busy) return;
    if (decision === "allow" && allowBlocked) return;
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
    if (event.defaultPrevented || event.isComposing || busy) return;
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
    if (busy || rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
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
  aria-label="Permission request: {tool.name}"
  data-request={tool.approval?.requestId}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="mavi-approval-head flex items-center gap-2 bg-warn/10 text-xs">
    <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    <span class="font-medium text-textPrimary truncate">
      {tool.name === "Bash" ? "Run a command?" : isEditTool(tool.name) ? `${tool.name === "Write" ? "Write" : "Edit"} ${subject}?` : `Use ${tool.name}?`}
    </span>
    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}
    {#if tool.approval?.reason && tool.approval.reason !== subject && !policy}
      <span class="text-meta text-textMuted truncate ml-auto">{tool.approval.reason}</span>
    {/if}
    {#if policy}
      {@const tone = policyTone(policy)}
      <span
        class="gp-chip shrink-0 ml-auto inline-flex items-center gap-1"
        data-tone={tone}
        data-policy-status={policy.status}
        title={policySummary(policy)}
      >
        {#if policy.status === "allowed" || policy.status === "granted"}
          <ShieldCheck size={11} aria-hidden="true" />
        {:else if policy.status === "blocked" || gateFailed}
          <ShieldAlert size={11} aria-hidden="true" />
        {:else}
          <TriangleAlert size={11} aria-hidden="true" />
        {/if}
        <span>{POLICY_BADGE_LABEL[policy.status]}</span>
      </span>
    {/if}
  </header>

  <div class="mavi-approval-body">
    {#if policy}
      <p
        class="text-meta mb-2.5 flex flex-wrap items-center gap-1.5 {policy.status === 'blocked' || gateFailed ? 'text-danger' : policy.status === 'allowed' ? 'text-textMuted' : policy.status === 'unchecked' ? 'text-textMuted' : 'text-warn'}"
        data-policy-summary
      >
        {#if policy.rule}
          <span>Rule</span>
          <code class="font-mono text-micro px-1 py-0.5 rounded bg-surface border border-border text-textPrimary">{policy.rule}</code>
          <span>{policy.reason || policySummary(policy)}</span>
        {:else}
          <span>{policySummary(policy)}</span>
        {/if}
        {#if policy.degraded.length > 0}
          <span class="text-micro text-textMuted">({policy.degraded.join(", ")})</span>
        {/if}
      </p>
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
      {#if denying}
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
          disabled={busy || allowBlocked}
          onclick={() => answer("allow")}
          title={allowBlocked ? "Blocked by Manvi policy" : `Allow (${shortcutTextLabel('⌘↵', $hostPlatform.os)})`}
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
  .mavi-approval:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-approval-head {
    padding: 10px 16px;
    border-bottom: 1px solid rgb(var(--c-warn) / 0.35);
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
