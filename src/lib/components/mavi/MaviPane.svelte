<script lang="ts" module>
  /** What the page's end-agent dialog needs about the thread a pane asks to end. */
  export interface EndRequest {
    key: string;
    title: string;
    working: boolean;
    hasActivity: boolean;
  }
</script>

<script lang="ts">
  /**
   * One conversation column on the Mavi page: its header, the timeline, the
   * composer (or the resume / moved card), and the new-thread form. The page
   * shows up to `MAX_MAVI_PANES` of these side by side; each follows its own
   * thread, so two agents can be read and steered at once.
   *
   * Everything here is about this pane's thread only. The rail, the changes
   * column, the customize popover and the end-agent dialog stay with the page
   * (`MaviView`), which points them at the focused pane.
   */
  import { onMount, tick, type Snippet } from "svelte";
  import {
    AlertTriangle,
    ArrowRightLeft,
    CheckCircle2,
    Columns2,
    Laptop,
    MessagesSquare,
    PanelLeftClose,
    PanelLeftOpen,
    PanelRightOpen,
    Paperclip,
    Play,
    Plug,
    RefreshCw,
    RotateCcw,
    Server,
    Sparkles,
    Square,
    SquareTerminal,
    X,
  } from "@lucide/svelte";
  import { bringBackToMavi, canContinueInTerminal, continueInTerminal, openShellHere, terminalHolding } from "../../mavi/handoff";
  import { focusTerminalSession } from "../../terminal/sessionFocus";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { askConfirm } from "../../stores/modalStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { MAX_MAVI_PANES, maviStore } from "../../mavi/store.svelte";
  import { maviClient, type MaviModeId } from "../../mavi/client";
  import {
    MAX_MAVI_ATTACHMENTS,
    attachmentDraftFromInfo,
    mergeAttachments,
    planPathAttachments,
    readBrowserFiles,
  } from "../../mavi/attachments";
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import { readCachedCapabilities } from "../../mavi/capabilityCache";
  import {
    formatPayloadBytes,
    getMcpInspectorRecent,
    type McpInspectorSnapshot,
  } from "../../insights/searchInspector";
  import { openApprovals } from "../../mavi/reduce";
  import { collectChanges, hasAnyChange } from "../../mavi/changes";
  import { STATUS_LABEL, statusTone, targetLabel } from "../../mavi/threads";
  import { maviPrefs } from "../../mavi/prefs.svelte";
  import { LAYERS } from "../../ui/layers";
  import MaviTimeline from "./MaviTimeline.svelte";
  import MaviComposer from "./MaviComposer.svelte";
  import MaviChildTabs from "./MaviChildTabs.svelte";
  import MaviProgress from "./MaviProgress.svelte";
  import MaviNewThread from "./MaviNewThread.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviShareContext from "./MaviShareContext.svelte";
  import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
  import Checkbox from "../Checkbox.svelte";

  let {
    paneId,
    threadKey,
    focused,
    paneCount,
    showRailToggle = false,
    railOpen = true,
    changesOpen = false,
    scrollToTurn = null,
    headerExtra,
    onFocus,
    onToggleRail,
    onSplit,
    onClose,
    onShowChanges,
    onToggleChanges,
    onShowFile,
    onShowTurn,
    onOpenCustomize,
    onRequestEnd,
    onComposing,
  }: {
    paneId: string;
    threadKey: string | null;
    focused: boolean;
    paneCount: number;
    showRailToggle?: boolean;
    railOpen?: boolean;
    changesOpen?: boolean;
    scrollToTurn?: { readonly turn: number; readonly nonce: number } | null;
    /** Header controls the page renders once, in the rightmost pane (the customize popover). */
    headerExtra?: Snippet;
    onFocus: () => void;
    onToggleRail?: () => void;
    onSplit: () => void;
    onClose: () => void;
    onShowChanges: () => void;
    onToggleChanges: () => void;
    onShowFile: (path: string) => void;
    onShowTurn: (turn: number) => void;
    onOpenCustomize: () => void;
    onRequestEnd: (request: EndRequest) => void;
    /** Told whether the pane shows the new-thread form, so the page's changes column can step aside. */
    onComposing?: (on: boolean) => void;
  } = $props();

  let composing = $state(false);
  let resumeAck = $state(false);
  let resumeError = $state<string | null>(null);
  let resuming = $state(false);
  let pendingHandoff = $state<{ agent: "claude" | "agy"; model: string | null } | null>(null);
  let mcpDrawerOpen = $state(false);
  let mcpInspector = $state<McpInspectorSnapshot | null>(null);
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let mcpServerFilter = $state<string | null>(null);

  let paneEl: HTMLElement | undefined = $state();
  let newThreadRef: ReturnType<typeof MaviNewThread> | undefined = $state();
  let composerRef: ReturnType<typeof MaviComposer> | undefined = $state();
  let osDropActive = $state(false);
  let inAppDropActive = $state(false);
  let mainDragDepth = 0;

  onMount(() =>
    // One drop zone per pane: the registry keys targets by id, so a shared id
    // would let the last pane mounted take every drop.
    terminalDropZones.register({
      id: `mavi-chat:${paneId}`,
      getRect: () => paneEl?.getBoundingClientRect() ?? null,
      isVisible: () => Boolean(paneEl && !paneEl.closest("[inert]") && paneEl.offsetParent !== null),
      canSplitEdges: () => false,
      onHover: (region) => {
        osDropActive = region !== null;
      },
      onDrop: (paths) => handleOsFileDrop(paths),
    }),
  );

  // The new-thread form's inputs: "New Mavi thread" from elsewhere, a fresh
  // thread from the rail, or a hand-off to another agent.
  let prefill = $state("");
  let preferWorktree = $state(false);
  let initialAgent = $state<"claude" | "agy" | undefined>(undefined);
  let initialModel = $state<string | undefined>(undefined);
  let handoffAttachments = $state<readonly MaviAttachmentDraft[] | undefined>(undefined);
  let composeId = $state(0);

  /** Shows the new-thread form prefilled; the page routes compose requests to the focused pane. */
  export function compose(request: { id: number; message: string; newWorktree: boolean }) {
    composeId = Math.max(composeId + 1, request.id);
    prefill = request.message;
    preferWorktree = request.newWorktree;
    initialAgent = undefined;
    initialModel = undefined;
    handoffAttachments = undefined;
    pendingHandoff = null;
    composing = true;
  }

  export function startFreshThread() {
    composeId += 1;
    prefill = "";
    preferWorktree = false;
    initialAgent = undefined;
    initialModel = undefined;
    handoffAttachments = undefined;
    pendingHandoff = null;
    composing = true;
  }

  /** Back to the thread view: the page calls this when the rail opens a thread here. */
  export function resetView() {
    composing = false;
    pendingHandoff = null;
    resumeAck = false;
    resumeError = null;
    mcpDrawerOpen = false;
    mcpServerFilter = null;
  }

  // A different thread in this pane (the rail, a toast's "Open") starts clean.
  let shownKey: string | null = null;
  $effect(() => {
    const key = threadKey;
    if (key === shownKey) return;
    shownKey = key;
    resetView();
  });

  let moving = $state(false);

  async function moveToTerminal() {
    if (!record || moving) return;
    // The thread is fixed now: the pane can change thread while the dialog is up.
    const key = record.key;
    const bypass = record.mode === "bypass";
    const ok = await askConfirm({
      title: "Continue in a terminal",
      message:
        `Moves this conversation to a Claude Code tab in the terminal dock, in ${targetLabel(record.target)}. ` +
        "Mavi's agent for it ends first; the terminal resumes the same conversation with the same permission mode" +
        (bypass ? " (Bypass: the tab will ask you to acknowledge it again)." : ".") +
        " You can bring it back to Mavi once the terminal session ends.",
      confirmLabel: "Move to terminal",
    });
    if (!ok) return;
    moving = true;
    try {
      const result = await continueInTerminal(key);
      if (!result.ok) toastStore.warning(result.reason);
      else {
        resumeAck = false;
        if (result.note) toastStore.info(result.note);
      }
    } finally {
      moving = false;
    }
  }

  async function bringBack() {
    if (!record || moving) return;
    moving = true;
    resumeError = null;
    try {
      const result = await bringBackToMavi(record.key, record.mode === "bypass" ? resumeAck : false);
      if (!result.ok) resumeError = result.reason;
      else resumeAck = false;
    } finally {
      moving = false;
    }
  }

  async function showTerminalTab() {
    const holder = record?.conversationId ? terminalHolding(record.conversationId) : null;
    if (holder) await focusTerminalSession(holder);
    else toastStore.info("No terminal tab is running this conversation now; bring it back to Mavi to continue.");
  }

  async function shellHere() {
    if (!record) return;
    const result = await openShellHere(record.key);
    if (!result.ok) toastStore.warning(result.reason);
  }

  function openEndDialog() {
    if (!record) return;
    const hasActivity =
      (thread?.turn ?? 0) > 0 ||
      (thread?.items.length ?? 0) > 0 ||
      hasChanges ||
      (summary?.turns ?? 0) > 0 ||
      (summary?.touched.length ?? 0) > 0;
    onRequestEnd({ key: record.key, title: record.title, working, hasActivity });
  }

  function handleSlashAction(actionId: string) {
    switch (actionId) {
      case "new":
        startFreshThread();
        break;
      case "changes":
        onToggleChanges();
        break;
      case "terminal":
        void shellHere();
        break;
      case "handoff":
        void moveToTerminal();
        break;
      case "stop":
        if (record) void maviStore.interrupt(record.key);
        break;
      case "end":
        openEndDialog();
        break;
      case "customize":
        onOpenCustomize();
        break;
    }
  }

  function handlePickAgentModel(nextAgent: "claude" | "agy", nextModel: string | null) {
    pendingHandoff = { agent: nextAgent, model: nextModel };
  }

  function confirmHandoff() {
    if (!pendingHandoff) return;
    const chosen = pendingHandoff;
    const draft = record ? (maviStore.drafts[record.key] ?? "").trim() : "";
    composeId += 1;
    prefill = draft;
    preferWorktree = false;
    initialAgent = chosen.agent;
    initialModel = chosen.model ?? "";
    handoffAttachments = record ? maviStore.draftAttachments[record.key] : undefined;
    pendingHandoff = null;
    composing = true;
  }

  function mergeDraftAttachments(key: string, incoming: readonly MaviAttachmentDraft[], preSkipped = 0) {
    if (incoming.length === 0) {
      if (preSkipped > 0) {
        toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${preSkipped} skipped).`);
      }
      return;
    }
    const existing = maviStore.draftAttachments[key] ?? [];
    const { items, dropped } = mergeAttachments(existing, incoming);
    maviStore.setDraftAttachments(key, items);
    const totalSkipped = preSkipped + dropped;
    if (totalSkipped > 0) {
      toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${totalSkipped} skipped).`);
    }
    if (items.length > existing.length) {
      void tick().then(() => composerRef?.focus());
    }
  }

  function targetRootFor(key: string): string | null {
    const rec = maviStore.record(key);
    return rec?.target.kind === "local" ? rec.target.root : $currentRepoPath;
  }

  async function pickFilesForThread(key: string) {
    try {
      const picked = await maviClient.pickFiles(root ?? $currentRepoPath);
      if (picked.length === 0) return;
      const targetRoot = targetRootFor(key);
      mergeDraftAttachments(
        key,
        picked.map((info) => attachmentDraftFromInfo(info, targetRoot)),
      );
    } catch (e) {
      toastStore.warning(`Couldn't pick files: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function attachPathsToThread(key: string, paths: readonly string[]) {
    if (paths.length === 0) return;
    const existing = maviStore.draftAttachments[key] ?? [];
    const { toInspect, skipped } = planPathAttachments(existing, paths);
    if (toInspect.length === 0) {
      if (skipped > 0) {
        toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${skipped} skipped).`);
      }
      return;
    }
    try {
      const inspected = await maviClient.inspectAttachments(toInspect);
      const targetRoot = targetRootFor(key);
      mergeDraftAttachments(
        key,
        inspected.map((info) => attachmentDraftFromInfo(info, targetRoot)),
        skipped,
      );
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function attachBrowserFilesToThread(key: string, files: FileList | readonly File[]) {
    try {
      const drafts = await readBrowserFiles(files);
      mergeDraftAttachments(key, drafts);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  function resetMainDrag() {
    mainDragDepth = 0;
    inAppDropActive = false;
  }

  function handleOsFileDrop(paths: readonly string[]): boolean {
    osDropActive = false;
    if (paths.length === 0) return false;
    onFocus();
    if (showNew) {
      void newThreadRef?.attachPaths(paths);
      return true;
    }
    if (record && running) {
      void attachPathsToThread(record.key, paths);
      return true;
    }
    toastStore.info("Resume this thread to attach files");
    return true;
  }

  function hasMainDropPayload(event: DragEvent): boolean {
    if (terminalDropZones.currentInAppDrag()) return true;
    const types = event.dataTransfer?.types;
    if (!types) return false;
    return types.includes("application/x-waylode-filepath") || types.includes("Files");
  }

  function handleMainDragEnter(event: DragEvent) {
    if (!hasMainDropPayload(event)) return;
    event.preventDefault();
    mainDragDepth += 1;
    inAppDropActive = true;
  }

  function handleMainDragOver(event: DragEvent) {
    if (!hasMainDropPayload(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
    inAppDropActive = true;
  }

  function handleMainDragLeave() {
    if (!inAppDropActive && mainDragDepth === 0) return;
    mainDragDepth = Math.max(0, mainDragDepth - 1);
    if (mainDragDepth === 0) inAppDropActive = false;
  }

  function handleMainDrop(event: DragEvent) {
    mainDragDepth = 0;
    inAppDropActive = false;
    if (event.defaultPrevented) return;
    const inApp = terminalDropZones.currentInAppDrag();
    const transferred = event.dataTransfer?.getData("application/x-waylode-filepath")?.trim();
    const files = event.dataTransfer?.files;
    const paths = inApp?.paths ?? (transferred ? [transferred] : []);
    const hasFiles = Boolean(files && files.length > 0);
    if (paths.length === 0 && !hasFiles) return;
    event.preventDefault();
    if (paths.length > 0) {
      terminalDropZones.endInAppDrag();
      handleOsFileDrop(paths);
    } else if (files && files.length > 0) {
      onFocus();
      if (showNew) {
        void newThreadRef?.attachFiles(files);
      } else if (record && running) {
        void attachBrowserFilesToThread(record.key, files);
      } else {
        toastStore.info("Resume this thread to attach files");
      }
    }
  }

  let record = $derived(threadKey ? maviStore.record(threadKey) : undefined);
  let summary = $derived(record ? maviStore.summaryOf(record) : null);
  let thread = $derived(record ? maviStore.timelines[record.key] : undefined);
  let root = $derived(record?.target.kind === "local" ? record.target.root : null);
  let moved = $derived(!!record?.movedToTerminalAt);
  let movable = $derived(record ? canContinueInTerminal(record) : { ok: false as const, reason: "" });
  let working = $derived(summary?.phase === "working" || summary?.phase === "approval");
  let running = $derived(!!summary && summary.phase !== "ended");
  let approvals = $derived(thread ? openApprovals(thread) : []);
  let status = $derived(record ? maviStore.status(record) : null);
  let hasChanges = $derived(thread ? hasAnyChange(thread) : false);
  let changedFileCount = $derived(thread ? collectChanges(thread, root, { kind: "thread" }).length : 0);
  let cachedCapabilities = $derived(readCachedCapabilities(root ?? $currentRepoPath));
  let composerSkills = $derived(
    thread && thread.skills.length > 0 ? thread.skills : (cachedCapabilities?.skills ?? []),
  );
  let composerCliCommands = $derived(
    thread && thread.slashCommands.length > 0 ? thread.slashCommands : (cachedCapabilities?.slashCommands ?? []),
  );
  let mcpServers = $derived(thread?.mcpServers ?? []);
  let mcpConnectedCount = $derived(
    mcpServers.length > 0
      ? mcpServers.filter((s) => s.status.toLowerCase() === "connected").length
      : (summary?.mcp_connected_count ?? 0),
  );
  let mcpUnhealthyCount = $derived(
    mcpServers.length > 0
      ? mcpServers.filter((s) => s.status.toLowerCase() !== "connected").length
      : (summary?.mcp_unhealthy_count ?? 0),
  );
  let mcpTotalCount = $derived(mcpConnectedCount + mcpUnhealthyCount);
  let mcpFilteredEntries = $derived.by(() => {
    const entries = mcpInspector?.entries ?? [];
    const normRoot = root ? root.replace(/[\\/]+$/, "") : null;
    const filter = mcpServerFilter?.trim().toLowerCase() ?? "";
    return entries.filter((entry) => {
      if (normRoot && entry.repo_path) {
        const normEntry = entry.repo_path.replace(/[\\/]+$/, "");
        if (normEntry !== normRoot) return false;
      }
      if (filter && !entry.tool_name.toLowerCase().includes(filter)) return false;
      return true;
    });
  });

  async function refreshMcpDiagnostics() {
    mcpLoading = true;
    mcpError = null;
    try {
      mcpInspector = await getMcpInspectorRecent(null, 50);
    } catch (e) {
      mcpError = e instanceof Error ? e.message : String(e);
    } finally {
      mcpLoading = false;
    }
  }

  function toggleMcpDrawer() {
    mcpDrawerOpen = !mcpDrawerOpen;
    if (mcpDrawerOpen) void refreshMcpDiagnostics();
  }
  let canSummarizeEnded = $derived(
    !!record &&
      !record.workSummary &&
      ((thread?.turn ?? 0) > 0 ||
        (thread?.items.length ?? 0) > 0 ||
        hasChanges ||
        (summary?.turns ?? 0) > 0 ||
        (summary?.touched.length ?? 0) > 0),
  );
  let showNew = $derived(composing || maviStore.records.length === 0 || !record);
  $effect(() => onComposing?.(showNew));

  // Which open requests are on screen in this pane. The composer's "waiting
  // for your answer" bar points only at those that are not, so it never covers
  // or repeats a card the reader can already see. Scoped to the pane: another
  // pane's cards are another thread's.
  let onScreen = $state<ReadonlySet<string>>(new Set());
  let requestIds = $derived(approvals.map((a) => a.approval?.requestId ?? "").join(","));
  $effect(() => {
    void requestIds;
    if (typeof IntersectionObserver === "undefined") return;
    const seen = new Set<string>();
    let observer: IntersectionObserver | null = null;
    let cancelled = false;
    void tick().then(() => {
      if (cancelled || !paneEl) return;
      observer = new IntersectionObserver((entries) => {
        for (const entry of entries) {
          const id = (entry.target as HTMLElement).dataset.request ?? "";
          if (entry.isIntersecting) seen.add(id);
          else seen.delete(id);
        }
        onScreen = new Set(seen);
      });
      for (const el of paneEl.querySelectorAll<HTMLElement>(".mavi-approval[data-request]")) observer.observe(el);
    });
    return () => {
      cancelled = true;
      observer?.disconnect();
      onScreen = new Set();
    };
  });
  let offScreenApprovals = $derived(approvals.filter((a) => !onScreen.has(a.approval?.requestId ?? "")).length);

  async function open(key: string) {
    resetView();
    await maviStore.open(key, paneId);
  }

  function showFile(path: string) {
    onShowFile(path);
  }

  function openAttachmentFile(relPath: string) {
    const activeRoot = $currentRepoPath;
    if (root && activeRoot && root.replace(/\/+$/, "") === activeRoot.replace(/\/+$/, "")) {
      repoStore.selectFilePath(relPath);
      repoStore.setActiveTab("code", "explorer");
      return;
    }
    if (thread && collectChanges(thread, root, { kind: "thread" }).some((c) => c.path === relPath)) {
      showFile(relPath);
      return;
    }
    toastStore.info("Switch to this thread's worktree to open this file in Explorer.");
  }

  function showTurn(turn: number) {
    onShowTurn(turn);
  }

  /** Brings the first request off screen into view. Focus lands on the card, which answers nothing by itself. */
  function reviewApproval() {
    if (!paneEl) return;
    const target =
      [...paneEl.querySelectorAll<HTMLElement>(".mavi-approval[data-request]")].find((el) => !onScreen.has(el.dataset.request ?? "")) ??
      paneEl.querySelector<HTMLElement>(".mavi-approval");
    target?.scrollIntoView({ block: "center", behavior: "smooth" });
    target?.focus({ preventScroll: true });
  }

  async function resume() {
    if (!record || resuming) return;
    resuming = true;
    resumeError = null;
    try {
      const ack = record.mode === "bypass" ? resumeAck : false;
      if (record.conversationId) {
        // Refuses while a terminal tab still runs this conversation.
        const result = await bringBackToMavi(record.key, ack);
        if (!result.ok) resumeError = result.reason;
        else resumeAck = false;
      } else {
        await maviStore.resume(record.key, ack);
        resumeAck = false;
      }
    } catch (e) {
      resumeError = e instanceof Error ? e.message : String(e);
    } finally {
      resuming = false;
    }
  }
</script>

<svelte:window ondragend={resetMainDrag} ondrop={resetMainDrag} onblur={resetMainDrag} />

<!-- Justified: the pane is an HTML5 dropzone for in-app Explorer file drags and browser file drops, and focuses itself on any pointer or keyboard entry so the rail and changes column follow the pane being worked in. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<section
  class="mavi-main mavi-pane relative flex-1 flex flex-col min-w-0 min-h-0"
  class:mavi-pane-split={paneCount > 1}
  class:mavi-pane-focused={focused && paneCount > 1}
  aria-label={record && !showNew ? `Conversation: ${record.title}` : "Conversation"}
  data-testid="mavi-pane"
  data-pane-focused={focused ? "true" : "false"}
  bind:this={paneEl}
  onpointerdowncapture={onFocus}
  onfocusin={onFocus}
  ondragenter={handleMainDragEnter}
  ondragover={handleMainDragOver}
  ondragleave={handleMainDragLeave}
  ondrop={handleMainDrop}
>
    {#if osDropActive || inAppDropActive}
      <div
        class="mavi-drop-overlay pointer-events-none absolute inset-2 flex items-center justify-center rounded-xl"
        style:z-index={LAYERS.DROP_OVERLAY}
        aria-hidden="true"
      >
        <div class="mavi-drop-card gp-card flex items-center gap-2 px-4 py-2.5 shadow-float">
          <Paperclip size={16} class="text-accent shrink-0" aria-hidden="true" />
          <span class="text-xs font-medium text-textPrimary">
            {showNew || (record && running) ? "Drop files to attach" : "Resume this thread to attach files"}
          </span>
        </div>
      </div>
    {/if}
    <header class="mavi-head flex items-center gap-2.5">
      {#if showRailToggle}
        <button
          class="gp-icon-btn shrink-0"
          aria-label={railOpen ? "Hide threads" : "Show threads"}
          title={railOpen ? "Hide threads" : "Show threads"}
          onclick={onToggleRail}
        >
          {#if railOpen}<PanelLeftClose size={14} aria-hidden="true" />{:else}<PanelLeftOpen size={14} aria-hidden="true" />{/if}
        </button>
      {/if}
      {#if record && !showNew}
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2 min-w-0">
            <span class="text-xs font-medium text-textPrimary truncate">{record.title}</span>
            {#if status}
              {@const tone = statusTone(status)}
              <span class="gp-chip shrink-0" data-tone={tone === "muted" ? "neutral" : tone}>
                {STATUS_LABEL[status]}
              </span>
            {/if}
          </div>
          <div class="mavi-meta flex items-center gap-1.5 text-micro text-textMuted min-w-0 whitespace-nowrap overflow-hidden">
            {#if record.target.kind === "ssh"}<Server size={10} aria-hidden="true" />{:else}<Laptop size={10} aria-hidden="true" />{/if}
            <span class="truncate font-mono min-w-0" title={record.target.kind === "ssh" ? `${record.target.host}:${record.target.dir}` : record.target.root}>{targetLabel(record.target)}</span>
            {#if thread?.model}<span>· {thread.model}</span>{/if}
            {#if summary && summary.cost_usd > 0}<span>· ${summary.cost_usd.toFixed(2)}</span>{/if}
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if mcpTotalCount > 0 || running}
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              data-testid="mavi-mcp-pill"
              aria-expanded={mcpDrawerOpen}
              aria-label="Toggle MCP diagnostics drawer"
              title={mcpUnhealthyCount > 0
                ? `${mcpConnectedCount} connected, ${mcpUnhealthyCount} unhealthy MCP servers`
                : mcpTotalCount > 0
                  ? `${mcpConnectedCount} connected MCP ${mcpConnectedCount === 1 ? "server" : "servers"}`
                  : "Inspect recent MCP tool calls"}
              onclick={toggleMcpDrawer}
            >
              <Plug size={12} aria-hidden="true" />
              <span class="mavi-head-label">MCP</span>
              {#if mcpTotalCount > 0}
                <span
                  class="gp-chip"
                  data-kind="count"
                  data-tone={mcpUnhealthyCount > 0 ? "warn" : "ok"}
                >
                  {mcpConnectedCount}/{mcpTotalCount}
                </span>
              {/if}
            </button>
          {/if}
          {#if record.target.kind === "local"}
            <button class="gp-icon-btn" aria-label="Open a terminal here" title="Open a shell in this thread's worktree, in the terminal dock" onclick={shellHere}>
              <SquareTerminal size={14} aria-hidden="true" />
            </button>
            {#if !moved}
              <button
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                disabled={!movable.ok || moving}
                aria-label="Continue in terminal"
                title={movable.ok ? "Move this conversation to a Claude Code tab in the terminal dock" : movable.reason}
                onclick={moveToTerminal}
              >
                <ArrowRightLeft size={11} aria-hidden="true" /> <span class="mavi-head-label">Continue in terminal</span>
              </button>
            {/if}
          {/if}
          {#if running}
            <button
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              aria-label="End agent"
              title="End this thread's agent process; the conversation can be resumed"
              onclick={openEndDialog}
            >
              <Square size={11} aria-hidden="true" /> <span class="mavi-head-label">End agent</span>
            </button>
          {/if}
        </div>
      {:else}
        <div class="flex-1 text-xs font-medium text-textPrimary">Mavi</div>
      {/if}
      <div class="flex items-center gap-1.5 shrink-0">
        {#if focused && !changesOpen && record && !showNew}
          {#if changedFileCount > 0}
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              aria-label={`Show changes (${changedFileCount})`}
              title={`Show ${changedFileCount} changed ${changedFileCount === 1 ? "file" : "files"}`}
              onclick={onShowChanges}
            >
              <PanelRightOpen size={14} aria-hidden="true" />
              <span class="gp-chip" data-kind="count" data-tone="accent">{changedFileCount}</span>
            </button>
          {:else}
            <button class="gp-icon-btn" aria-label="Show changes" title="Show changes" onclick={onShowChanges}>
              <PanelRightOpen size={14} aria-hidden="true" />
            </button>
          {/if}
        {/if}
        {#if record && !showNew}
          <MaviShareContext targetKey={record.key} disabledReason={running ? null : "Resume this thread to share context into it."} />
        {/if}
        <button
          class="gp-icon-btn"
          aria-label="Split: open another conversation beside this one"
          title={paneCount >= MAX_MAVI_PANES ? `At most ${MAX_MAVI_PANES} conversations side by side` : "Split: open another conversation beside this one"}
          disabled={paneCount >= MAX_MAVI_PANES}
          data-testid="mavi-split-btn"
          onclick={onSplit}
        >
          <Columns2 size={14} aria-hidden="true" />
        </button>
        {#if paneCount > 1}
          <button
            class="gp-icon-btn"
            aria-label="Close this pane"
            title="Close this pane (its agent keeps running)"
            data-testid="mavi-close-pane-btn"
            onclick={onClose}
          >
            <X size={14} aria-hidden="true" />
          </button>
        {/if}
        {@render headerExtra?.()}
      </div>
    </header>

    {#if mcpDrawerOpen && record && !showNew}
      <div class="mavi-mcp-drawer" data-testid="mavi-mcp-drawer" role="region" aria-label="MCP diagnostics">
        <div class="flex items-center justify-between gap-2 mb-2">
          <div class="flex items-center gap-2 min-w-0">
            <Plug size={13} class="text-accent shrink-0" aria-hidden="true" />
            <span class="text-xs font-semibold text-textPrimary">MCP diagnostics</span>
            {#if mcpTotalCount > 0}
              <span class="gp-chip" data-kind="count" data-tone={mcpUnhealthyCount > 0 ? "warn" : "ok"}>
                {mcpConnectedCount} connected{mcpUnhealthyCount > 0 ? ` · ${mcpUnhealthyCount} unhealthy` : ""}
              </span>
            {/if}
            {#if mcpInspector}
              <span class="text-micro text-textMuted">
                {mcpInspector.total_recorded} calls{mcpInspector.error_count > 0 ? ` · ${mcpInspector.error_count} errors` : ""}
              </span>
            {/if}
          </div>
          <div class="flex items-center gap-1 shrink-0">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Refresh MCP diagnostics"
              title="Refresh recent MCP calls"
              disabled={mcpLoading}
              onclick={() => void refreshMcpDiagnostics()}
            >
              <RefreshCw size={12} class={mcpLoading ? "animate-spin" : ""} aria-hidden="true" />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Close MCP diagnostics"
              title="Close drawer"
              onclick={() => (mcpDrawerOpen = false)}
            >
              <X size={12} aria-hidden="true" />
            </button>
          </div>
        </div>

        {#if mcpServers.length > 0}
          <div class="flex flex-wrap items-center gap-1.5 mb-2.5">
            {#if mcpServerFilter}
              <button
                type="button"
                class="gp-chip"
                data-kind="label"
                data-tone="neutral"
                onclick={() => (mcpServerFilter = null)}
              >
                All servers
              </button>
            {/if}
            {#each mcpServers as srv (srv.name)}
              {@const healthy = srv.status.toLowerCase() === "connected"}
              <button
                type="button"
                class="gp-chip"
                data-kind="label"
                data-tone={healthy ? "ok" : "warn"}
                data-active={mcpServerFilter === srv.name ? "true" : undefined}
                title={srv.source ? `${srv.name} (${srv.status} · ${srv.source})` : `${srv.name} (${srv.status})`}
                onclick={() => (mcpServerFilter = mcpServerFilter === srv.name ? null : srv.name)}
              >
                {#if healthy}
                  <CheckCircle2 size={10} aria-hidden="true" />
                {:else}
                  <AlertTriangle size={10} aria-hidden="true" />
                {/if}
                <span>{srv.name}</span>
                {#if !healthy}
                  <span class="opacity-65">· {srv.status}</span>
                {/if}
              </button>
            {/each}
          </div>
        {/if}

        {#if mcpError}
          <p class="text-meta text-danger" role="alert">{mcpError}</p>
        {:else if mcpLoading && !mcpInspector}
          <p class="text-meta text-textMuted">Loading recent MCP calls…</p>
        {:else if mcpFilteredEntries.length === 0}
          <p class="text-meta text-textMuted">
            {mcpServerFilter ? `No recent MCP calls matching “${mcpServerFilter}”.` : "No recent MCP tool calls recorded yet."}
          </p>
        {:else}
          <div class="mavi-mcp-list">
            {#each mcpFilteredEntries.slice(0, 20) as entry (entry.seq)}
              <div class="mavi-mcp-row flex items-center gap-2 text-micro">
                <span class="font-mono text-textPrimary truncate flex-1 min-w-0" title={entry.tool_name}>
                  {entry.tool_name}
                </span>
                <span class="font-mono text-textMuted shrink-0">{entry.latency_ms} ms</span>
                <span class="font-mono text-textMuted shrink-0">{formatPayloadBytes(entry.payload_bytes)}</span>
                {#if !entry.ok}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="danger" title={entry.error ?? "Tool call failed"}>
                    Error
                  </span>
                {:else if entry.deadline_expired}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="warn">Deadline</span>
                {:else if entry.truncated}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="warn">Truncated</span>
                {:else}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="ok">OK</span>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    {/if}

    {#if showNew}
      <div class="flex-1 overflow-y-auto flex justify-center items-start mavi-new-wrap">
        <div class="mavi-new-inner w-full flex flex-col items-center gap-6">
          {#if maviStore.records.length === 0}
            <div class="mavi-intro text-center flex flex-col items-center">
              <div class="flex h-11 w-11 items-center justify-center rounded-2xl bg-accent/10 ring-1 ring-accent/25 text-accent mb-3">
                <MessagesSquare size={20} aria-hidden="true" />
              </div>
              <h1 class="text-base font-semibold text-textPrimary">Work with an agent in a conversation</h1>
              <p class="text-xs text-textMuted mt-1.5 leading-relaxed">
                Start with Claude Code or Antigravity as a live timeline — file reads, commands, edits, and inline permission requests alongside every changed file.
              </p>
            </div>
          {:else}
            <h1 class="text-sm font-semibold text-textPrimary">Start a new thread</h1>
          {/if}
          {#key composeId}
            <MaviNewThread
              bind:this={newThreadRef}
              {prefill}
              {preferWorktree}
              {initialAgent}
              {initialModel}
              initialAttachments={handoffAttachments}
              dropActive={osDropActive || inAppDropActive}
              {onOpenCustomize}
              onStarted={(key) => open(key)}
              onCancel={record ? () => (composing = false) : undefined}
            />
          {/key}
        </div>
      </div>
    {:else if record && !thread}
      <p class="flex-1 text-xs text-textMuted text-center py-8" role="status">Loading the conversation…</p>
    {:else if record && thread}
      {#key record.key}
        <MaviTimeline
          {thread}
          {root}
          {working}
          autoScroll={maviPrefs.autoScroll}
          showThinking={maviPrefs.showThinking}
          expandTools={maviPrefs.expandTools}
          showTurnMeta={maviPrefs.showTurnMeta}
          textSize={maviPrefs.textSize}
          messageStyle={maviPrefs.messageStyle}
          workSummary={record.workSummary ?? null}
          summarizing={!!maviStore.summarizing[record.key]}
          summaryError={maviStore.summaryErrors[record.key] ?? null}
          {scrollToTurn}
          onRegenerateSummary={() =>
            void maviStore.summarize(record.key, {
              engine: maviPrefs.summaryEngine,
              model: maviPrefs.summaryModel,
            })}
          onDismissSummary={() => maviStore.clearSummary(record.key)}
          onAnswer={(requestId, decision, message) => maviStore.answer(record.key, requestId, decision, message)}
          onShowTurn={showTurn}
          onOpenFile={showFile}
          onOpenAttachment={openAttachmentFile}
        />
      {/key}
      {#if maviStore.errors[record.key]}
        <p class="gp-notice gp-notice-error text-meta" role="alert">{maviStore.errors[record.key]}</p>
      {/if}
      {#if thread}
        <MaviProgress {thread} />
      {/if}
      <MaviChildTabs threadKey={record.key} onAsk={(text) => maviStore.send(record.key, text)} />
      {#if running}
        <MaviSharedContextBar threadKey={record.key} />
        {#key record.key}
          <MaviComposer
            bind:this={composerRef}
            {working}
            queue={maviStore.queues[record.key] ?? []}
            queuedAttachments={maviStore.queuedAttachments[record.key] ?? []}
            pendingApprovals={offScreenApprovals}
            draft={maviStore.drafts[record.key] ?? ""}
            attachments={maviStore.draftAttachments[record.key] ?? []}
            dropActive={osDropActive || inAppDropActive}
            onDraft={(text) => maviStore.setDraft(record.key, text)}
            onAttachmentsChange={(next) => maviStore.setDraftAttachments(record.key, next)}
            onPickFiles={() => pickFilesForThread(record.key)}
            onDropPaths={(paths) => attachPathsToThread(record.key, paths)}
            onDropFiles={(files) => attachBrowserFilesToThread(record.key, files)}
            mode={record.mode as MaviModeId}
            remote={record.target.kind === "ssh"}
            onChangeMode={(next, ack) => maviStore.setMode(record.key, next, ack)}
            sendKey={maviPrefs.sendKey}
            textSize={maviPrefs.textSize}
            repoPath={root ?? $currentRepoPath}
            touchedFiles={summary?.touched ?? []}
            skills={composerSkills}
            cliCommands={composerCliCommands}
            {pendingHandoff}
            onConfirmHandoff={confirmHandoff}
            onDismissHandoff={() => (pendingHandoff = null)}
            onSlashAction={handleSlashAction}
            onPickAgentModel={handlePickAgentModel}
            onSend={(text, attachments) => maviStore.send(record.key, text, attachments)}
            onStop={() => maviStore.interrupt(record.key)}
            onUnqueue={(i) => maviStore.unqueue(record.key, i)}
            onReviewApproval={reviewApproval}
          />
        {/key}
      {:else if moved}
        {#key record.key}
          <div class="mavi-resume-wrap">
            <div class="mavi-lane">
              <div class="mavi-resume gp-card flex flex-wrap items-center gap-3 justify-center text-xs text-textMuted">
                <span>This conversation continues in a terminal tab.</span>
                <MaviModePicker
                  mode={record.mode as MaviModeId}
                  place="above"
                  requireBypassAck={false}
                  remote={record.target.kind === "ssh"}
                  disabled={moving || resuming}
                  testId="mavi-moved-mode-pill"
                  onSelect={(next) => {
                    resumeAck = false;
                    resumeError = null;
                    return maviStore.setMode(record.key, next, false).catch((e) => {
                      resumeError = e instanceof Error ? e.message : String(e);
                    });
                  }}
                />
                <button class="gp-btn" onclick={showTerminalTab}><SquareTerminal size={12} aria-hidden="true" /> Show the tab</button>
                {#if record.mode === "bypass" && record.target.kind !== "ssh"}
                  <Checkbox label="Bypass: run everything without asking" checked={resumeAck} onchange={(next) => (resumeAck = next)} />
                {/if}
                <button class="gp-btn" data-variant="primary" disabled={moving || (record.mode === "bypass" && !resumeAck)} onclick={bringBack}>
                  <ArrowRightLeft size={12} aria-hidden="true" /> Bring back to Mavi
                </button>
                {#if resumeError}<span class="w-full text-center text-danger" role="alert">{resumeError}</span>{/if}
              </div>
            </div>
          </div>
        {/key}
      {:else}
        {#key record.key}
          <div class="mavi-resume-wrap">
            <div class="mavi-lane">
              <div class="mavi-resume gp-card flex flex-wrap items-center gap-3 justify-center text-xs text-textMuted">
                <span>{record.conversationId ? "This thread's agent is not running." : "This thread's agent ended before it saved a conversation."}</span>
                <MaviModePicker
                  mode={record.mode as MaviModeId}
                  place="above"
                  requireBypassAck={false}
                  remote={record.target.kind === "ssh"}
                  disabled={moving || resuming}
                  testId="mavi-resume-mode-pill"
                  onSelect={(next) => {
                    resumeAck = false;
                    resumeError = null;
                    return maviStore.setMode(record.key, next, false).catch((e) => {
                      resumeError = e instanceof Error ? e.message : String(e);
                    });
                  }}
                />
                {#if record.mode === "bypass" && record.target.kind !== "ssh"}
                  <Checkbox
                    label="Bypass: run everything without asking"
                    checked={resumeAck}
                    onchange={(next) => (resumeAck = next)}
                  />
                {/if}
                {#if canSummarizeEnded}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="secondary"
                    disabled={!!maviStore.summarizing[record.key]}
                    onclick={() =>
                      void maviStore.summarize(record.key, {
                        engine: maviPrefs.summaryEngine,
                        model: maviPrefs.summaryModel,
                      })}
                  >
                    <Sparkles size={12} aria-hidden="true" /> Summarize work
                  </button>
                {/if}
                <button class="gp-btn" data-variant="primary" disabled={resuming || (record.mode === "bypass" && !resumeAck)} onclick={resume}>
                  {#if record.conversationId}<RotateCcw size={12} aria-hidden="true" /> Resume{:else}<Play size={12} aria-hidden="true" /> Start again{/if}
                </button>
                {#if resumeError}<span class="w-full text-center text-danger" role="alert">{resumeError}</span>{/if}
              </div>
            </div>
          </div>
        {/key}
      {/if}
    {/if}
</section>

<style>
  .mavi-main {
    container-type: inline-size;
  }
  .mavi-pane-split {
    min-width: 300px;
  }
  .mavi-pane-split + :global(.mavi-pane-split) {
    border-left: 1px solid var(--gp-edge-soft);
  }
  .mavi-pane-focused .mavi-head {
    box-shadow: inset 0 2px 0 rgb(var(--c-accent) / 0.7);
  }
  @container (max-width: 740px) {
    .mavi-head-label {
      display: none;
    }
  }
  .mavi-head {
    padding: 0 14px 0 10px;
    height: 44px;
    min-height: 44px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-new-wrap {
    padding: 36px 28px 48px;
  }
  .mavi-new-inner {
    margin: auto 0;
  }
  .mavi-intro {
    max-width: 38rem;
  }
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-resume-wrap {
    padding: 8px 0 16px;
  }
  .mavi-resume {
    padding: 12px 16px;
  }
  .mavi-drop-overlay {
    border: 2px dashed rgb(var(--c-accent) / 0.65);
    background: rgb(var(--c-accent) / 0.08);
  }
  .mavi-mcp-drawer {
    padding: 10px 14px;
    background: rgb(var(--c-surface) / 0.9);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-mcp-list {
    max-height: 11rem;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .mavi-mcp-row {
    padding: 4px 6px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-background) / 0.65);
  }
</style>
