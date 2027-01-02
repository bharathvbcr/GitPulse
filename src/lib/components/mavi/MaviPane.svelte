<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import { onMount, tick, untrack, type Snippet } from "svelte";
  import ArrowRightLeft from "@lucide/svelte/icons/arrow-right-left";
  import CircleAlert from "@lucide/svelte/icons/circle-alert";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
  import Laptop from "@lucide/svelte/icons/laptop";
  import MessagesSquare from "@lucide/svelte/icons/messages-square";
  import PanelLeftClose from "@lucide/svelte/icons/panel-left-close";
  import PanelLeftOpen from "@lucide/svelte/icons/panel-left-open";
  import PanelRightOpen from "@lucide/svelte/icons/panel-right-open";
  import Paperclip from "@lucide/svelte/icons/paperclip";
  import Play from "@lucide/svelte/icons/play";
  import Plug from "@lucide/svelte/icons/plug";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Server from "@lucide/svelte/icons/server";
  import Shuffle from "@lucide/svelte/icons/shuffle";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Square from "@lucide/svelte/icons/square";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import X from "@lucide/svelte/icons/x";
  import { bringBackToMavi, canContinueInTerminal, canContinueWithAgent, continueInTerminal, openShellHere, terminalHolding } from "../../mavi/handoff";
  import { focusTerminalSession } from "../../terminal/sessionFocus";
  import { maviGatePostureBadge } from "../../terminal/dockAgents";
  import { EFFORT_LEVELS, type EffortLevel } from "../../terminal/agentDefaults";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { askConfirm } from "../../stores/modalStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { MAX_MAVI_PANES, maviStore, type MaviComposeRequest } from "../../mavi/store.svelte";
  import { maviClient, type MaviModeId } from "../../mavi/client";
  import {
    MAX_MAVI_ATTACHMENTS,
    attachmentDraftFromInfo,
    mergeAttachments,
    planPathAttachments,
    readBrowserFiles,
  } from "../../mavi/attachments";
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import { openApprovals } from "../../mavi/reduce";
  import { collectChanges, hasAnyChange } from "../../mavi/changes";
  import { backendOf, STATUS_LABEL, statusTone, targetLabel } from "../../mavi/threads";
  import { MANVI_MODE_NOTE } from "../../mavi/manviThread";
  import {
    attachmentsNote,
    canResumeConversation,
    canSteerMidTurn,
    canSwitchModeLive,
    canSwitchModelLive,
    noResumeNote,
    noSteerNote,
    providerLabel,
    takesAttachments,
  } from "../../mavi/providers";
  import { acpLaunchers } from "../../mavi/launchers.svelte";
  import type { AgentModelOption, MaviAgentKind, RemoteFileTarget } from "../../mavi/composerTriggers";
  import { reachesReader } from "../../mavi/onScreen";
  import { maviPrefs } from "../../mavi/prefs.svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { isCommitSearchChord } from "../../views/commitFilter";
  import { LAYERS } from "../../ui/layers";
  import MaviTimeline from "./MaviTimeline.svelte";
  import MaviComposer from "./MaviComposer.svelte";
  import MaviChildTabs from "./MaviChildTabs.svelte";
  import MaviDelegates from "./MaviDelegates.svelte";
  import type { DelegateFormRequest } from "./MaviDelegateForm.svelte";
  import MaviProviderIcon from "./MaviProviderIcon.svelte";
  import MaviProgress from "./MaviProgress.svelte";
  import MaviUsageLimit from "./MaviUsageLimit.svelte";
  import MaviNewThread from "./MaviNewThread.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviMcpStatus from "./MaviMcpStatus.svelte";
  import MaviSessionRulesPopover from "./MaviSessionRulesPopover.svelte";
  import MaviShareContext from "./MaviShareContext.svelte";
  import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
  import Checkbox from "../Checkbox.svelte";
  import Search from "@lucide/svelte/icons/search";

  let {
    paneId,
    threadKey,
    focused,
    paneCount,
    showRailToggle = false,
    railOpen = true,
    changesOpen = false,
    mcpOpen = false,
    headerExtra,
    onFocus,
    onToggleRail,
    onSplit,
    onClose,
    onShowChanges,
    onToggleChanges,
    onOpenMcp,
    onToggleMcp,
    onShowFile,
    onShowTurn,
    onOpenCustomize,
    onRequestEnd,
    onOpenChild,
    onOpenThread,
    onDelegate,
    onContinueWith,
    onComposing,
  }: {
    paneId: string;
    threadKey: string | null;
    focused: boolean;
    paneCount: number;
    showRailToggle?: boolean;
    railOpen?: boolean;
    changesOpen?: boolean;
    mcpOpen?: boolean;
    /** Header controls the page renders once, in the rightmost pane (the customize popover). */
    headerExtra?: Snippet;
    onFocus: () => void;
    onToggleRail?: () => void;
    onSplit: () => void;
    onClose: () => void;
    onShowChanges: () => void;
    onToggleChanges: () => void;
    onOpenMcp?: () => void;
    onToggleMcp?: () => void;
    onShowFile: (path: string) => void;
    onShowTurn: (turn: number) => void;
    onOpenCustomize: () => void;
    onRequestEnd: (request: EndRequest) => void;
    /** Shows a delegated thread beside this one; `toRequest` goes to its open request. */
    onOpenChild: (key: string, toRequest: boolean) => void;
    /** Shows another thread: the one that delegated this, or the other side of a hand-off. */
    onOpenThread: (key: string) => void;
    onDelegate: (request: DelegateFormRequest) => void;
    onContinueWith: (key: string) => void;
    /** Told whether the pane shows the new-thread form, so the page's changes column can step aside. */
    onComposing?: (on: boolean) => void;
  } = $props();

  let composing = $state(false);
  let resumeAck = $state(false);
  let resumeError = $state<string | null>(null);
  let resuming = $state(false);
  let reconnecting = $state(false);
  let reconnectError = $state<string | null>(null);
  /** The thread whose failed replay is being tried again. */
  let reloading = $state<string | null>(null);
  let pendingHandoff = $state<{ agent: MaviAgentKind; launcherId?: string; label: string; model: string | null } | null>(null);

  let paneEl: HTMLElement | undefined = $state();
  let newThreadRef: ReturnType<typeof MaviNewThread> | undefined = $state();
  let timelineRef: ReturnType<typeof MaviTimeline> | undefined = $state();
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
      // Not where a floating dock covers the chat: the dock takes that drop.
      element: () => paneEl ?? null,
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
  let initialAgent = $state<MaviAgentKind | undefined>(undefined);
  let initialLauncherId = $state<string | undefined>(undefined);
  let initialModel = $state<string | undefined>(undefined);
  let handoffAttachments = $state<readonly MaviAttachmentDraft[] | undefined>(undefined);
  let composeId = $state(0);
  /**
   * Whoever filled the form wants to know if it is sent. A form no request opened
   * starts from the kept draft, which may have their text in it.
   */
  let composeSent = $state.raw<((message: string) => void) | undefined>(maviStore.tellOwed);

  /** Shows the new-thread form prefilled; the page routes compose requests to the focused pane. */
  export function compose(request: MaviComposeRequest) {
    composeId = Math.max(composeId + 1, request.id);
    prefill = request.message;
    composeSent = request.onSent;
    preferWorktree = request.newWorktree;
    initialAgent = undefined;
    initialLauncherId = undefined;
    initialModel = undefined;
    handoffAttachments = undefined;
    pendingHandoff = null;
    composing = true;
  }

  export function startFreshThread() {
    composeId += 1;
    composeSent = maviStore.tellOwed;
    prefill = "";
    preferWorktree = false;
    initialAgent = undefined;
    initialLauncherId = undefined;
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
    // Asked before the question: a refusal after "Move to terminal" reads as a failure.
    const can = canContinueInTerminal(record);
    if (!can.ok) {
      toastStore.info(can.reason);
      return;
    }
    // The thread is fixed now: the pane can change thread while the dialog is up.
    const key = record.key;
    const bypass = record.mode === "bypass";
    const ok = await askConfirm({
      title: "Continue in a terminal",
      message:
        `Moves this conversation to a Claude Code tab in the terminal dock, in ${targetLabel(record.target)}. ` +
        "Manvi's agent for it ends first; the terminal resumes the same conversation with the same permission mode" +
        (bypass ? " (Bypass: the tab will ask you to acknowledge it again)." : ".") +
        " You can bring it back to Manvi once the terminal session ends.",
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
    else toastStore.info("No terminal tab is running this conversation now; bring it back to Manvi to continue.");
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
      case "mcp":
        onOpenMcp?.();
        break;
      case "terminal":
        void shellHere();
        break;
      case "handoff":
        void moveToTerminal();
        break;
      case "delegate":
        if (record) onDelegate({ parentKey: record.key, task: (maviStore.drafts[record.key] ?? "").trim() });
        break;
      case "continue":
        if (record) onContinueWith(record.key);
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

  function handlePickAgentModel(option: AgentModelOption) {
    pendingHandoff = {
      agent: option.agent,
      launcherId: option.launcherId,
      label: option.agent === "agy" ? "Antigravity" : providerLabel(option.agent, option.launcherId, acpLaunchers.profiles),
      model: option.model,
    };
  }

  function confirmHandoff() {
    if (!pendingHandoff) return;
    const chosen = pendingHandoff;
    const draft = record ? (maviStore.drafts[record.key] ?? "").trim() : "";
    composeId += 1;
    composeSent = maviStore.tellOwed;
    prefill = draft;
    preferWorktree = false;
    initialAgent = chosen.agent;
    initialLauncherId = chosen.launcherId;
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

  /** Says why this thread's agent takes no files; true when it was said. */
  function refusesFiles(): boolean {
    if (!filesNote) return false;
    toastStore.info(filesNote);
    return true;
  }

  async function pickFilesForThread(key: string) {
    if (refusesFiles()) return;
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
    if (paths.length === 0 || refusesFiles()) return;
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
    if (refusesFiles()) return;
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
  let remoteTarget = $derived<RemoteFileTarget | null>(
    record?.target.kind === "ssh"
      ? { host: record.target.host, dir: record.target.dir, runnerId: record.target.runner_id ?? null }
      : null,
  );
  let backend = $derived(record ? backendOf(record) : "claude");
  let capabilities = $derived(summary?.capabilities ?? record?.capabilities ?? null);
  let agentName = $derived(providerLabel(backend, record?.launcherId, acpLaunchers.profiles));
  /** Why this thread's agent takes no files, or null when it does. */
  let filesNote = $derived(record && !takesAttachments(backend, capabilities) ? attachmentsNote(agentName) : null);
  /** Whether the active turn accepts mid-turn steering (Codex while working, never during approval). */
  let canSteer = $derived(canSteerMidTurn(backend) && summary?.phase === "working");
  /** Why mid-turn steering is unavailable for this thread's agent, or null when supported. */
  let steerNote = $derived(record && !canSteerMidTurn(backend) ? noSteerNote(agentName) : null);
  let resumable = $derived(!!record?.conversationId && canResumeConversation(backend, capabilities));
  let canLiveMode = $derived(canSwitchModeLive(backend, capabilities));
  let canLiveModel = $derived(canSwitchModelLive(backend, capabilities));
  let parentThread = $derived(record?.parentKey ? (maviStore.record(record.parentKey) ?? null) : null);
  let cameFrom = $derived(record?.handedOffFrom ? (maviStore.record(record.handedOffFrom) ?? null) : null);
  let wentTo = $derived(record?.handedOffTo ? (maviStore.record(record.handedOffTo) ?? null) : null);
  let continuable = $derived(record ? canContinueWithAgent(record) : { ok: false as const, reason: "" });
  let runsClaude = $derived(backend === "claude");
  let moved = $derived(!!record?.movedToTerminalAt);
  let movable = $derived(record ? canContinueInTerminal(record) : { ok: false as const, reason: "" });
  let working = $derived(summary?.phase === "working" || summary?.phase === "approval");
  let disconnected = $derived(summary?.phase === "disconnected");
  let running = $derived(!!summary && summary.phase !== "ended" && summary.phase !== "disconnected");

  async function reconnectNow() {
    if (!record || reconnecting) return;
    reconnecting = true;
    reconnectError = null;
    try {
      await maviStore.reconnect(record.key);
    } catch (e) {
      reconnectError = e instanceof Error ? e.message : String(e);
    } finally {
      reconnecting = false;
    }
  }
  let approvals = $derived(thread ? openApprovals(thread) : []);
  let status = $derived(record ? maviStore.status(record) : null);
  let maviGateBadge = $derived(maviGatePostureBadge(summary));
  let replayError = $derived(record ? (maviStore.replayErrors[record.key] ?? null) : null);
  let hasChanges = $derived(thread ? hasAnyChange(thread) : false);
  let changedFileCount = $derived(thread ? collectChanges(thread, root, { kind: "thread" }).length : 0);
  let mcpServers = $derived(thread?.mcpServers ?? []);
  let mcpFailedCount = $derived(
    mcpServers.filter((s) => {
      const st = s.status.toLowerCase();
      return st === "failed" || st === "error" || st === "disconnected";
    }).length,
  );
  let mcpNeedsAuthCount = $derived(
    mcpServers.filter((s) => {
      const st = s.status.toLowerCase();
      return st === "needs-auth" || st === "needs_auth";
    }).length,
  );
  let mcpTone = $derived<"danger" | "warn" | "ok" | "neutral">(
    mcpFailedCount > 0 ? "danger" : mcpNeedsAuthCount > 0 ? "warn" : mcpServers.length > 0 ? "ok" : "neutral",
  );
  let mcpTitle = $derived(
    mcpFailedCount > 0
      ? `MCP servers: ${mcpFailedCount} failed`
      : mcpNeedsAuthCount > 0
        ? `MCP servers: ${mcpNeedsAuthCount} need you to sign in`
        : "MCP servers",
  );
  // Healthy servers take no room in the header, unless the person asked for
  // their status there (`showMcpStatus`), which opens the panel itself.
  let showMcpPill = $derived(
    runsClaude && !maviPrefs.showMcpStatus && (mcpFailedCount > 0 || mcpNeedsAuthCount > 0 || (focused && mcpOpen)),
  );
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
  /** Cards waiting on the reader: permission requests and the agent's open questions. */
  const PENDING_PROMPT = '.mavi-approval[data-request], .mavi-question[data-state="open"][data-request]';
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
      for (const el of paneEl.querySelectorAll<HTMLElement>(PENDING_PROMPT)) observer.observe(el);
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
  export function reviewApproval() {
    if (!paneEl) return;
    const target =
      [...paneEl.querySelectorAll<HTMLElement>(PENDING_PROMPT)].find((el) => !onScreen.has(el.dataset.request ?? "")) ??
      paneEl.querySelector<HTMLElement>(PENDING_PROMPT);
    target?.scrollIntoView({ block: "center", behavior: "smooth" });
    target?.focus({ preventScroll: true });
  }

  async function reload(key: string) {
    // Another thread's retry may still be under way: it does not hold this one up.
    if (reloading === key) return;
    reloading = key;
    try {
      await maviStore.reload(key);
    } finally {
      if (reloading === key) reloading = null;
    }
  }

  /** The task was given to another agent, so the draft it came from is done with. */
  export function taskDelegated(task: string) {
    composerRef?.clearIf(task);
  }

  async function resume() {
    if (!record || resuming) return;
    resuming = true;
    resumeError = null;
    try {
      const ack = record.mode === "bypass" ? resumeAck : false;
      if (record.conversationId && backend === "claude") {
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

  /**
   * ⌘F with this pane in use finds in its conversation. Heard on the document,
   * before the app's window handler gives the chord to the view bar's field,
   * which keeps it everywhere else.
   */
  function onFindChord(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || !isCommitSearchChord(event)) return;
    if (!focused || showNew || !timelineRef || !reachesReader(paneEl)) return;
    const target = event.target;
    const inPane = target instanceof Node && paneEl?.contains(target) === true;
    if (!inPane && target !== document.body) return;
    event.preventDefault();
    timelineRef.openFind();
  }

  // The message search opened this thread: its find field starts on the words,
  // once, when the conversation is there to look in.
  $effect(() => {
    const find = maviStore.pendingFind;
    if (!find || !focused || showNew || find.key !== record?.key || !timelineRef) return;
    const timeline = timelineRef;
    untrack(() => {
      maviStore.pendingFind = null;
      timeline.openFind(find.query);
    });
  });

  onMount(() => {
    document.addEventListener("keydown", onFindChord);
    return () => document.removeEventListener("keydown", onFindChord);
  });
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
          <div class="flex items-center gap-2 min-w-0 overflow-hidden">
            <span class="text-xs font-medium text-textPrimary truncate min-w-0">{record.title}</span>
            <MaviProviderIcon {backend} size={13} label={agentName} />
            {#if status}
              {@const tone = statusTone(status)}
              <span class="gp-chip shrink-0" data-tone={tone === "muted" ? "neutral" : tone}>
                {STATUS_LABEL[status]}
              </span>
            {/if}
            {#if maviGateBadge}
              <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" title={maviGateBadge.title} data-testid="mavi-thread-no-gate">{maviGateBadge.label}</span>
            {/if}
          </div>
          <div class="mavi-meta flex items-center gap-1.5 text-micro text-textMuted min-w-0 whitespace-nowrap overflow-hidden">
            {#if record.target.kind === "ssh"}<Server size={10} aria-hidden="true" />{:else}<Laptop size={10} aria-hidden="true" />{/if}
            <span class="truncate font-mono min-w-0" class:mavi-meta-target={!!record.parentKey || !!cameFrom} title={record.target.kind === "ssh" ? `${record.target.host}:${record.target.dir}` : record.target.root}>{targetLabel(record.target)}</span>
            {#if record.parentKey}
              {#if parentThread}
                <button
                  type="button"
                  class="mavi-crumb inline-flex items-center gap-1 min-w-0"
                  title="Open the thread that delegated this one"
                  data-testid="mavi-delegated-by"
                  onclick={() => onOpenThread(parentThread.key)}
                >
                  <CornerDownRight size={10} class="shrink-0" aria-hidden="true" />
                  <span class="truncate">Delegated by {parentThread.title}</span>
                </button>
              {:else}
                <span class="truncate">Delegated by a thread no longer in the list</span>
              {/if}
            {:else if cameFrom}
              <button type="button" class="mavi-crumb inline-flex items-center gap-1 min-w-0" title="Open the thread this one continues" onclick={() => onOpenThread(cameFrom.key)}>
                <Shuffle size={10} class="shrink-0" aria-hidden="true" />
                <span class="truncate">Continues from {providerLabel(backendOf(cameFrom), cameFrom.launcherId, acpLaunchers.profiles)}</span>
              </button>
            {/if}
            {#if thread?.model}<span>· {thread.model}</span>{/if}
            {#if record.effort}<span>· {record.effort} effort</span>{/if}
            {#if summary && summary.cost_usd > 0}<span>· ${summary.cost_usd.toFixed(2)}</span>{/if}
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if record.target.kind === "local"}
            <button class="mavi-head-extra gp-icon-btn" aria-label="Open a terminal here" title="Open a shell in this thread's worktree, in the terminal dock" onclick={shellHere}>
              <SquareTerminal size={14} aria-hidden="true" />
            </button>
            {#if !moved}
              <button
                class="mavi-head-extra gp-icon-btn"
                disabled={!continuable.ok}
                aria-label="Continue with another agent"
                title={continuable.ok ? "Continue with another agent, in the same worktree" : continuable.reason}
                data-testid="mavi-continue-with"
                onclick={() => onContinueWith(record.key)}
              >
                <Shuffle size={14} aria-hidden="true" />
              </button>
            {/if}
            {#if !moved && backend === "claude"}
              <button
                class="mavi-head-extra gp-btn"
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
          {#if running && (thread?.sessionRules.length ?? 0) > 0}
            <MaviSessionRulesPopover
              rules={thread!.sessionRules}
              onRevoke={(ruleId) => maviStore.revokeRule(record.key, ruleId)}
              onClearAll={() => maviStore.clearRules(record.key)}
            />
          {/if}
          {#if running}
            <button
              class="mavi-head-extra gp-btn"
              data-variant="ghost"
              data-size="sm"
              aria-label="End agent"
              title={canResumeConversation(backend, capabilities) ? "End this thread's agent process; the conversation can be resumed" : "End this thread's agent process; it can't resume the conversation"}
              onclick={openEndDialog}
            >
              <Square size={11} aria-hidden="true" /> <span class="mavi-head-label">End agent</span>
            </button>
          {/if}
        </div>
      {:else}
        <div class="flex-1 text-xs font-medium text-textPrimary">Manvi</div>
      {/if}
      <div class="flex items-center gap-1.5 shrink-0">
        {#if record && !showNew && showMcpPill}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            aria-label={`MCP servers (${mcpServers.length})`}
            aria-pressed={focused && mcpOpen}
            title={mcpTitle}
            data-testid="mavi-mcp-pill"
            data-mcp-tone={mcpTone}
            onclick={() => {
              onFocus();
              onToggleMcp?.();
            }}
          >
            <Plug size={12} aria-hidden="true" />
            <span class="mavi-head-label">MCP</span>
            <span class="gp-chip" data-kind="count" data-tone={mcpTone}>{mcpServers.length}</span>
          </button>
        {/if}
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
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Find in conversation"
            title="Find in conversation ({shortcutTextLabel('⌘F', $hostPlatform.os)})"
            disabled={!thread}
            data-testid="mavi-find-btn"
            onclick={() => timelineRef?.openFind()}
          >
            <Search size={14} aria-hidden="true" />
          </button>
          {#if maviPrefs.showMcpStatus && thread}<MaviMcpStatus
              servers={thread.mcpServers}
              onOpenPanel={runsClaude && onOpenMcp
                ? () => {
                    onFocus();
                    onOpenMcp?.();
                  }
                : undefined}
            />{/if}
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
                Start with Claude Code, Codex or Antigravity as a live timeline — file reads, commands, edits, and inline permission requests alongside every changed file.
              </p>
            </div>
          {:else}
            <h1 class="text-sm font-semibold text-textPrimary">Start a new thread</h1>
          {/if}
          {#key composeId}
            <MaviNewThread
              bind:this={newThreadRef}
              {prefill}
              onSent={composeSent}
              {preferWorktree}
              {initialAgent}
              {initialLauncherId}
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
          {focused}
          bind:this={timelineRef}
          {thread}
          {root}
          {working}
          readOnly={!running || replayError !== null}
          historyStatus={replayError !== null
            ? { status: "unavailable", reason: "Earlier messages in this conversation couldn't be loaded." }
            : (maviStore.historyStatus[record.key] ?? null)}
          autoScroll={maviPrefs.autoScroll}
          showThinking={maviPrefs.showThinking}
          expandTools={maviPrefs.expandTools}
          showTurnMeta={maviPrefs.showTurnMeta}
          textSize={maviPrefs.textSize}
          messageStyle={maviPrefs.messageStyle}
          workSummary={record.workSummary ?? null}
          summarizing={!!maviStore.summarizing[record.key]}
          summaryError={maviStore.summaryErrors[record.key] ?? null}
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
      {#if replayError !== null}
        <div class="mavi-lane w-full pt-2">
          <div class="gp-notice" data-tone="danger" role="alert" data-testid="mavi-replay-error">
            <CircleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" aria-hidden="true" />
            <div class="min-w-0 flex-1 break-words">Couldn't load the conversation so far: {replayError}</div>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={reloading === record.key} onclick={() => void reload(record.key)}>
              {reloading === record.key ? "Trying…" : "Try again"}
            </button>
          </div>
        </div>
      {/if}
      {#if maviStore.errors[record.key]}
        <div class="mavi-lane w-full pt-2">
          <div class="gp-notice" data-tone="danger" role="alert" data-testid="mavi-pane-error">
            <CircleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" aria-hidden="true" />
            <div class="min-w-0 flex-1 break-words">{maviStore.errors[record.key]}</div>
            <button type="button" class="gp-icon-btn shrink-0" aria-label="Dismiss" title="Dismiss" onclick={() => maviStore.clearError(record.key)}>
              <X size={12} aria-hidden="true" />
            </button>
          </div>
        </div>
      {/if}
      {#if thread}
        <MaviProgress {thread} />
      {/if}
      <MaviChildTabs threadKey={record.key} onAsk={(text) => maviStore.send(record.key, text)} />
      {#if backend !== "manvi"}
        <MaviDelegates
          threadKey={record.key}
          {running}
          onOpen={onOpenChild}
          onReview={(id) => onDelegate({ parentKey: record.key, task: "", reviewOf: id })}
        />
      {/if}
      {#if running}
        {#if summary?.limit_resets_at_ms}
          {#key summary.limit_resets_at_ms}
            <MaviUsageLimit
              resetsAt={summary.limit_resets_at_ms}
              resume={summary.resume}
              onLater={() => maviStore.setResume(record.key, true)}
              onNow={() => maviStore.send(record.key, "Continue from where you left off.")}
              onCancel={() => maviStore.setResume(record.key, false)}
            />
          {/key}
        {/if}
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
            {backend}
            onChangeMode={canLiveMode ? (next, ack) => maviStore.setMode(record.key, next, ack) : undefined}
            model={record.model}
            availableModels={capabilities?.available_models ?? []}
            onChangeModel={canLiveModel ? (next) => maviStore.setModel(record.key, next) : undefined}
            effort={record.effort ?? null}
            onChangeEffort={record.backend ? undefined : (next) => maviStore.setEffort(record.key, next)}
            sendKey={maviPrefs.sendKey}
            textSize={maviPrefs.textSize}
            repoPath={root}
            remoteTarget={remoteTarget}
            commandRoot={runsClaude ? root : null}
            listedCommands={runsClaude ? (thread ?? null) : null}
            touchedFiles={summary?.touched ?? []}
            {pendingHandoff}
            claude={runsClaude}
            attachmentsNote={filesNote}
            {canSteer}
            {steerNote}
            onConfirmHandoff={confirmHandoff}
            onDismissHandoff={() => (pendingHandoff = null)}
            onSlashAction={handleSlashAction}
            onPickAgentModel={handlePickAgentModel}
            onSend={(text, attachments) => maviStore.send(record.key, text, attachments)}
            onSteer={(text, attachments) => maviStore.steer(record.key, text, attachments)}
            onSteerQueued={(i) => maviStore.steerQueued(record.key, i)}
            onStop={() => maviStore.interrupt(record.key)}
            onUnqueue={(i) => maviStore.unqueue(record.key, i)}
            onEditQueued={(i, text) => maviStore.editQueued(record.key, i, text)}
            threadKey={record.key}
            onLeaveQueueEdit={(key, words) => maviStore.addToDraft(key, words)}
            onMoveQueued={(from, to) => maviStore.moveQueued(record.key, from, to)}
            onReviewApproval={reviewApproval}
          />
        {/key}
      {:else if disconnected}
        {#key record.key}
          <div class="mavi-resume-wrap">
            <div class="mavi-lane">
              <div class="mavi-resume gp-card flex flex-wrap items-center gap-3 justify-center text-xs text-textMuted">
                <span>Connection to the host was lost. Reconnect to reattach to this remote session.</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  disabled={reconnecting}
                  onclick={reconnectNow}
                >
                  <RotateCcw size={12} aria-hidden="true" /> {reconnecting ? "Reconnecting…" : "Reconnect"}
                </button>
                {#if reconnectError}<span class="w-full text-center text-danger" role="alert">{reconnectError}</span>{/if}
              </div>
            </div>
          </div>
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
                  {backend}
                  limitNote={backend === "manvi" ? MANVI_MODE_NOTE : undefined}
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
                {#if !record.backend}
                  <select
                    class="gp-select text-meta min-w-0 max-w-28"
                    data-size="sm"
                    data-testid="mavi-moved-effort"
                    aria-label="Reasoning effort"
                    title="The reasoning effort this thread uses when brought back"
                    value={record.effort ?? ""}
                    disabled={moving || resuming}
                    onchange={(event) => {
                      resumeError = null;
                      const next = (event.currentTarget.value || null) as EffortLevel | null;
                      void maviStore.setEffort(record.key, next).catch((e) => {
                        resumeError = e instanceof Error ? e.message : String(e);
                      });
                    }}
                  >
                    <option value="">Default effort</option>
                    {#each EFFORT_LEVELS as level (level)}
                      <option value={level}>{level}</option>
                    {/each}
                  </select>
                {/if}
                <button class="gp-btn" onclick={showTerminalTab}><SquareTerminal size={12} aria-hidden="true" /> Show the tab</button>
                {#if record.mode === "bypass" && record.target.kind !== "ssh"}
                  <Checkbox label="Bypass: run everything without asking" checked={resumeAck} onchange={(next) => (resumeAck = next)} />
                {/if}
                <button class="gp-btn" data-variant="primary" disabled={moving || (record.mode === "bypass" && !resumeAck)} onclick={bringBack}>
                  <ArrowRightLeft size={12} aria-hidden="true" /> Bring back to Manvi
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
                <span>
                  {#if wentTo}
                    {providerLabel(backendOf(wentTo), wentTo.launcherId, acpLaunchers.profiles)} took this over in another thread.
                  {:else if !canResumeConversation(backend, capabilities)}
                    {noResumeNote(agentName)}
                  {:else if !record.conversationId}
                    This thread's agent ended before it saved a conversation.
                  {:else if maviStore.historyStatus[record.key]?.status === "found"}
                    Showing the saved transcript, read-only. Resume to continue.
                  {:else}
                    This thread's agent is not running.
                  {/if}
                </span>
                {#if wentTo}
                  <button type="button" class="gp-btn" onclick={() => onOpenThread(wentTo.key)}>Open that thread</button>
                {/if}
                <MaviModePicker
                  mode={record.mode as MaviModeId}
                  place="above"
                  requireBypassAck={false}
                  remote={record.target.kind === "ssh"}
                  {backend}
                  limitNote={backend === "manvi" ? MANVI_MODE_NOTE : undefined}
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
                {#if !record.backend}
                  <select
                    class="gp-select text-meta min-w-0 max-w-28"
                    data-size="sm"
                    data-testid="mavi-resume-effort"
                    aria-label="Reasoning effort"
                    title="The reasoning effort this thread uses when resumed"
                    value={record.effort ?? ""}
                    disabled={moving || resuming}
                    onchange={(event) => {
                      resumeError = null;
                      const next = (event.currentTarget.value || null) as EffortLevel | null;
                      void maviStore.setEffort(record.key, next).catch((e) => {
                        resumeError = e instanceof Error ? e.message : String(e);
                      });
                    }}
                  >
                    <option value="">Default effort</option>
                    {#each EFFORT_LEVELS as level (level)}
                      <option value={level}>{level}</option>
                    {/each}
                  </select>
                {/if}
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
                {#if continuable.ok && !wentTo}
                  <button type="button" class="gp-btn" onclick={() => onContinueWith(record.key)}>
                    <Shuffle size={12} aria-hidden="true" /> Continue with another agent
                  </button>
                {/if}
                <button class="gp-btn" data-variant="primary" disabled={resuming || (record.mode === "bypass" && !resumeAck)} onclick={resume}>
                  {#if resumable}<RotateCcw size={12} aria-hidden="true" /> Resume{:else}<Play size={12} aria-hidden="true" /> {canResumeConversation(backend, capabilities) ? "Start again" : "Start a new agent here"}{/if}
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
  /* A pane beside others: the title and who delegated it come first. What is
     hidden is still a command (/terminal, /handoff, /continue, /end), and a
     thread with no composer offers its next step in the card below. */
  @container (max-width: 480px) {
    .mavi-head-extra,
    .mavi-meta-target {
      display: none;
    }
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
  .mavi-crumb {
    border-radius: var(--gp-r-sm);
    text-decoration: underline;
    text-decoration-color: rgb(var(--c-text-faint));
    text-underline-offset: 2px;
  }
  .mavi-crumb:hover {
    color: rgb(var(--c-text));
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
</style>
