<script lang="ts">
  /**
   * Unified master-detail Agents workspace across all runtimes.
   *
   * Merges disk checkouts, live PTY terminals, workbench task runs, Mavi
   * conversation threads, and AgentInbox triage items into one searchable,
   * filterable left roster rail and a contextual right detail pane:
   * - Mavi threads render their conversation timeline, inline diff approvals,
   *   follow-up composer, and Changes panel in place.
   * - Checkout, terminal, and task run agents render their status, metadata,
   *   live terminal info, and explicit actions (`Open task`, `Show terminal`,
   *   `Open checkout`, `Review changes`, `Start …`) without terminating PTYs
   *   on selection change.
   * - AgentInbox triage asks fold into the `Needs action` filter and open
   *   inline in the detail pane.
   */
  import { get } from "svelte/store";
  import { onMount, tick, untrack } from "svelte";
  import {
    Bot,
    CircleAlert,
    FolderGit2,
    Inbox,
    LayoutList,
    MessagesSquare,
    Plus,
    RefreshCw,
    Search,
    SquareTerminal,
    X,
  } from "@lucide/svelte";
  import { agentRowActions, type AgentRowAction } from "../agents/rowActions";
  import { fetchAgentPeers, partitionPeersByLiveness } from "../agents/collaboration";
  import type { AgentInboxThread, InboxSnapshot } from "../agents/inboxTypes";
  import { terminalLaunchRequests } from "../terminal/launchRequests";
  import type { SessionKind } from "../terminal/tabs";
  import AgentInbox from "./AgentInbox.svelte";
  import AgentRuntimeDetail from "./agents/AgentRuntimeDetail.svelte";
  import LauncherIcon from "./LauncherIcon.svelte";
  import RepoLogo from "./RepoLogo.svelte";
  import EmptyState from "./EmptyState.svelte";
  import MaviPane, { type EndRequest } from "./mavi/MaviPane.svelte";
  import MaviChanges from "./mavi/MaviChanges.svelte";
  import MaviCustomizePopover from "./mavi/MaviCustomizePopover.svelte";
  import MaviEndSessionDialog from "./mavi/MaviEndSessionDialog.svelte";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { toastStore } from "../stores/toastStore";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { displayName, isCaseInsensitiveFs } from "../repos/paths";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import { sessionActivity } from "../terminal/sessionActivity";
  import { focusTerminalSession } from "../terminal/sessionFocus";
  import { attemptNotices, taskTerminalRequests } from "../terminal/taskLaunches";
  import { terminalSessionLimit } from "../terminal/sessionLimit";
  import { createBoardAgents } from "../workbench/boardAgents";
  import { getTaskRun } from "../workbench/client";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { LAYERS } from "../ui/layers";
  import { openTaskForRun, requestTaskOpen } from "../workbench/taskOpen";
  import { queuedTerminalNote, showTaskTerminal } from "../workbench/taskTerminal";
  import { agentDirectories } from "../agents/cwd";
  import { planeTerminals } from "../agents/repoAttention";
  import { agentPlaneStore, sweepTargets } from "../agents/store";
  import { gapGroupTitle, gapsBlockReading, groupGaps, type GapNote } from "../agents/gapGroups";
  import { agentKindLabel } from "../work/agentWorktree";
  import { agentsRepositoryScope, setAgentsRepositoryScope } from "../agents/scope";
  import { inboxFocusRequest, takeInboxFocus } from "../agents/inboxFocus";
  import { agentSelectionRequest, takeAgentSelection } from "../agents/selection";
  import { createRegisteredRepositories, repositoryPaths, taskProbeFromBoard } from "../agents/tasks";
  import {
    NOTIFICATION_REASONS,
    plural,
    projectAgentPlane,
    type AgentRow,
  } from "../agents/plane";
  import {
    countUnifiedFilters,
    filterUnifiedRoster,
    projectUnifiedRoster,
    type UnifiedAgentFilter,
    type UnifiedAgentItem,
  } from "../agents/unifiedRoster";
  import { maviStore } from "../mavi/store.svelte";
  import { hasAnyChange } from "../mavi/changes";
  import {
    MAVI_CHANGES_WIDTH_BOUNDS,
    MAVI_CHAT_WIDTH_CSS,
    MAVI_DENSITY_CSS,
    MAVI_RESIZE_STEP,
    maviPrefs,
    type MaviSummaryEngine,
  } from "../mavi/prefs.svelte";

  const ROSTER_WIDTH_BOUNDS = { min: 260, max: 480, default: 320 } as const;
  const ROSTER_WIDTH_KEY = "gitpulse.agents.rosterWidth";
  const CHANGES_KEY = "gitpulse.mavi.changes";

  function readStoredNumber(key: string, min: number, max: number, fallback: number): number {
    try {
      const raw = Number(localStorage.getItem(key));
      if (Number.isFinite(raw)) return Math.max(min, Math.min(max, Math.round(raw)));
    } catch {
      /* ignore */
    }
    return fallback;
  }

  function readFlag(key: string, fallback: boolean): boolean {
    try {
      const v = localStorage.getItem(key);
      return v === null ? fallback : v === "1";
    } catch {
      return fallback;
    }
  }

  function writeStorage(key: string, value: string) {
    try {
      localStorage.setItem(key, value);
    } catch {
      /* in-memory only */
    }
  }

  /** "Couldn't <verb> <object>. <Reason>." for a toast or an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
  const board = createBoardAgents();
  const registered = createRegisteredRepositories();
  const registeredStatus = registered.status;

  let now = $state(Date.now());
  let viewEl: HTMLDivElement | undefined = $state();

  const showing = $derived($interfaceStore.globalSurface === "agents");
  let activeView = $state<"plane" | "inbox">("plane");
  let statusFilter = $state<UnifiedAgentFilter>("all");
  let searchQuery = $state("");
  let searchInput = $state<HTMLInputElement | null>(null);
  let selectedItemId = $state<string | null>(null);
  let composingMavi = $state(false);
  let newAgentMenuOpen = $state(false);
  let newAgentAnchor = $state<HTMLElement | null>(null);

  // Resizable left roster rail
  let rosterWidth = $state(
    readStoredNumber(ROSTER_WIDTH_KEY, ROSTER_WIDTH_BOUNDS.min, ROSTER_WIDTH_BOUNDS.max, ROSTER_WIDTH_BOUNDS.default),
  );
  let draggingRoster = $state(false);
  let rosterDragStartX = 0;
  let rosterDragStartWidth = 0;
  let lastRosterDragEndAt = 0;

  // Resizable Mavi changes column
  let changesOpen = $state(readFlag(CHANGES_KEY, true));
  let draggingChanges = $state(false);
  let changesDragStartX = 0;
  let changesDragStartWidth = 0;
  let lastChangesDragEndAt = 0;
  let focusPath = $state<string | null>(null);
  let focusTurn = $state<number | null>(null);
  let customizeOpen = $state(false);
  let endDialogOpen = $state(false);
  let endDialogTarget = $state<EndRequest | null>(null);
  let maviPaneRef: ReturnType<typeof MaviPane> | undefined = $state();

  // AgentInbox threads folded into the unified roster
  let inboxThreads = $state<AgentInboxThread[]>([]);
  let focusedInboxThreadKey = $state<string | null>(null);
  let inboxFocusSeq = $state(0);
  let peerBusCounts = $state<{ peers: number; handoffs: number }>({ peers: 0, handoffs: 0 });

  const activeRepoPath = $derived($agentsRepositoryScope || $repoStore.currentPath || "");
  const openTabs = $derived($repoStore.openTabs);
  const scopeLabel = $derived($agentsRepositoryScope ? displayName($agentsRepositoryScope) : "");

  // Fetch AgentInbox threads for the active repository so asks fold into Needs action
  async function loadInboxThreads(repo: string) {
    if (!repo) {
      inboxThreads = [];
      return;
    }
    try {
      const snap = await invoke<InboxSnapshot>("cmd_inbox_read", { repoPath: repo });
      inboxThreads = Array.isArray(snap?.threads) ? snap.threads : [];
    } catch {
      // Inbox unavailable (e.g. non-Tauri browser preview or uninitialized repo)
    }
  }

  $effect(() => {
    const repo = activeRepoPath;
    if (!showing || !repo) {
      peerBusCounts = { peers: 0, handoffs: 0 };
      return;
    }
    let cancelled = false;
    void loadInboxThreads(repo);
    void fetchAgentPeers(repo)
      .then((snap) => {
        if (!cancelled) {
          peerBusCounts = {
            peers: partitionPeersByLiveness(snap.peers).live.length,
            handoffs: snap.handoffs.length,
          };
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  });

  // Deep-link from Inbox focus requests
  $effect(() => {
    if (!$inboxFocusRequest) return;
    const req = takeInboxFocus();
    if (!req) return;
    setAgentsRepositoryScope(req.repoPath ?? null);
    focusedInboxThreadKey = req.threadKey;
    inboxFocusSeq = req.seq;
    selectedItemId = `inbox:${req.threadKey}`;
    composingMavi = false;
    statusFilter = "needs_action";
    activeView = "plane";
  });

  // Deep-link from legacy Mavi / palette selection requests
  $effect(() => {
    if (!$agentSelectionRequest) return;
    const req = takeAgentSelection();
    if (!req) return;
    activeView = "plane";
    if (req.filter) statusFilter = req.filter;
    if (req.compose) {
      composingMavi = true;
      selectedItemId = null;
    } else if (req.itemId) {
      composingMavi = false;
      selectedItemId = req.itemId;
      if (req.itemId.startsWith("mavi:")) {
        const key = req.itemId.slice("mavi:".length);
        void maviStore.open(key);
      } else if (req.itemId.startsWith("inbox:")) {
        focusedInboxThreadKey = req.itemId.slice("inbox:".length);
        inboxFocusSeq += 1;
      }
    }
  });

  // Handle composeMaviThread requests from elsewhere in the app
  let handledCompose = 0;
  $effect(() => {
    const request = maviStore.composeRequest;
    if (!request || request.id === handledCompose) return;
    composingMavi = true;
    activeView = "plane";
    selectedItemId = null;
    if (!maviPaneRef) return;
    handledCompose = request.id;
    maviPaneRef.compose(request);
  });

  // Plane projection (preserved invariants)
  const terminals = $derived(planeTerminals($terminalSessions, $sessionActivity, $agentDirectories));
  const repoPaths = $derived(repositoryPaths($registered, $repoStore.openTabs, pathOpts));

  const taskProbe = $derived(
    taskProbeFromBoard($board, {
      records: $terminalSessions,
      requests: $taskTerminalRequests,
      activity: (sessionId) => $sessionActivity.get(sessionId),
      notices: (runId) => $attemptNotices.get(runId),
      sessionLimit: $terminalSessionLimit,
      now,
      repositoryPath: (id) => repoPaths.get(id) ?? null,
    }),
  );

  const plane = $derived(
    projectAgentPlane({
      probes: $agentPlaneStore.probes,
      terminals,
      tasks: taskProbe,
      paths: pathOpts,
    }),
  );

  const rowsById = $derived(new Map(plane.rows.map((row) => [row.id, row])));

  // Unified roster merging plane rows, Mavi threads, and AgentInbox asks
  const unifiedAll = $derived(
    projectUnifiedRoster({
      planeRows: plane.roots,
      maviRecords: maviStore.records,
      maviSummaryOf: (record) => maviStore.summaryOf(record),
      maviStatusOf: (record) => maviStore.status(record),
      inboxThreads,
      inboxRepoPath: activeRepoPath || null,
      repoScope: $agentsRepositoryScope || null,
      paths: pathOpts,
    }),
  );

  const filterCounts = $derived(countUnifiedFilters(unifiedAll));
  const visibleItems = $derived(filterUnifiedRoster(unifiedAll, statusFilter, searchQuery));

  // Keep selection valid without terminating any live PTY
  const effectiveSelectedItem = $derived.by((): UnifiedAgentItem | null => {
    if (composingMavi) return null;
    if (selectedItemId) {
      const exact =
        visibleItems.find((item) => item.id === selectedItemId) ??
        unifiedAll.find((item) => item.id === selectedItemId);
      if (exact) return exact;
    }
    return visibleItems[0] ?? null;
  });

  // Sync Mavi store open thread when a Mavi item is selected
  let lastOpenedMaviKey: string | null = null;
  $effect(() => {
    const item = effectiveSelectedItem;
    if (item?.runtime === "mavi" && item.maviRecord && item.maviRecord.key !== lastOpenedMaviKey) {
      lastOpenedMaviKey = item.maviRecord.key;
      focusPath = null;
      focusTurn = null;
      void maviStore.open(item.maviRecord.key);
    }
  });

  // Mavi detail state for the right pane
  const activeMaviRecord = $derived(
    effectiveSelectedItem?.runtime === "mavi"
      ? (effectiveSelectedItem.maviRecord ?? (maviStore.openKey ? maviStore.record(maviStore.openKey) : undefined))
      : undefined,
  );
  const activeMaviThread = $derived(activeMaviRecord ? maviStore.timelines[activeMaviRecord.key] : undefined);
  const activeMaviRoot = $derived(activeMaviRecord?.target.kind === "local" ? activeMaviRecord.target.root : null);
  const activeMaviHasChanges = $derived(activeMaviThread ? hasAnyChange(activeMaviThread) : false);
  const laneMax = $derived(MAVI_CHAT_WIDTH_CSS[maviPrefs.chatWidth]);
  const densityCss = $derived(MAVI_DENSITY_CSS[maviPrefs.density]);

  // Auto-open Mavi changes column the first time a thread touches a file
  let announcedChanges = new Set<string>();
  let changesHiddenByReader = false;
  $effect(() => {
    if (activeMaviRecord && activeMaviHasChanges && !announcedChanges.has(activeMaviRecord.key)) {
      announcedChanges.add(activeMaviRecord.key);
      if (!changesHiddenByReader && maviPrefs.autoOpenChanges) changesOpen = true;
    }
  });

  $effect(() => writeStorage(CHANGES_KEY, changesOpen ? "1" : "0"));

  // Gaps / honesty notes
  const scanning = $derived($agentPlaneStore.scanning);
  const notes = $derived<GapNote[]>([
    ...plane.gaps,
    ...($registeredStatus.error
      ? [
          {
            kind: "partial" as const,
            repoPath: "",
            label: "Repositories",
            reason: `Couldn't read the registered repositories, so a run's repository is not named. ${$registeredStatus.error}`,
          },
        ]
      : !$registeredStatus.complete
        ? [
            {
              kind: "partial" as const,
              repoPath: "",
              label: "Repositories",
              reason: "The registered repository list was capped. Some runs may not name their repository.",
            },
          ]
        : []),
  ]);
  const noteGroups = $derived(groupGaps(notes));
  const notesBlock = $derived(gapsBlockReading(noteGroups));

  const STATUS_PILLS: readonly { id: UnifiedAgentFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "needs_action", label: "Needs action" },
    { id: "live", label: "Live" },
    { id: "idle", label: "Idle" },
  ];

  // Lifecycle & sweeps
  onMount(() => {
    void maviStore.init().catch(() => {});
    const updateViewing = () => {
      const visible =
        typeof document !== "undefined" &&
        document.visibilityState === "visible" &&
        get(interfaceStore).globalSurface === "agents" &&
        !viewEl?.closest("[inert]");
      maviStore.setViewing(visible);
    };
    updateViewing();
    document.addEventListener("visibilitychange", updateViewing);
    return () => {
      document.removeEventListener("visibilitychange", updateViewing);
      maviStore.setViewing(false);
    };
  });

  $effect(() => {
    maviStore.setViewing(showing && typeof document !== "undefined" && document.visibilityState === "visible");
  });

  $effect(() => {
    if (!showing) return;
    board.start();
    const stopClock = createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
    return () => {
      stopClock();
      board.stop();
    };
  });

  $effect(() => {
    if (!showing) return;
    registered.want($board.runs.map((run) => run.repository_id));
  });

  const openTabsKey = $derived(openTabs.map((t) => t.path).join("\n"));
  $effect(() => {
    if (!showing) return;
    void openTabsKey;
    untrack(() => {
      agentDirectories.refresh();
      void agentPlaneStore.refresh(targets());
    });
  });

  // Action owners
  function targets() {
    return sweepTargets(get(repoStore).openTabs);
  }

  function refresh() {
    agentDirectories.refresh();
    registered.refresh();
    void agentPlaneStore.refresh(targets());
    if (activeRepoPath) void loadInboxThreads(activeRepoPath);
  }

  async function runOf(runId: string) {
    return get(board).runs.find((run) => run.id === runId) ?? (await getTaskRun(runId));
  }

  async function showTerminal(row: AgentRow) {
    try {
      const record = row.liveKey ? get(terminalSessions).find((item) => item.key === row.liveKey) : undefined;
      if (record) {
        const outcome = await focusTerminalSession(record);
        if (outcome.ok) return;
        if (!row.taskRunId) {
          toastStore.error("That terminal can no longer be shown. It may have just ended.");
          return;
        }
      }
      if (!row.taskRunId) return;
      const run = await runOf(row.taskRunId);
      if ((await showTaskTerminal(run)) === "queued") toastStore.info(queuedTerminalNote(run.cwd));
    } catch (cause) {
      toastStore.error(failure("show", "the terminal", cause));
    }
  }

  async function openTask(row: AgentRow) {
    if (!row.taskRunId) return;
    try {
      await openTaskForRun(row.taskRunId);
    } catch (cause) {
      toastStore.error(failure("open", "this run's task", cause));
    }
  }

  async function openInboxTask(taskId: string) {
    try {
      requestTaskOpen(taskId);
    } catch (cause) {
      toastStore.error(failure("open", "this ask's task", cause));
    }
  }

  function openCheckout(row: AgentRow) {
    if (!row.checkoutPath) return;
    interfaceStore.setGlobalSurface("repository");
    void repoStore.openRepo(row.checkoutPath);
  }

  let starting = $state<string | null>(null);

  async function startIn(row: AgentRow, launcher: SessionKind) {
    const path = row.checkoutPath;
    if (!path || starting !== null) return;
    starting = row.id;
    try {
      if (!(await repoStore.trustRepo(path))) return;
      interfaceStore.setGlobalSurface("repository");
      let readyPath: string | null = null;
      const opened = await repoStore.openRepo(path, {
        activate: true,
        onReady: (canonical) => {
          readyPath = canonical;
        },
      });
      const at = opened ? (readyPath ?? path) : null;
      if (!at) {
        toastStore.error(`Couldn't open ${path}, so nothing was started.`);
        return;
      }
      const launched = terminalLaunchRequests.request(at, launcher);
      repoStore.setTerminalOpen(true);
      await launched;
    } catch (cause) {
      toastStore.error(failure("start", launcher === "shell" ? "the terminal" : agentKindLabel(launcher), cause));
    } finally {
      starting = null;
    }
  }

  async function launchTerminalAgent(launcher: SessionKind, repoPath: string) {
    newAgentMenuOpen = false;
    if (!repoPath) {
      toastStore.warning("Open a repository first to start a terminal agent.");
      return;
    }
    try {
      if (!(await repoStore.trustRepo(repoPath))) return;
      interfaceStore.setGlobalSurface("repository");
      let readyPath: string | null = null;
      const opened = await repoStore.openRepo(repoPath, {
        activate: true,
        onReady: (canonical) => {
          readyPath = canonical;
        },
      });
      const at = opened ? (readyPath ?? repoPath) : null;
      if (!at) return;
      const launched = terminalLaunchRequests.request(at, launcher);
      repoStore.setTerminalOpen(true);
      await launched;
    } catch (cause) {
      toastStore.error(failure("start", agentKindLabel(launcher), cause));
    }
  }

  function startNewMaviThread() {
    newAgentMenuOpen = false;
    activeView = "plane";
    composingMavi = true;
    selectedItemId = null;
    void tick().then(() => {
      maviPaneRef?.startFreshThread();
    });
  }

  async function reviewChanges(row: AgentRow) {
    if (!row.checkoutPath) return;
    try {
      await repoStore.previewUncommitted(row.checkoutPath);
      interfaceStore.setGlobalSurface("repository");
    } catch (cause) {
      toastStore.error(failure("open", "the changes", cause));
    }
  }

  function runAction(action: AgentRowAction) {
    const row = action.target;
    switch (action.kind) {
      case "terminal":
        return void showTerminal(row);
      case "task":
        return void openTask(row);
      case "start":
        return void startIn(row, action.launcher ?? "shell");
      case "review":
        return void reviewChanges(row);
      case "checkout":
        return openCheckout(row);
    }
  }

  const BLOCKING_REASONS = new Set<string>([
    "needs-you",
    "error",
    "pending",
    "blocked",
    "collision",
    "disconnected",
    "unstarted",
    "signalled",
  ]);

  function isInformationalRow(row: AgentRow): boolean {
    if (!row.sessionId) return false;
    if (row.attentionUrgency === "blocking" || row.attentionUrgency === "error") return false;
    if (row.attention.some((reason) => BLOCKING_REASONS.has(reason))) return false;
    return row.attention.some((reason) => NOTIFICATION_REASONS.has(reason));
  }

  function dismissNotice(row: AgentRow) {
    if (!row.sessionId) return;
    sessionActivity.dismiss(row.sessionId);
  }

  function selectItem(item: UnifiedAgentItem) {
    composingMavi = false;
    selectedItemId = item.id;
    activeView = "plane";
    if (item.runtime === "inbox" && item.inboxThread) {
      focusedInboxThreadKey = item.inboxThread.thread_key;
      inboxFocusSeq += 1;
    } else if (item.runtime === "mavi" && item.maviRecord) {
      focusPath = null;
      focusTurn = null;
      void maviStore.open(item.maviRecord.key);
    }
  }

  // Roster splitter handlers
  function startRosterResize(event: PointerEvent) {
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    draggingRoster = true;
    rosterDragStartX = event.clientX;
    rosterDragStartWidth = rosterWidth;
  }

  function moveRosterResize(event: PointerEvent) {
    if (!draggingRoster) return;
    rosterWidth = Math.max(
      ROSTER_WIDTH_BOUNDS.min,
      Math.min(ROSTER_WIDTH_BOUNDS.max, Math.round(rosterDragStartWidth + (event.clientX - rosterDragStartX))),
    );
  }

  function endRosterResize(event: PointerEvent) {
    if (!draggingRoster) return;
    draggingRoster = false;
    lastRosterDragEndAt = Date.now();
    writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture?.(event.pointerId)) target.releasePointerCapture(event.pointerId);
  }

  function rosterResizeKeydown(event: KeyboardEvent) {
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      rosterWidth = Math.max(ROSTER_WIDTH_BOUNDS.min, rosterWidth - MAVI_RESIZE_STEP);
      writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      rosterWidth = Math.min(ROSTER_WIDTH_BOUNDS.max, rosterWidth + MAVI_RESIZE_STEP);
      writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
    } else if (event.key === "Home") {
      event.preventDefault();
      rosterWidth = ROSTER_WIDTH_BOUNDS.min;
      writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
    } else if (event.key === "End") {
      event.preventDefault();
      rosterWidth = ROSTER_WIDTH_BOUNDS.max;
      writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
    }
  }

  // Changes column splitter handlers
  function startChangesResize(event: PointerEvent) {
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    draggingChanges = true;
    changesDragStartX = event.clientX;
    changesDragStartWidth = maviPrefs.changesWidth;
  }

  function moveChangesResize(event: PointerEvent) {
    if (!draggingChanges) return;
    maviPrefs.setChangesWidthLive(changesDragStartWidth + (changesDragStartX - event.clientX));
  }

  function endChangesResize(event: PointerEvent) {
    if (!draggingChanges) return;
    draggingChanges = false;
    lastChangesDragEndAt = Date.now();
    maviPrefs.setChangesWidth(maviPrefs.changesWidth);
    const target = event.currentTarget as HTMLElement;
    if (target.hasPointerCapture?.(event.pointerId)) target.releasePointerCapture(event.pointerId);
  }

  function changesResizeKeydown(event: KeyboardEvent) {
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      maviPrefs.setChangesWidth(maviPrefs.changesWidth + MAVI_RESIZE_STEP);
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      maviPrefs.setChangesWidth(maviPrefs.changesWidth - MAVI_RESIZE_STEP);
    } else if (event.key === "Home") {
      event.preventDefault();
      maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.min);
    } else if (event.key === "End") {
      event.preventDefault();
      maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.max);
    }
  }

  function hideChanges() {
    changesHiddenByReader = true;
    changesOpen = false;
  }

  function toggleChanges() {
    if (changesOpen) hideChanges();
    else changesOpen = true;
  }

  async function confirmEndSession(
    key: string,
    opts: { summarize: boolean; engine: MaviSummaryEngine; model: string },
  ) {
    try {
      await maviStore.stop(key);
    } catch (e) {
      toastStore.warning(`Couldn't end the agent: ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    if (opts.summarize) {
      void maviStore.summarize(key, { engine: opts.engine, model: opts.model });
    }
  }

  function onRosterKeydown(event: KeyboardEvent) {
    if (visibleItems.length === 0) return;
    const currentIdx = effectiveSelectedItem
      ? visibleItems.findIndex((i) => i.id === effectiveSelectedItem.id)
      : -1;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      const next = visibleItems[Math.min(visibleItems.length - 1, currentIdx + 1)];
      if (next) selectItem(next);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      const prev = visibleItems[Math.max(0, currentIdx - 1)];
      if (prev) selectItem(prev);
    } else if (event.key === "Home") {
      event.preventDefault();
      if (visibleItems[0]) selectItem(visibleItems[0]);
    } else if (event.key === "End") {
      event.preventDefault();
      const last = visibleItems[visibleItems.length - 1];
      if (last) selectItem(last);
    }
  }

  function onWindowKey(event: KeyboardEvent) {
    if (!showing) return;
    if (newAgentMenuOpen && event.key === "Escape") {
      newAgentMenuOpen = false;
      event.preventDefault();
      return;
    }
    if (event.key !== "/" || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const target = event.target as HTMLElement | null;
    if (
      target &&
      (target.isContentEditable ||
        target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.tagName === "SELECT")
    ) {
      return;
    }
    event.preventDefault();
    searchInput?.focus();
  }

  function onWindowPointerDown(event: PointerEvent) {
    if (!newAgentMenuOpen) return;
    if (newAgentAnchor && event.target instanceof Node && !newAgentAnchor.contains(event.target)) {
      newAgentMenuOpen = false;
    }
  }

  function statusDotClass(tone: UnifiedAgentItem["statusTone"]): string {
    switch (tone) {
      case "danger":
        return "bg-danger";
      case "warn":
        return "bg-warn";
      case "ok":
        return "bg-ok";
      case "accent":
        return "bg-accent";
      default:
        return "bg-textMuted";
    }
  }

  const unreadTaskBoard = $derived(
    plane.gaps.some((g) => g.kind === "unread" && /task runs/i.test(g.reason)),
  );
  const readingStill = $derived(scanning || unreadTaskBoard);
  const failedReading = $derived(plane.gaps.some((g) => g.kind === "failed"));
</script>

<svelte:window onkeydown={onWindowKey} onpointerdown={onWindowPointerDown} />

<div
  bind:this={viewEl}
  class="agents-workspace gp-workspace flex-1 flex flex-col min-w-0 min-h-0 bg-background"
  class:select-none={draggingRoster || draggingChanges}
  data-testid="agents-view"
  style:--mavi-lane-max={laneMax}
  style:--mavi-turn-gap={densityCss.turnGap}
  style:--mavi-row-gap={densityCss.rowGap}
  style:--mavi-bubble-pad={densityCss.bubblePad}
>
  <!-- Top Workspace Utility Bar -->
  <div class="shrink-0 h-10 px-3 bg-surface/60 flex items-center justify-between gap-2">
    <div class="flex items-center gap-2 min-w-0">
      <div class="gp-segmented" data-size="sm" role="tablist" aria-label="Agents mode">
        <button
          type="button"
          role="tab"
          class="gp-seg-btn inline-flex items-center gap-1.5"
          aria-selected={activeView === "plane"}
          data-active={activeView === "plane" ? "true" : "false"}
          data-testid="agents-mode-plane"
          onclick={() => (activeView = "plane")}
        >
          <LayoutList size={12} aria-hidden="true" />
          <span>Plane</span>
        </button>
        <button
          type="button"
          role="tab"
          class="gp-seg-btn inline-flex items-center gap-1.5"
          aria-selected={activeView === "inbox"}
          data-active={activeView === "inbox" ? "true" : "false"}
          data-testid="agents-mode-inbox"
          onclick={() => (activeView = "inbox")}
        >
          <Inbox size={12} aria-hidden="true" />
          <span>Inbox</span>
          {#if inboxThreads.filter((t) => t.status === "open").length > 0}
            <span class="gp-chip" data-tone="warn" data-kind="count">
              {inboxThreads.filter((t) => t.status === "open").length}
            </span>
          {/if}
        </button>
      </div>

      {#if $agentsRepositoryScope}
        <span
          class="gp-chip inline-flex items-center gap-1.5"
          data-tone="accent"
          data-testid="agents-repo-scope-chip"
        >
          <FolderGit2 size={11} aria-hidden="true" />
          <span class="truncate" data-width-cap="active repository scope pill">{scopeLabel}</span>
          <button
            type="button"
            class="hover:text-textPrimary"
            aria-label="Clear repository filter"
            title="Show all repositories"
            onclick={() => setAgentsRepositoryScope(null)}
          >
            <X size={11} aria-hidden="true" />
          </button>
        </span>
      {/if}

      {#if peerBusCounts.peers > 0}
        <span class="text-micro text-textMuted hidden sm:inline" data-testid="agents-peer-count">
          {plural(peerBusCounts.peers, "live peer", "live peers")}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-2 shrink-0">
      {#if openTabs.length > 1}
        <select
          class="gp-select text-xs"
          data-width-cap="toolbar repository selector"
          aria-label="Filter by repository"
          data-testid="agents-repo-filter"
          value={$agentsRepositoryScope ?? ""}
          onchange={(e) => {
            const val = (e.currentTarget as HTMLSelectElement).value;
            setAgentsRepositoryScope(val || null);
          }}
        >
          <option value="">All repositories</option>
          {#each openTabs as tab (tab.path)}
            <option value={tab.path}>{displayName(tab.path)}</option>
          {/each}
        </select>
      {/if}
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1.5"
        data-size="sm"
        data-testid="agents-refresh"
        disabled={scanning}
        onclick={refresh}
      >
        <RefreshCw size={12} class={scanning ? "animate-spin" : ""} aria-hidden="true" />
        <span>Refresh</span>
      </button>
    </div>
  </div>

  {#if noteGroups.length > 0 && activeView === "plane"}
    <section
      class="gp-notice mx-3! mt-2! shrink-0 flex-col! gap-0! p-0!"
      data-tone="unknown"
      data-testid="agents-gaps"
      aria-label="What the plane couldn't read"
    >
      <div class="flex flex-wrap items-center gap-2 px-3 pt-2 pb-1">
        <CircleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="text-meta font-semibold text-textPrimary">
          {notesBlock ? "Not everything could be read" : "Some of this is partial"}
        </span>
        <span class="text-meta text-textMuted">{plural(notes.length, "note", "notes")}</span>
        <button
          type="button"
          class="gp-btn ml-auto"
          data-size="sm"
          onclick={refresh}
          disabled={scanning}
          data-testid="agents-gaps-retry"
        >
          <RefreshCw size={11} class={scanning ? "animate-spin" : ""} />
          <span>{scanning ? "Reading…" : "Try again"}</span>
        </button>
      </div>
      <ul class="flex flex-col gap-1 px-3 pb-2 pl-[33px] max-h-36 overflow-y-auto">
        {#each noteGroups as group (group.key)}
          <li class="text-meta text-textSecondary min-w-0" role="status" data-gap-kind={group.kind}>
            <span class="font-medium text-textPrimary">{gapGroupTitle(group)}.</span> {group.reason}
            {#if group.labels.length > 1}
              <span class="mt-0.5 block text-textMuted" data-gap-names>{group.labels.join(", ")}</span>
            {/if}
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if activeView === "inbox"}
    <div class="flex-1 min-h-0 min-w-0 overflow-hidden flex flex-col" data-testid="agents-inbox-container">
      <AgentInbox
        repoPath={activeRepoPath}
        embedded={true}
        focusThreadKey={focusedInboxThreadKey}
        focusSeq={inboxFocusSeq}
        onopenTask={openInboxTask}
      />
    </div>
  {:else}
    <!-- Master-Detail Workspace -->
    <div class="flex-1 flex min-w-0 min-h-0 overflow-hidden" data-testid="agents-master-detail">
      <!-- Left Roster Rail -->
      <aside
        class="agents-roster-col relative shrink-0 bg-surface/50 flex flex-col min-h-0"
        style:width="{rosterWidth}px"
        data-testid="agents-roster-rail"
        aria-label="Agent roster"
      >
        <!-- Search & + New agent -->
        <div class="p-3 space-y-2.5 shrink-0">
          <div class="flex items-center gap-2">
            <div class="relative flex-1 min-w-0">
              <Search
                size={13}
                class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted"
                aria-hidden="true"
              />
              <input
                bind:this={searchInput}
                type="text"
                class="gp-field w-full pl-8! pr-7! text-meta"
                data-size="sm"
                data-testid="agents-roster-search"
                aria-label="Search agents and repositories"
                placeholder="Search agents…"
                bind:value={searchQuery}
              />
              {#if searchQuery}
                <button
                  type="button"
                  class="gp-icon-btn absolute right-1 top-1/2 -translate-y-1/2 h-5 w-5"
                  aria-label="Clear search"
                  onclick={() => {
                    searchQuery = "";
                    searchInput?.focus();
                  }}
                >
                  <X size={11} aria-hidden="true" />
                </button>
              {/if}
            </div>

            <div class="relative shrink-0" bind:this={newAgentAnchor}>
              <button
                type="button"
                class="gp-btn inline-flex items-center gap-1 font-medium whitespace-nowrap"
                data-variant="primary"
                data-size="sm"
                data-testid="agents-new-agent-btn"
                aria-expanded={newAgentMenuOpen}
                aria-haspopup="menu"
                onclick={() => (newAgentMenuOpen = !newAgentMenuOpen)}
              >
                <Plus size={13} aria-hidden="true" />
                <span>New agent</span>
              </button>
              {#if newAgentMenuOpen}
                <div
                  class="absolute right-0 top-full mt-1.5 w-60 gp-menu gp-pop p-1.5 flex flex-col gap-0.5"
                  style="z-index: {LAYERS.MENU}"
                  role="menu"
                  aria-label="Launch new agent"
                  data-testid="agents-new-agent-menu"
                >
                  <button
                    type="button"
                    role="menuitem"
                    class="gp-menu-item"
                    data-testid="agents-new-mavi"
                    onclick={startNewMaviThread}
                  >
                    <MessagesSquare size={14} class="text-accent shrink-0" aria-hidden="true" />
                    <span class="flex flex-col text-left min-w-0">
                      <span class="font-medium text-textPrimary">Mavi conversation</span>
                      <span class="text-micro text-textMuted">Steer with inline diffs &amp; approvals</span>
                    </span>
                  </button>
                  <span class="gp-menu-sep" aria-hidden="true"></span>
                  <div class="px-2 py-1 text-micro font-medium text-textMuted">
                    Terminal agent {activeRepoPath ? `in ${displayName(activeRepoPath)}` : ""}
                  </div>
                  {#each [
                    { kind: "claude" as const, label: "Claude Code" },
                    { kind: "codex" as const, label: "Codex" },
                    { kind: "agy" as const, label: "Agy" },
                  ] as launcher (launcher.kind)}
                    <button
                      type="button"
                      role="menuitem"
                      class="gp-menu-item"
                      disabled={!activeRepoPath}
                      onclick={() => void launchTerminalAgent(launcher.kind, activeRepoPath)}
                    >
                      <SquareTerminal size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                      <span>{launcher.label}</span>
                    </button>
                  {/each}
                </div>
              {/if}
            </div>
          </div>

          <!-- Unified Filter Pills -->
          <div class="flex flex-wrap items-center gap-1.5" role="tablist" aria-label="Agent status filter">
            {#each STATUS_PILLS as pill (pill.id)}
              {@const count = filterCounts[pill.id]}
              {@const active = statusFilter === pill.id}
              <button
                type="button"
                role="tab"
                aria-selected={active}
                data-testid="agents-filter-{pill.id}"
                class="px-2.5 py-1 rounded-full text-xs font-medium inline-flex items-center gap-1.5 transition-colors cursor-pointer {active
                  ? 'bg-textPrimary text-background'
                  : 'bg-surfaceHover/80 text-textSecondary hover:bg-surfaceHover'}"
                onclick={() => (statusFilter = pill.id)}
              >
                <span>{pill.label}</span>
                {#if count > 0}
                  <span
                    class="tabular-nums text-micro font-semibold px-1.5 rounded-full {active
                      ? 'bg-background/20 text-background'
                      : pill.id === 'needs_action'
                        ? 'bg-warn/20 text-warn'
                        : 'text-textMuted'}"
                  >{count}</span>
                {/if}
              </button>
            {/each}
          </div>
        </div>

        <!-- Selectable Agent Cards List -->
        <div
          class="flex-1 overflow-y-auto p-2.5 space-y-2"
          role="listbox"
          aria-label="Agent sessions"
          tabindex="-1"
          data-testid="agents-roster-list"
          onkeydown={onRosterKeydown}
        >
          {#if visibleItems.length === 0}
            <div class="px-3 py-8 text-center space-y-2" data-testid="agents-roster-empty">
              {#if readingStill && unifiedAll.length === 0}
                <p class="text-meta font-medium text-textPrimary">Still reading</p>
                <p class="text-micro text-textMuted">Reading checkouts, terminals, and task runs…</p>
              {:else if failedReading && unifiedAll.length === 0}
                <p class="text-meta font-medium text-textPrimary">Sessions couldn't be read</p>
                <p class="text-micro text-textMuted">Check the notes above or try refreshing.</p>
              {:else if searchQuery.trim() || statusFilter !== "all"}
                <p class="text-meta font-medium text-textPrimary">No matching agents</p>
                <div class="flex items-center justify-center gap-2 pt-1">
                  {#if searchQuery.trim()}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (searchQuery = "")}
                    >Clear search</button>
                  {/if}
                  {#if statusFilter !== "all"}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (statusFilter = "all")}
                    >Show all</button>
                  {/if}
                </div>
              {:else}
                <p class="text-meta font-medium text-textPrimary">No active agents</p>
                <p class="text-micro text-textMuted">Start a Mavi conversation or terminal agent with + New agent.</p>
              {/if}
            </div>
          {:else}
            {#each visibleItems as item (item.id)}
              {@const selected = !composingMavi && effectiveSelectedItem?.id === item.id}
              <button
                type="button"
                class="w-full text-left p-3 rounded-lg border transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-accent {selected
                  ? 'bg-accent/10 border-accent ring-1 ring-accent/20'
                  : 'bg-surface border-edge hover:bg-surfaceHover/50'}"
                data-testid="agents-roster-card"
                data-item-id={item.id}
                data-runtime={item.runtime}
                aria-pressed={selected}
                onclick={() => selectItem(item)}
              >
                <div class="flex items-start justify-between gap-2">
                  <h3 class="text-sm font-semibold text-textPrimary leading-snug line-clamp-2">
                    {item.title}
                  </h3>
                </div>
                <div class="mt-2 flex items-center justify-between gap-2">
                  <div class="flex items-center gap-1.5 text-xs text-textMuted min-w-0">
                    {#if item.repoPath}
                      <RepoLogo path={item.repoPath} name={item.repoLabel} size={14} class="shrink-0" />
                    {:else}
                      <span class="inline-block w-2 h-2 rounded-full bg-textMuted/60 shrink-0" aria-hidden="true"></span>
                    {/if}
                    <span class="font-medium text-textSecondary truncate">{item.repoLabel}</span>
                    {#if item.runtime !== "mavi"}
                      <span aria-hidden="true">·</span>
                      {#if item.planeRow?.launcher}
                        <LauncherIcon kind={item.planeRow.launcher} size={11} class="shrink-0" />
                      {/if}
                      <span class="truncate">{item.runtimeLabel}</span>
                    {/if}
                  </div>
                  <span
                    class="gp-chip shrink-0 inline-flex items-center gap-1 text-micro"
                    data-tone={item.statusTone}
                  >
                    <span class="w-1.5 h-1.5 rounded-full {statusDotClass(item.statusTone)}" aria-hidden="true"></span>
                    <span>{item.statusLabel}</span>
                  </span>
                </div>
              </button>
            {/each}
          {/if}
        </div>

        <!-- WAI-ARIA vertical splitter -->
        <!-- Justified: WAI-ARIA window-splitter pattern. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize agents roster"
          tabindex="0"
          aria-valuemin={ROSTER_WIDTH_BOUNDS.min}
          aria-valuemax={ROSTER_WIDTH_BOUNDS.max}
          aria-valuenow={rosterWidth}
          style:z-index={LAYERS.STICKY}
          class="absolute top-0 right-[-3px] h-full w-[6px] cursor-col-resize hover:bg-accent/40 transition-colors"
          title="Drag to resize · double-click to reset · ←/→ to nudge"
          onpointerdown={startRosterResize}
          onpointermove={moveRosterResize}
          onpointerup={endRosterResize}
          onpointercancel={endRosterResize}
          onkeydown={rosterResizeKeydown}
          ondblclick={() => {
            if (Date.now() - lastRosterDragEndAt > 250) {
              rosterWidth = ROSTER_WIDTH_BOUNDS.default;
              writeStorage(ROSTER_WIDTH_KEY, String(rosterWidth));
            }
          }}
        ></div>
      </aside>

      <!-- Right Contextual Detail Pane -->
      <section
        class="flex-1 flex min-w-0 min-h-0 overflow-hidden bg-background"
        data-testid="agents-detail-pane"
        aria-label="Agent detail"
      >
        {#if composingMavi || effectiveSelectedItem?.runtime === "mavi"}
          <div class="flex-1 flex min-w-0 min-h-0 overflow-hidden" data-testid="agents-mavi-detail">
            <MaviPane
              bind:this={maviPaneRef}
              paneId={maviStore.panes[0]?.id ?? "pane-1"}
              threadKey={composingMavi ? null : (activeMaviRecord?.key ?? null)}
              focused={true}
              paneCount={1}
              showRailToggle={false}
              railOpen={true}
              {changesOpen}
              headerExtra={customize}
              onFocus={() => {
                const id = maviStore.panes[0]?.id;
                if (id) maviStore.focusPane(id);
              }}
              onSplit={() => {}}
              onClose={() => {}}
              onShowChanges={() => (changesOpen = true)}
              onToggleChanges={toggleChanges}
              onShowFile={(path) => {
                focusPath = path;
                changesOpen = true;
              }}
              onShowTurn={(turn) => {
                focusTurn = turn;
                focusPath = null;
                changesOpen = true;
              }}
              onOpenCustomize={() => (customizeOpen = true)}
              onRequestEnd={(target) => {
                endDialogTarget = target;
                endDialogOpen = true;
              }}
              onComposing={(on) => {
                if (!on && composingMavi) {
                  composingMavi = false;
                  if (maviStore.openKey) selectedItemId = `mavi:${maviStore.openKey}`;
                }
              }}
            />

            {#if changesOpen && activeMaviRecord && activeMaviThread && !composingMavi}
              <div
                class="agents-changes-col relative shrink-0 bg-surface/40"
                style:width="{maviPrefs.changesWidth}px"
              >
                <!-- Justified: WAI-ARIA window-splitter pattern. -->
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
                <div
                  role="separator"
                  aria-orientation="vertical"
                  aria-label="Resize changes panel"
                  tabindex="0"
                  aria-valuemin={MAVI_CHANGES_WIDTH_BOUNDS.min}
                  aria-valuemax={MAVI_CHANGES_WIDTH_BOUNDS.max}
                  aria-valuenow={maviPrefs.changesWidth}
                  style:z-index={LAYERS.STICKY}
                  class="absolute top-0 left-[-3px] h-full w-[6px] cursor-col-resize hover:bg-accent/40 transition-colors"
                  title="Drag to resize · double-click to reset · ←/→ to nudge"
                  onpointerdown={startChangesResize}
                  onpointermove={moveChangesResize}
                  onpointerup={endChangesResize}
                  onpointercancel={endChangesResize}
                  onkeydown={changesResizeKeydown}
                  ondblclick={() => {
                    if (Date.now() - lastChangesDragEndAt > 250) {
                      maviPrefs.setChangesWidth(MAVI_CHANGES_WIDTH_BOUNDS.default);
                    }
                  }}
                ></div>
                {#key activeMaviRecord.key}
                  <MaviChanges
                    thread={activeMaviThread}
                    root={activeMaviRoot}
                    sessionId={activeMaviRecord.sessionId}
                    bind:focus={focusPath}
                    bind:turn={focusTurn}
                    onHide={hideChanges}
                  />
                {/key}
              </div>
            {/if}
          </div>
        {:else if effectiveSelectedItem?.runtime === "inbox" && effectiveSelectedItem.inboxThread}
          <div class="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden" data-testid="agents-inbox-detail">
            <AgentInbox
              repoPath={activeRepoPath}
              embedded={true}
              focusThreadKey={effectiveSelectedItem.inboxThread.thread_key}
              focusSeq={inboxFocusSeq}
              onopenTask={openInboxTask}
            />
          </div>
        {:else if effectiveSelectedItem?.planeRow}
          {@const row = effectiveSelectedItem.planeRow}
          {@const parent = row.parentId ? (rowsById.get(row.parentId) ?? null) : null}
          {@const actions = agentRowActions(row, parent, $interfaceStore.terminalLauncher)}
          <AgentRuntimeDetail
            item={effectiveSelectedItem}
            {row}
            {actions}
            canDismiss={isInformationalRow(row)}
            starting={starting === row.id}
            {now}
            onRunAction={runAction}
            onDismiss={() => dismissNotice(row)}
          />
        {:else}
          <div class="flex-1 flex items-center justify-center p-6">
            <EmptyState
              icon={Bot}
              title={readingStill ? "Still reading" : failedReading ? "Sessions couldn't be read" : "Select an agent"}
              description={readingStill
                ? "Checking open repositories, live terminals, task runs, and Mavi threads."
                : "Choose an agent from the left roster to inspect its conversation, diffs, or terminal output, or start a new one."}
            >
              {#snippet actions()}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  onclick={startNewMaviThread}
                >
                  <Plus size={13} aria-hidden="true" />
                  <span>New agent</span>
                </button>
              {/snippet}
            </EmptyState>
          </div>
        {/if}
      </section>
    </div>
  {/if}

  {#snippet customize()}
    <MaviCustomizePopover bind:open={customizeOpen} />
  {/snippet}

  <MaviEndSessionDialog
    bind:open={endDialogOpen}
    title={endDialogTarget?.title ?? ""}
    working={endDialogTarget?.working ?? false}
    hasActivity={endDialogTarget?.hasActivity ?? false}
    onConfirm={(opts) => {
      const target = endDialogTarget;
      endDialogTarget = null;
      if (target) void confirmEndSession(target.key, opts);
    }}
    onclose={() => {
      endDialogTarget = null;
    }}
  />
</div>

<style>
  .agents-workspace {
    container-type: inline-size;
  }
  .agents-roster-col {
    max-width: 38cqi;
    min-height: 0;
  }
  .agents-changes-col {
    max-width: 48cqi;
    min-height: 0;
  }
</style>
