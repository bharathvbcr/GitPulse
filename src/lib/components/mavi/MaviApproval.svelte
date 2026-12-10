<script lang="ts">
  /**
   * One permission request, answered in place. What the agent wants to run is
   * shown in full before the answer: the canonical command, the URL, or for an
   * edit the change itself (built from the request's own input). The host
   * echoes that same input back when allowed, so what is shown is what runs.
   *
   * Oversized (>1 MiB) or redacted payloads are never blindly one-click
   * approved: the user must open the host-backed payload inspector and complete
   * an explicit secondary confirmation before `Allow` (click or shortcut) is
   * enabled. High-risk or policy-blocked payloads enforce the same safeguard.
   *
   * Answers are buttons only, with no single-key shortcut: a reader who lands
   * on the card and starts typing must never allow a command by accident.
   * The card can take focus (the composer's "Review" moves it here) so a
   * screen reader starts at the request, but focus alone answers nothing.
   */
  import { onDestroy, tick } from "svelte";
  import {
    ShieldQuestion,
    ShieldAlert,
    ShieldCheck,
    Check,
    X,
    Copy,
    LoaderCircle,
    FileSearch,
    ChevronLeft,
    ChevronRight,
  } from "@lucide/svelte";
  import type { ApprovalRiskVerdict, MaviRequestPayloadPage, ToolItem } from "../../mavi/types";
  import { hunksFromInput } from "../../mavi/changes";
  import { describeTool, isEditTool } from "../../mavi/rows";
  import { createCopyFlash } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import MaviHunks from "./MaviHunks.svelte";
  import Checkbox from "../Checkbox.svelte";

  const INSPECTOR_PAGE_BYTES = 16 * 1024;

  let {
    tool,
    root,
    onAnswer,
    onInspect,
    compact = false,
    bypass = false,
  }: {
    tool: ToolItem;
    root: string | null;
    onAnswer: (decision: "allow" | "deny", message?: string) => Promise<void>;
    onInspect?: (offset?: number, limit?: number) => Promise<MaviRequestPayloadPage>;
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

  // Host-backed payload inspector state.
  let inspectorOpen = $state(false);
  let inspected = $state(false);
  let secondaryConfirmed = $state(false);
  let inspectorLoading = $state(false);
  let inspectorError = $state<string | null>(null);
  let inspectorPage = $state<MaviRequestPayloadPage | null>(null);
  let pageOffsets = $state<number[]>([0]);
  let pageIndex = $state(0);

  const commandCopy = createCopyFlash((value) => (copied = value), 1600);

  onDestroy(commandCopy.dispose);

  let canonical = $derived(tool.approval?.canonical ?? null);
  let riskVerdict = $derived<ApprovalRiskVerdict | null>(
    inspectorPage?.riskVerdict ?? canonical?.riskVerdict ?? null,
  );
  let isHidden = $derived(
    tool.approval?.hiddenBytes !== undefined || Boolean(canonical?.hiddenReason),
  );
  let hiddenBytes = $derived(
    tool.approval?.hiddenBytes ?? (canonical?.hiddenReason ? canonical.totalBytes : undefined),
  );
  let isHighRisk = $derived(
    Boolean(
      riskVerdict &&
        (riskVerdict.highRisk ||
          riskVerdict.blocks ||
          riskVerdict.status === "blocked" ||
          riskVerdict.status === "warned"),
    ),
  );
  let requiresInspection = $derived(isHidden || isHighRisk);
  let allowLocked = $derived(requiresInspection && (!inspected || !secondaryConfirmed));

  let hunks = $derived(isEditTool(tool.name) ? hunksFromInput(tool) : []);
  let subject = $derived(describeTool(tool, root));
  let command = $derived(
    canonical?.command ??
      (tool.name === "Bash" && typeof tool.input.command === "string" ? tool.input.command : null),
  );
  let why = $derived(
    tool.name === "Bash" && typeof tool.input.description === "string" ? tool.input.description : null,
  );
  let fullInputJson = $derived(JSON.stringify(tool.input, null, 2));

  function riskBadgeMeta(verdict: ApprovalRiskVerdict): { label: string; tone: "ok" | "warn" | "danger" | "neutral" } {
    switch (verdict.status) {
      case "blocked":
        return { label: "Policy blocked", tone: "danger" };
      case "warned":
        return { label: "Policy warning", tone: "warn" };
      case "degraded":
        return { label: "Policy degraded", tone: "warn" };
      case "demoted":
        return { label: "Policy demoted", tone: "warn" };
      case "widened":
        return { label: "Scope widened", tone: "warn" };
      case "granted":
        return { label: "Policy granted", tone: "ok" };
      case "allowed":
        return { label: "Policy checked", tone: "ok" };
      case "unchecked":
      default:
        return { label: verdict.highRisk ? "High risk" : "Unchecked", tone: verdict.highRisk ? "warn" : "neutral" };
    }
  }

  async function loadInspectorPage(offset: number, pushHistory = false) {
    inspectorOpen = true;
    inspectorError = null;
    if (!onInspect) {
      inspected = true;
      return;
    }
    inspectorLoading = true;
    try {
      const page = await onInspect(offset, INSPECTOR_PAGE_BYTES);
      inspectorPage = page;
      inspected = true;
      if (pushHistory) {
        pageOffsets = [...pageOffsets.slice(0, pageIndex + 1), page.offset];
        pageIndex = pageOffsets.length - 1;
      }
    } catch (e) {
      inspectorError = e instanceof Error ? e.message : String(e);
    } finally {
      inspectorLoading = false;
    }
  }

  async function openInspector() {
    if (inspectorOpen && inspectorPage) {
      inspected = true;
      return;
    }
    pageOffsets = [0];
    pageIndex = 0;
    await loadInspectorPage(0, false);
  }

  async function nextInspectorPage() {
    if (!inspectorPage?.hasMore || inspectorPage.nextOffset === null || inspectorLoading) return;
    await loadInspectorPage(inspectorPage.nextOffset, true);
  }

  async function prevInspectorPage() {
    if (pageIndex <= 0 || inspectorLoading) return;
    const prevIdx = pageIndex - 1;
    const prevOffset = pageOffsets[prevIdx] ?? 0;
    pageIndex = prevIdx;
    await loadInspectorPage(prevOffset, false);
  }

  async function answer(decision: "allow" | "deny") {
    if (busy) return;
    if (decision === "allow" && allowLocked) {
      if (!inspected) {
        await openInspector();
        error = "Inspect the payload and complete the secondary confirmation before allowing.";
      } else {
        error = "Confirm the secondary review checkbox before allowing this request.";
      }
      return;
    }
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
  data-requires-inspection={requiresInspection ? "true" : "false"}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="mavi-approval-head flex items-center gap-2 bg-warn/10 text-xs flex-wrap">
    {#if isHighRisk}
      <ShieldAlert size={14} class="text-danger shrink-0" aria-hidden="true" />
    {:else if riskVerdict?.status === "allowed"}
      <ShieldCheck size={14} class="text-ok shrink-0" aria-hidden="true" />
    {:else}
      <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    {/if}
    <span class="font-medium text-textPrimary truncate">
      {tool.name === "Bash" ? "Run a command?" : isEditTool(tool.name) ? `${tool.name === "Write" ? "Write" : "Edit"} ${subject}?` : `Use ${tool.name}?`}
    </span>
    {#if riskVerdict}
      {@const badge = riskBadgeMeta(riskVerdict)}
      <span
        class="gp-chip shrink-0"
        data-tone={badge.tone}
        data-risk-badge
        data-verdict-status={riskVerdict.status}
        title={riskVerdict.reason || riskVerdict.detail || badge.label}
      >
        {badge.label}
      </span>
    {/if}
    {#if canonical?.redacted}
      <span class="gp-chip shrink-0" data-tone="warn" data-redacted-badge title="Secrets were redacted from this payload preview">
        Redacted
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
    {#if bypass && tool.name !== "AskUserQuestion"}
      <p class="text-meta text-textMuted mb-2" data-bypass-note>
        This thread is in Bypass, and Claude Code still asked: some of its own safety checks stay on in Bypass. Read it before you allow it.
      </p>
    {/if}

    {#if riskVerdict && (riskVerdict.blocks || riskVerdict.highRisk || riskVerdict.rule || riskVerdict.reason)}
      <div class="mavi-policy-finding mb-2.5 text-meta" data-policy-finding data-verdict-status={riskVerdict.status}>
        <div class="font-medium">
          {#if riskVerdict.blocks}
            Policy blocked{riskVerdict.rule ? ` (${riskVerdict.rule})` : ""}
          {:else if riskVerdict.rule}
            Policy finding: {riskVerdict.rule}
          {:else}
            Policy verdict: {riskVerdict.status}
          {/if}
        </div>
        {#if riskVerdict.reason}
          <p class="text-textMuted mt-0.5">{riskVerdict.reason}</p>
        {:else if riskVerdict.detail}
          <p class="text-textMuted mt-0.5">{riskVerdict.detail}</p>
        {/if}
      </div>
    {/if}

    {#if isHidden}
      <div class="mavi-hidden-notice text-meta text-warn mb-2.5" data-hidden-payload>
        <p>
          This request's payload ({(hiddenBytes ?? 0).toLocaleString()} bytes) was withheld from the inline timeline
          ({canonical?.hiddenReason === "redacted" ? "redaction required" : "exceeds 1 MiB limit"}).
          Open the payload inspector to review bounded, redacted slices before deciding.
        </p>
      </div>
    {:else if command}
      {#if why}<p class="text-meta text-textMuted mb-2">{why}</p>{/if}
      <div class="relative">
        <pre class="mavi-command mavi-command-bash font-mono text-meta select-text" data-canonical-command>{command}</pre>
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
      {#if canonical?.totalBytes}
        <p class="text-micro text-textMuted mt-1">
          {canonical.totalBytes.toLocaleString()} bytes{#if canonical.argv?.length} · {canonical.argv.length} args{/if}
        </p>
      {/if}
    {:else if hunks.length}
      <div class="mavi-proposed" class:mavi-proposed-compact={compact}>
        <MaviHunks {hunks} numbered={false} maxLines={compact ? 40 : 200} />
      </div>
    {:else if !isEditTool(tool.name)}
      <pre class="mavi-command font-mono text-meta select-text" data-full-input>{fullInputJson}</pre>
    {/if}

    {#if requiresInspection || onInspect}
      <div class="mt-2.5 flex items-center gap-2 flex-wrap">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-inspect-btn
          disabled={inspectorLoading}
          onclick={openInspector}
        >
          {#if inspectorLoading}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <FileSearch size={12} aria-hidden="true" />
          {/if}
          {inspectorOpen ? "Refresh payload inspector" : "Inspect full payload"}
        </button>
        {#if requiresInspection && !inspected}
          <span class="text-micro text-warn" data-inspect-required-hint>
            Inspection required before Allow is enabled.
          </span>
        {/if}
      </div>
    {/if}

    {#if inspectorOpen}
      <section class="mavi-inspector mt-2.5" aria-label="Payload inspector" data-payload-inspector>
        <header class="flex items-center justify-between gap-2 text-micro text-textMuted mb-1.5 flex-wrap">
          <span class="font-medium text-textPrimary">Host payload inspector (redacted)</span>
          {#if inspectorPage}
            <span>
              Bytes {(inspectorPage.offset + 1).toLocaleString()}–{(inspectorPage.offset + inspectorPage.chunk.length).toLocaleString()}
              of {inspectorPage.totalBytes.toLocaleString()}
              {#if inspectorPage.redacted}
                · {inspectorPage.redactedSpans} redacted {inspectorPage.redactedSpans === 1 ? "span" : "spans"}
              {/if}
            </span>
          {/if}
        </header>
        {#if inspectorError}
          <p class="text-meta text-danger" role="alert">{inspectorError}</p>
        {:else if inspectorPage}
          <pre class="mavi-command font-mono text-micro select-text" data-inspector-chunk>{inspectorPage.chunk}</pre>
          <div class="flex items-center gap-2 mt-1.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-inspector-prev
              disabled={pageIndex <= 0 || inspectorLoading}
              onclick={prevInspectorPage}
            >
              <ChevronLeft size={12} aria-hidden="true" />
              Previous page
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-inspector-next
              disabled={!inspectorPage.hasMore || inspectorLoading}
              onclick={nextInspectorPage}
            >
              Next page
              <ChevronRight size={12} aria-hidden="true" />
            </button>
          </div>
        {:else}
          <pre class="mavi-command font-mono text-micro select-text" data-inspector-chunk>{command ?? fullInputJson}</pre>
        {/if}
      </section>
    {/if}

    {#if requiresInspection && inspected}
      <div class="mt-2.5" data-secondary-confirm-wrap>
        <Checkbox
          checked={secondaryConfirmed}
          testId="mavi-secondary-confirm"
          label="I inspected the payload and policy findings and confirm allowing this request."
          onchange={(next) => (secondaryConfirmed = next)}
        />
      </div>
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
          data-allow-btn
          disabled={busy || allowLocked}
          onclick={() => answer("allow")}
          title={allowLocked
            ? "Inspect the payload and complete secondary confirmation first"
            : `Allow (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`}
        >
          {#if busy && pendingDecision === "allow"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <Check size={12} aria-hidden="true" />
          {/if}
          {requiresInspection ? "Confirm Allow" : "Allow"}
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
  .mavi-policy-finding {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-warn) / 0.1);
    border: 1px solid rgb(var(--c-warn) / 0.35);
  }
  .mavi-policy-finding[data-verdict-status="blocked"] {
    background: rgb(var(--c-danger) / 0.1);
    border-color: rgb(var(--c-danger) / 0.65);
  }
  .mavi-inspector {
    padding: 10px 12px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-surface) / 0.7);
    border: 1px solid var(--gp-edge);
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
