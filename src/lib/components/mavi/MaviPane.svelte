<script lang="ts" module>
  import type { OwnedMaviWorktree } from "../../mavi/threads";

  /** What the page's end-agent dialog needs about the thread a pane asks to end. */
  export interface EndRequest {
    key: string;
    title: string;
    working: boolean;
    hasActivity: boolean;
    ownedWorktree: OwnedMaviWorktree | null;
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
  import { formatError } from "../../ui/formatError";
  import { onMount, tick, type Snippet } from "svelte";
  import {
    ArrowRightLeft,
    Columns2,
    GitBranch,
    GitPullRequest,
    Laptop,
    MessagesSquare,
    PanelLeftClose,
    PanelLeftOpen,
    PanelRightOpen,
    Paperclip,
    Play,
    Puzzle,
    RotateCcw,
    Search,
    Server,
    ShieldAlert,
    Sparkles,
    Square,
    SquareTerminal,
    X,
  } from "@lucide/svelte";
  import { deriveGovernanceSummary, harnessStore } from "../../stores/harnessStore";
  import { manviFocusHint } from "../../ui/manviFocus";
  import { openManviFocus } from "../../ui/openManviFocus";
  import { bringBackToMavi, canContinueInTerminal, continueInTerminal, openShellHere, terminalHolding } from "../../mavi/handoff";
  import { formatContextHeader, isHighContext, isRateLimited, isRateLimitWarning } from "../../mavi/telemetry";
  import { focusTerminalSession } from "../../terminal/sessionFocus";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { askConfirm } from "../../stores/modalStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import MaviErrorNotice from "./MaviErrorNotice.svelte";
  import { MAX_MAVI_PANES, maviStore, type MaviComposeRequest } from "../../mavi/store.svelte";
  import { maviClient, type MaviModeId } from "../../mavi/client";
  import { harnessIconKind } from "../../mavi/harnesses";
  import {
    MAX_MAVI_ATTACHMENTS,
    attachmentDraftFromInfo,
    mergeAttachments,
    planPathAttachments,
    readBrowserFiles,
  } from "../../mavi/attachments";
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import { openApprovals } from "../../mavi/reduce";
  import {
    REQUEST_CARD_SELECTOR,
    dispatchPaneKeymapAction,
  } from "../../mavi/approvalGuard";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { collectChanges, hasAnyChange } from "../../mavi/changes";
  import { STATUS_LABEL, backendLabel, ownedMaviWorktreeOf, statusTone, targetLabel } from "../../mavi/threads";
  import { maviGitStatus } from "../../mavi/gitStatus.svelte";
  import { threadRepoPath } from "../../mavi/gitStatus";
  import { maviPrefs, type MaviDefaultAgent } from "../../mavi/prefs.svelte";
  import { formatUsd } from "../../insights/spendHud";
  import { isEffortLevel, type EffortLevel } from "../../terminal/agentDefaults";
  import { LAYERS } from "../../ui/layers";
  import MaviTimeline from "./MaviTimeline.svelte";
  import MaviComposer from "./MaviComposer.svelte";
  import MaviChildTabs from "./MaviChildTabs.svelte";
  import MaviProgress from "./MaviProgress.svelte";
  import MaviNewThread from "./MaviNewThread.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviShareContext from "./MaviShareContext.svelte";
  import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
  import MaviRateLimitBar from "./MaviRateLimitBar.svelte";
  import Checkbox from "../Checkbox.svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import LauncherIcon from "../LauncherIcon.svelte";

  let {
    paneId,
    threadKey,
    focused,
    paneCount,
    showRailToggle = false,
    railOpen = true,
    changesOpen = false,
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
  let pendingHandoff = $state<{ agent: MaviDefaultAgent; model: string | null } | null>(null);
  let governance = $derived(deriveGovernanceSummary($harnessStore));
  let governanceTitle = $derived(
    `Manvi policy: ${governance.summary}\n${
      $currentRepoPath ? manviFocusHint("activity") : "Open a repository to see its policy activity."
    }`,
  );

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
  let initialRepoPath = $state<string | undefined>(undefined);
  let initialBaseBranch = $state<string | undefined>(undefined);
  let initialBranchName = $state<string | undefined>(undefined);
  let initialAgent = $state<MaviDefaultAgent | undefined>(undefined);
  let initialModel = $state<string | undefined>(undefined);
  let handoffAttachments = $state<readonly MaviAttachmentDraft[] | undefined>(undefined);
  let composeId = $state(0);

  /** Shows the new-thread form prefilled; the page routes compose requests to the focused pane. */
  export function compose(request: MaviComposeRequest) {
    composeId = Math.max(composeId + 1, request.id);
    prefill = request.message;
    preferWorktree = request.newWorktree;
    initialRepoPath = request.repoPath;
    initialBaseBranch = request.baseBranch;
    initialBranchName = request.branchName;
    initialAgent = undefined;
    initialModel = undefined;
    handoffAttachments = request.attachments?.length ? [...request.attachments] : undefined;
    pendingHandoff = null;
    composing = true;
  }

  export function startFreshThread() {
    composeId += 1;
    prefill = "";
    preferWorktree = false;
    initialRepoPath = undefined;
    initialBaseBranch = undefined;
    initialBranchName = undefined;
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
    onRequestEnd({
      key: record.key,
      title: record.title,
      working,
      hasActivity,
      ownedWorktree: ownedMaviWorktreeOf(record),
    });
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

  function handlePickAgentModel(nextAgent: MaviDefaultAgent, nextModel: string | null): void | Promise<void> {
    const isLiveClaude = Boolean(
      record &&
        summary &&
        summary.phase !== "ended" &&
        (summary.backend ?? record.backend ?? "claude") === "claude",
    );
    if (nextAgent === "claude" && isLiveClaude && record) {
      pendingHandoff = null;
      return maviStore.setModel(record.key, nextModel);
    }
    pendingHandoff = { agent: nextAgent, model: nextModel };
  }

  async function reconfigureThread(next: { model: string | null; effort: EffortLevel | null }) {
    if (!record) return;
    await maviStore.reconfigure(record.key, next);
  }

  async function confirmHandoff() {
    if (!pendingHandoff) return;
    const chosen = pendingHandoff;
    if (chosen.agent === "claude" && record && isClaudeThread) {
      try {
        await maviStore.reconfigure(record.key, { model: chosen.model ?? null });
        pendingHandoff = null;
      } catch (e) {
        toastStore.warning(formatError(e));
      }
      return;
    }
    const draft = record ? (maviStore.drafts[record.key] ?? "").trim() : "";
    composeId += 1;
    prefill = draft;
    preferWorktree = false;
    initialRepoPath = undefined;
    initialBaseBranch = undefined;
    initialBranchName = undefined;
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

  const SSH_DIR_REJECT_MSG =
    "Directory attachments are not supported on remote SSH threads; attach individual files instead.";

  function filterSshDirectories(key: string, items: readonly MaviAttachmentDraft[]): MaviAttachmentDraft[] {
    const rec = maviStore.record(key);
    if (rec?.target.kind !== "ssh") return [...items];
    const allowed = items.filter((item) => item.kind !== "directory");
    if (allowed.length < items.length) {
      toastStore.warning(SSH_DIR_REJECT_MSG);
    }
    return allowed;
  }

  async function pickFilesForThread(key: string) {
    try {
      const picked = await maviClient.pickFiles(root ?? $currentRepoPath);
      if (picked.length === 0) return;
      const targetRoot = targetRootFor(key);
      const drafts = filterSshDirectories(
        key,
        picked.map((info) => attachmentDraftFromInfo(info, targetRoot)),
      );
      if (drafts.length === 0) return;
      mergeDraftAttachments(key, drafts);
    } catch (e) {
      toastStore.warning(`Couldn't pick files: ${describeError(e, "mavi")}`);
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
      const drafts = filterSshDirectories(
        key,
        inspected.map((info) => attachmentDraftFromInfo(info, targetRoot)),
      );
      mergeDraftAttachments(key, drafts, skipped);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${describeError(e, "mavi")}`);
    }
  }

  async function attachBrowserFilesToThread(key: string, files: FileList | readonly File[]) {
    try {
      const drafts = await readBrowserFiles(files);
      mergeDraftAttachments(key, drafts);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${describeError(e, "mavi")}`);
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
  let activeHarness = $derived(record ? maviStore.harnessOf(record) : null);
  let activeHarnessIcon = $derived(activeHarness ? harnessIconKind(activeHarness.id) : null);
  let liveModeSwitchDisabledReason = $derived(
    activeHarness && !activeHarness.capabilities.supportsLiveModeSwitch
      ? `${activeHarness.label} does not support live permission mode switching`
      : null,
  );
  let summary = $derived(record ? maviStore.summaryOf(record) : null);
  let thread = $derived(record ? maviStore.timelines[record.key] : undefined);
  let telemetry = $derived(summary?.context_telemetry ?? thread?.contextTelemetry ?? null);
  let contextHeader = $derived(formatContextHeader(telemetry));
  let root = $derived(record?.target.kind === "local" ? record.target.root : null);
  let isRemote = $derived(record?.target.kind === "ssh");
  let moved = $derived(!!record?.movedToTerminalAt);
  let movable = $derived(record ? canContinueInTerminal(record) : { ok: false as const, reason: "" });
  let working = $derived(summary?.phase === "working" || summary?.phase === "approval");
  let rateLimited = $derived(summary?.phase === "rate_limited");
  let rateLimit = $derived(rateLimited ? (summary?.rate_limit ?? null) : null);
  let reconnecting = $derived(summary?.phase === "reconnecting" || !!summary?.reconnecting);
  let running = $derived(!!summary && summary.phase !== "ended");
  let isClaudeThread = $derived((activeHarness ? activeHarness.id === "claude" : true) && (!summary || summary.backend === "claude"));
  let reconfiguring = $derived(record ? !!maviStore.reconfiguring[record.key] : false);
  let reconfigureBlockedReason = $derived.by(() => {
    if (!record) return null;
    if (summary && (summary.phase === "working" || summary.phase === "approval")) {
      return "Wait for this turn to finish or stop it first before changing model or effort.";
    }
    if (summary && summary.background_tasks > 0) {
      return "Wait for running background tasks to finish before changing model or effort.";
    }
    if (!record.conversationId && !summary?.conversation_id) {
      return "Wait for the conversation to initialize before changing model or effort.";
    }
    return null;
  });
  let uploading = $derived(record ? maviStore.uploading[record.key] ?? null : null);
  let approvals = $derived(thread ? openApprovals(thread) : []);
  let status = $derived(record ? maviStore.status(record) : null);
  let fallbackBranch = $derived(
    root && $currentRepoPath && root.replace(/[\\/]+$/, "") === $currentRepoPath.replace(/[\\/]+$/, "")
      ? $repoStore.currentBranch || null
      : null,
  );
  let gitStatus = $derived(record ? maviGitStatus.statusFor(record, fallbackBranch) : null);
  $effect(() => {
    const repo = threadRepoPath(record);
    if (repo) maviGitStatus.ensureRepos([repo]);
  });
  let hasChanges = $derived(thread ? hasAnyChange(thread) : false);
  let changedFileCount = $derived(thread ? collectChanges(thread, root, { kind: "thread" }).length : 0);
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
      for (const el of paneEl.querySelectorAll<HTMLElement>(REQUEST_CARD_SELECTOR)) observer.observe(el);
    });
    return () => {
      cancelled = true;
      observer?.disconnect();
      onScreen = new Set();
    };
  });
  let offScreenApprovals = $derived(approvals.filter((a) => !onScreen.has(a.approval?.requestId ?? "")).length);

  // Pane-scoped dispatch for global `mavi.approve` / `mavi.deny` shortcuts:
  // ignores unfocused panes, hidden panes, panes inside an `[inert]` ancestor
  // (e.g. behind the terminal dock), and off-screen request cards.
  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      dispatchPaneKeymapAction(
        paneEl,
        focused,
        onScreen,
        rawEvent,
        typeof document !== "undefined" ? document.activeElement : null,
      );
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });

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
  async function reviewApproval() {
    const nextApproval =
      approvals.find((a) => !onScreen.has(a.approval?.requestId ?? "")) ??
      approvals[0];
    const requestId = nextApproval?.approval?.requestId;
    if (requestId && timelineRef) {
      const scrolled = await timelineRef.scrollToApproval(requestId);
      if (scrolled) return;
    }
    if (!paneEl) return;
    const cards = [...paneEl.querySelectorAll<HTMLElement>(REQUEST_CARD_SELECTOR)];
    const target = cards.find((el) => !onScreen.has(el.dataset.request ?? "")) ?? cards[0];
    target?.scrollIntoView({ block: "center", behavior: "smooth" });
    target?.focus({ preventScroll: true });
  }

  async function resume() {
    if (!record || resuming) return;
    resuming = true;
    resumeError = null;
    try {
      const ack = record.mode === "bypass" ? resumeAck : false;
      if (record.backend === "claude" && record.conversationId) {
        // Refuses while a terminal tab still runs this conversation.
        const result = await bringBackToMavi(record.key, ack);
        if (!result.ok) resumeError = result.reason;
        else resumeAck = false;
      } else {
        await maviStore.resume(record.key, ack);
        resumeAck = false;
      }
    } catch (e) {
      resumeError = describeError(e, "mavi");
    } finally {
      resuming = false;
    }
  }

  function handleWindowKeydown(event: KeyboardEvent) {
    if (focused && (event.metaKey || event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "f" && !showNew && record && thread) {
      event.preventDefault();
      timelineRef?.openFind();
    }
  }

  onMount(() => {
    window.addEventListener("keydown", handleWindowKeydown);
    return () => window.removeEventListener("keydown", handleWindowKeydown);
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
        {@const displayCost = summary && summary.cost_usd > 0 ? summary.cost_usd : (record.costUsd ?? 0)}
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
            {#if activeHarness}
              <span class="inline-flex items-center gap-1 text-textPrimary/85 shrink-0" data-testid="mavi-pane-harness">
                {#if activeHarnessIcon}
                  <LauncherIcon kind={activeHarnessIcon} size={11} />
                {:else}
                  <Puzzle size={11} class="text-textMuted shrink-0" aria-hidden="true" />
                {/if}
                <span>{activeHarness.label}</span>
              </span>
              <span aria-hidden="true">·</span>
            {:else}
              <span class="shrink-0 font-medium text-textSecondary">{backendLabel(record)}</span>
              <span>·</span>
            {/if}
            {#if record.target.kind === "ssh"}<Server size={10} aria-hidden="true" />{:else}<Laptop size={10} aria-hidden="true" />{/if}
            <span class="truncate font-mono min-w-0" title={record.target.kind === "ssh" ? `${record.target.host}:${record.target.dir}` : record.target.root}>{targetLabel(record.target)}</span>
            {#if gitStatus?.branch}
              <span class="inline-flex items-center gap-1 font-mono text-textSecondary truncate max-w-44" title={`Branch: ${gitStatus.branch}`} data-testid="mavi-pane-branch">
                <GitBranch size={10} class="shrink-0 text-textMuted" aria-hidden="true" />
                <span class="truncate">{gitStatus.branch}</span>
              </span>
            {/if}
            {#if gitStatus?.pr}
              <span
                class="gp-chip shrink-0 font-mono"
                data-tone={gitStatus.pr.isDraft ? "neutral" : "accent"}
                title={`PR #${gitStatus.pr.number}: ${gitStatus.pr.title}`}
                data-testid="mavi-pane-pr"
              >
                <GitPullRequest size={10} aria-hidden="true" />
                <span>#{gitStatus.pr.number}</span>
              </span>
            {/if}
            {#if gitStatus?.ci}
              <span
                class="gp-chip shrink-0"
                data-tone={gitStatus.ci.tone}
                data-ci-outcome={gitStatus.ci.outcome}
                title={`${gitStatus.ci.workflowName}: ${gitStatus.ci.label}`}
                data-testid="mavi-pane-ci"
              >
                {gitStatus.ci.label}
              </span>
            {:else if gitStatus?.degraded}
              <span
                class="gp-chip shrink-0"
                data-tone="warn"
                data-github-degraded={gitStatus.degraded.kind}
                title={gitStatus.degraded.detail}
                data-testid="mavi-pane-github-degraded"
              >
                {gitStatus.degraded.label}
              </span>
            {/if}
            {#if thread?.model}<span>· {thread.model}</span>{/if}
            {#if record.effort}<span>· {record.effort}</span>{/if}
            {#if displayCost > 0}<span>· {formatUsd(displayCost)}</span>{/if}
            {#if contextHeader}
              <span class:text-warn={isHighContext(telemetry)} data-testid="mavi-pane-context" title="Context window usage">
                · {contextHeader}
              </span>
            {/if}
            {#if isRateLimited(telemetry)}
              <span
                class="gp-chip shrink-0"
                data-tone={isRateLimitWarning(telemetry) ? "warn" : "danger"}
                data-testid="mavi-pane-rate-limit"
                title={`Rate limit status: ${telemetry?.rate_limit_status ?? ""}`}
              >
                {isRateLimitWarning(telemetry) ? "Limit warn" : "Rate limited"}
              </span>
            {/if}
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if record.target.kind === "local"}
            <button class="gp-icon-btn" aria-label="Open a terminal here" title="Open a shell in this thread's worktree, in the terminal dock" onclick={shellHere}>
              <SquareTerminal size={14} aria-hidden="true" />
            </button>
            {#if !moved && record.backend === "claude"}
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
        {#if governance.hasWarning}
          <button
            type="button"
            class="gp-chip shrink-0 gap-1 enabled:cursor-pointer disabled:cursor-default"
            data-tone={governance.tone === "danger" ? "danger" : "warn"}
            data-testid="mavi-governance-indicator"
            disabled={!$currentRepoPath}
            title={governanceTitle}
            aria-label={`Manvi policy warning: ${governance.summary}`}
            onclick={() => { if ($currentRepoPath) openManviFocus("activity"); }}
          >
            <ShieldAlert size={11} class="shrink-0" aria-hidden="true" />
            {#if governance.postureBadge}
              <span class="font-mono text-micro font-semibold">{governance.postureBadge}</span>
            {/if}
            {#if governance.activeGrantCount > 0}
              <span class="font-mono text-micro">{governance.activeGrantCount} {governance.activeGrantCount === 1 ? "grant" : "grants"}</span>
            {/if}
            {#if governance.degradedChecks.length > 0}
              <span class="font-mono text-micro">{governance.degradedChecks.length} degraded</span>
            {/if}
            {#if governance.refusedLedgerError}
              <span class="font-mono text-micro">Refused ledger</span>
            {/if}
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
            title={`Find in conversation (${shortcutTextLabel("⌘F", $hostPlatform.os)})`}
            disabled={!thread}
            data-testid="mavi-find-btn"
            onclick={() => timelineRef?.openFind()}
          >
            <Search size={14} aria-hidden="true" />
          </button>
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
                Start with Claude Code, Codex, Antigravity, or a custom ACP agent as a live timeline — file reads, commands, edits, and inline permission requests alongside every changed file.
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
              {initialRepoPath}
              {initialBaseBranch}
              {initialBranchName}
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
      {#if maviStore.errors[record.key]}
        {@const loadError = maviStore.errors[record.key]!}
        <div class="flex-1 flex flex-col items-center justify-start px-4 py-8">
          <div class="w-full max-w-lg">
            <MaviErrorNotice
              error={loadError}
              testId="mavi-thread-error"
              onRetry={loadError.retryable && loadError.scope === "replay" ? () => maviStore.retryReplay(record.key) : undefined}
              onDismiss={() => maviStore.clearError(record.key)}
            />
          </div>
        </div>
      {:else}
        <p class="flex-1 text-xs text-textMuted text-center py-8" role="status">Loading the conversation…</p>
      {/if}
    {:else if record && thread}
      {#key record.key}
        <MaviTimeline
          bind:this={timelineRef}
          {thread}
          {root}
          {working}
          paneFocused={focused}
          mode={record.mode as MaviModeId}
          remote={isRemote}
          readOnly={!running}
          historyStatus={maviStore.historyStatus[record.key] ?? null}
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
          onSwitchMode={running ? (next) => maviStore.setMode(record.key, next, false) : undefined}
          onShowTurn={showTurn}
          onOpenFile={showFile}
          onOpenAttachment={openAttachmentFile}
        />
      {/key}
      {#if maviStore.errors[record.key]}
        {@const threadError = maviStore.errors[record.key]!}
        <div class="px-3 pt-2">
          <MaviErrorNotice
            error={threadError}
            testId="mavi-thread-error"
            onRetry={threadError.retryable && threadError.scope === "replay" ? () => maviStore.retryReplay(record.key) : undefined}
            onDismiss={() => maviStore.clearError(record.key)}
          />
        </div>
      {/if}
      {#if reconnecting}
        <div class="mavi-lane">
          <p class="mavi-status-banner gp-notice text-meta" data-tone="warn" data-testid="mavi-reconnecting-banner" role="status">
            SSH connection interrupted — reconnecting… Messages you send will queue until the connection is restored.
          </p>
        </div>
      {/if}
      {#if uploading && record.target.kind === "ssh"}
        <div class="mavi-lane">
          <p class="mavi-status-banner gp-notice text-meta" data-tone="info" data-testid="mavi-uploading-banner" role="status">
            Uploading {uploading.count === 1 ? "1 attachment" : `${uploading.count} attachments`} to {record.target.host}…
          </p>
        </div>
      {/if}
      {#if thread}
        <MaviProgress {thread} {working} {root} />
      {/if}
      <MaviChildTabs threadKey={record.key} onAsk={(text) => maviStore.send(record.key, text)} />
      {#if running}
        {#if rateLimit}
          <MaviRateLimitBar
            {rateLimit}
            onResumeNow={() => maviStore.resumeRateLimit(record.key)}
            onCancel={() => maviStore.cancelRateLimit(record.key)}
            onToggleAutoResume={(enabled) => maviStore.setAutoResume(record.key, enabled)}
          />
        {/if}
        <MaviSharedContextBar threadKey={record.key} />
        {#key record.key}
          <MaviComposer
            bind:this={composerRef}
            {working}
            {rateLimited}
            {reconnecting}
            uploadingCount={uploading?.count ?? 0}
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
            model={summary?.model ?? record.model}
            effort={isEffortLevel(summary?.effort) ? summary.effort : (record.effort ?? null)}
            backend={summary?.backend ?? record.backend ?? "claude"}
            perTurnEffortActive={summary?.per_turn_effort_active ?? null}
            remote={record.target.kind === "ssh"}
            supportsAttachments={maviStore.capabilitiesFor(record.backend, record.launcherId)?.supports_attachments ?? true}
            modeSwitchDisabledReason={liveModeSwitchDisabledReason}
            ungated={!!summary && (summary.backend !== "claude" || summary.command_gated === false)}
            onChangeMode={(next, ack) => maviStore.setMode(record.key, next, ack)}
            onChangeModel={(next) => maviStore.setModel(record.key, next)}
            onChangeEffort={(next) => maviStore.setEffort(record.key, next)}
            {reconfiguring}
            {reconfigureBlockedReason}
            onReconfigure={isClaudeThread ? reconfigureThread : undefined}
            sendKey={maviPrefs.sendKey}
            textSize={maviPrefs.textSize}
            repoPath={root ?? $currentRepoPath}
            touchedFiles={summary?.touched ?? []}
            {pendingHandoff}
            onConfirmHandoff={confirmHandoff}
            onDismissHandoff={() => (pendingHandoff = null)}
            onSlashAction={handleSlashAction}
            onPickAgentModel={handlePickAgentModel}
            onSend={(text, attachments) => maviStore.send(record.key, text, attachments)}
            onStop={() => maviStore.interrupt(record.key)}
            onUnqueue={(i) => maviStore.unqueue(record.key, i)}
            onUpdateQueue={(i, text) => maviStore.updateQueued(record.key, i, text)}
            onMoveQueue={(from, to) => maviStore.moveQueued(record.key, from, to)}
            onSteerQueue={(i) => maviStore.steerQueued(record.key, i)}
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
                  ungated={!!summary && (summary.backend !== "claude" || summary.command_gated === false)}
                  disabled={moving || resuming}
                  testId="mavi-moved-mode-pill"
                  onSelect={(next) => {
                    resumeAck = false;
                    resumeError = null;
                    return maviStore.setMode(record.key, next, false).catch((e) => {
                      resumeError = describeError(e, "mavi");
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
                <span>
                  {#if record.conversationId}
                    {thread.items.length > 0 ? "Viewing saved transcript (read-only). Resume to continue." : "This thread's agent is not running."}
                  {:else}
                    This thread's agent ended before it saved a conversation.
                  {/if}
                </span>
                <MaviModePicker
                  mode={record.mode as MaviModeId}
                  place="above"
                  requireBypassAck={false}
                  remote={record.target.kind === "ssh"}
                  ungated={!!summary && (summary.backend !== "claude" || summary.command_gated === false)}
                  disabled={moving || resuming}
                  testId="mavi-resume-mode-pill"
                  onSelect={(next) => {
                    resumeAck = false;
                    resumeError = null;
                    return maviStore.setMode(record.key, next, false).catch((e) => {
                      resumeError = describeError(e, "mavi");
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
  .mavi-status-banner {
    margin: 6px 0 2px;
    padding: 6px 10px;
  }
</style>
