import { get } from "svelte/store";
import { Bot, Bug, Compass, MessagesSquare, CircleUserRound, Download, FileCode, FolderGit2, FolderOpen, GitBranch, GitCommitHorizontal, Keyboard, Layers, LayoutGrid, Lock, Moon, Percent, Plug, Plus, RefreshCw, Search, Settings, SquareArrowUpRightExit, Terminal, Trash, Undo2, Upload, Wrench, X } from "@lucide/svelte";
import { repoStore, type MutationTarget, type RepoState } from "../stores/repoStore";
import { themeStore } from "../stores/themeStore";
import { interfaceStore } from "../stores/interfaceStore";
import { focusModeStore } from "../stores/focusModeStore";
import { askConfirm, askText } from "../stores/modalStore";
import { WORKSPACE_PRESETS, formatLayoutSummary } from "../settings/profiles";
import { applySavedProfile, applyWorkspacePreset } from "../settings/applyWorkspacePreset";
import { runRegisteredAction } from "./actionRegistry";
import { promptQuickCommit } from "../commit/quickCommit";
import { VIEW_REGISTRY, describeDestination } from "../views/viewRegistry";
import { featureReasonForItem } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import { openSuspectsFor } from "../codeintel/openSuspects";
import { setEditorLens, showExplorerRail } from "../files/explorerLens";
import { hasUnstagedChanges } from "../files/fileStatus";
import { confirmAndDiscardFile } from "../files/discardFile";
import { requestTreeReveal } from "../files/revealRequests";
import { displayName, isCaseInsensitiveFs, isPathAmong, sameRepo } from "../repos/paths";
import { openSetupWizard } from "../tools/onboardingStore";
import { SESSION_TYPES } from "../terminal/tabs";
import { hostPlatform } from "../stores/platformStore";
import { terminalLaunchRequests } from "../terminal/launchRequests";
import { PALETTE_MODES, type PaletteItem, type PaletteMode } from "./model";
import { MANVI_FOCUS_LIST, type ManviFocusId } from "../ui/manviFocus";
import { openManviFocus } from "../ui/openManviFocus";
import { openConflicts } from "../ui/workConflicts";
import { bisectMark, bisectReplay, bisectReset, openBisect } from "../bisect/bisectStore";
import { policyActivityVisible } from "../harness/policyActivityVisible";
import { maviStore } from "../mavi/store.svelte";
import { composeMaviThread, showMaviThread } from "../mavi/navigate";
import { STATUS_LABEL, STATUS_PRIORITY, targetLabel } from "../mavi/threads";
import { harnessStore } from "../stores/harnessStore";
import { activeSelection } from "../terminal/activeSelection";
import { trayFor, trayProblem, trayText } from "../terminal/contextTray";
import { sendToAgentFromPage } from "../terminal/sendFromPage";
import { openInPreferredEditor } from "../desktop/openInEditor";
import { checkUpdatesFromMenu } from "../desktop/menuCommands";
import { openPatchDrawer } from "../patches/types";
import { toastStore } from "../stores/toastStore";
import { openInsightsInspector } from "../insights/inspectorStore";

/** The most Mavi threads the palette lists by name. */
const MAX_PALETTE_THREADS = 12;

const icons = { work: GitBranch, mavi: MessagesSquare, code: FileCode, history: Search, insights: Percent };
/** Palette phrases for the Manvi cards Policy used to hold, by focus target. */
const MANVI_PALETTE_LABELS: Readonly<Record<ManviFocusId, string>> = {
  harness: "Open Manvi policy settings — connection and capability boundary",
  model: "Open local model servers — the models Manvi and agents can use",
  steward: "Open Manvi system steward — periodic host checks, critical slowdown and cleanup",
  activity: "Open policy activity — Manvi verdicts, grants and the agent journal",
  cleanup: "Open branch and tag cleanup — merged branches and tags safe to delete",
};

/**
 * Words a section's command answered to before it was merged into another's.
 * "Scan dependencies and secrets" replaced "Scan npm vulnerabilities and
 * updates" and "Scan working tree for secrets", and the palette matches on
 * label, description and these keywords, so without them typing "npm" or
 * "vulnerabilities" stopped finding the pane that runs those scans.
 */
const MERGED_COMMAND_WORDS: Readonly<Record<string, string>> = {
  "insights:health": "npm vulnerabilities updates outdated audit advisories packages scan working tree secrets",
};
const dispatch = (event: string) => { window.dispatchEvent(new CustomEvent(event)); };

/**
 * Items for views and sections turned off in Settings → Features stay listed
 * with the reason, as every other unavailable command does.
 */
function withFeatureReasons(items: PaletteItem[]): PaletteItem[] {
  const disabled = disabledFeatures();
  if (disabled.length === 0) return items;
  return items.map((item) => {
    const reason = featureReasonForItem(item.id, disabled);
    return reason ? { ...item, disabledReason: reason } : item;
  });
}

export function repoUnavailable(state: RepoState): string | undefined {
  return !state.currentPath ? "Open a repository first." : state.isLoading ? "Wait for the repository to finish loading." : undefined;
}

export function worktreeUnavailable(state: RepoState): string | undefined {
  return repoUnavailable(state) ?? (state.isBare ? "This bare repository has no working tree." :
    state.operation.probeFailed ? "Operation status is unavailable. Refresh the repository first." :
    state.operation.operation ? `Finish the current Git operation in ${describeDestination("work", "overview")} first.` :
    state.statuses.some(file => file.is_conflicted) ? "Resolve conflicted files first." : undefined);
}

export interface PaletteHostActions {
  onClone?: () => void;
  onRebase?: () => void;
}

/**
 * The line the viewer has selected in `file`, or undefined: a selection in a
 * different file says nothing about where to land in this one. Compared as
 * repository paths, folding case where the file system does.
 */
function lineInEditor(file: string): number | undefined {
  const selection = activeSelection();
  return selection && sameRepo(selection.path, file, { caseInsensitive: isCaseInsensitiveFs() }) ? selection.startLine : undefined;
}

/** The palette's doors to sending code to an agent and to the open file. */
function agentSendCommands(state: RepoState, unavailable: string | undefined, checkOrigin: () => void): PaletteItem[] {
  const selection = activeSelection();
  const noSelection = "Select lines in an open file first: click a line number, shift-click to extend.";
  const range = selection ? `${selection.path} L${selection.startLine}${selection.endLine !== selection.startLine ? `–${selection.endLine}` : ""}` : null;
  const tray = state.currentPath ? trayFor(state.currentPath) : [];
  const file = state.selectedFilePath;
  const noFile = "Open a file in Explorer first.";
  return [
    {
      id: "agent-send-selection", label: "Send selection to agent — @file#Lx-Ly into the recipient session",
      description: range ? `Inserts a reference to ${range}, unsubmitted.` : "Inserts a reference to the selected lines, unsubmitted.",
      keywords: "agent terminal send reference mention selection lines claude codex", category: "Workspace", icon: Bot,
      disabledReason: unavailable ?? (selection ? undefined : noSelection),
      action: () => { checkOrigin(); selection?.sendReference(); },
    },
    {
      id: "agent-send-selection-content", label: "Send selection content to agent — the lines in a code block",
      description: range ? `Inserts ${range} as a fenced block, unsubmitted, at most 8 KiB with any cut stated.` : "Inserts the selected lines as a fenced block, unsubmitted.",
      keywords: "agent terminal send code content snippet selection lines claude codex", category: "Workspace", icon: Bot,
      disabledReason: unavailable ?? (selection ? undefined : noSelection),
      action: () => { checkOrigin(); selection?.sendContent(); },
    },
    {
      id: "agent-insert-tray", label: "Insert context tray — every set-aside range, as references",
      description: tray.length ? `Inserts ${tray.length} ${tray.length === 1 ? "reference" : "references"}, unsubmitted.` : "Set ranges aside with Add to tray in a file viewer, then insert them together.",
      keywords: "agent terminal context tray references insert all ranges", category: "Workspace", icon: Bot,
      disabledReason: unavailable ?? trayProblem(tray) ?? undefined,
      action: async () => { checkOrigin(); await sendToAgentFromPage(trayText(tray)); },
    },
    {
      id: "file-open-in-terminal-split", label: "Open active file in terminal split — beside the sessions",
      description: file ? `Opens ${file} in a pane of the terminal dock.` : "Opens the file Explorer has open in a pane of the terminal dock.",
      keywords: "file terminal split pane open dock", category: "Workspace", icon: Terminal,
      disabledReason: unavailable ?? (file ? undefined : noFile),
      action: async () => {
        checkOrigin();
        const path = get(repoStore).currentPath;
        if (!path || !file) throw Error(noFile);
        // Request first, then show the dock, as the session launchers do.
        const opened = terminalLaunchRequests.requestFile(path, file, null, null, undefined, { mode: "split", focus: true });
        repoStore.setTerminalOpen(true);
        await opened;
      },
    },
    {
      id: "file-open-in-editor", label: "Open active file in editor — your external editor, at the selected line",
      description: file
        ? `Opens ${file}${lineInEditor(file) ? ` at line ${lineInEditor(file)}` : ""} in the editor chosen in Settings (VS Code, Antigravity IDE, Cursor or Zed).`
        : "Opens the file Explorer has open in the external editor chosen in Settings, at the selected line when the viewer has one.",
      keywords: "file open external editor ide vscode vs code antigravity cursor zed line goto launch", category: "Workspace", icon: SquareArrowUpRightExit,
      disabledReason: unavailable ?? (file ? undefined : noFile),
      action: async () => {
        checkOrigin();
        // `checkOrigin` proved the active repository is still the one this palette was built for.
        const path = state.currentPath;
        if (!path || !file) throw Error(noFile);
        // Read again now: the selection may have moved since the palette was built.
        await openInPreferredEditor(path, file, { line: lineInEditor(file) });
      },
    },
    {
      id: "file-reveal-in-explorer", label: "Reveal active file in explorer — in the file tree",
      description: file ? `Shows ${file} in the Code page's file tree.` : "Shows the file Explorer has open in the Code page's file tree.",
      keywords: "file reveal explorer tree locate code page", category: "Workspace", icon: FileCode,
      disabledReason: unavailable ?? (file ? undefined : noFile),
      action: async () => {
        checkOrigin();
        if (!file) throw Error(noFile);
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("code");
        showExplorerRail("files");
        // The file is already the selection, so the trees' own reveal-on-selection
        // would not fire. Ask them directly; the selection is left alone.
        requestTreeReveal(file);
      },
    },
  ];
}

export function buildCommands(state: RepoState, changeMode: (mode: PaletteMode) => void, host: PaletteHostActions = {}): PaletteItem[] {
  const unavailable = repoUnavailable(state);
  const worktree = worktreeUnavailable(state);
  const active = state.openTabs.find(tab => tab.isActive);
  const currentFileStatus = state.selectedFilePath
    ? state.statuses.find(status => status.path === state.selectedFilePath)
    : undefined;
  const discardFilePath =
    state.selectedCommitId === null &&
    !state.selectedIsStaged &&
    state.selectedFilePath &&
    currentFileStatus &&
    hasUnstagedChanges(currentFileStatus)
      ? state.selectedFilePath
      : null;
  const discardDisabledReason =
    worktree ??
    (state.selectedCommitId !== null
      ? "Select an unstaged working-tree file first (commit and compare diffs cannot be discarded)."
      : !state.selectedFilePath
        ? "Select an unstaged file first."
        : state.selectedIsStaged || !currentFileStatus || !hasUnstagedChanges(currentFileStatus)
          ? "The selected file has no unstaged changes to discard."
          : undefined);
  // The repository this palette was built for. Every command that mutates it
  // passes this to the store, which runs there or refuses; a command that does
  // not go through the store (the terminal launch) checks it with `checkOrigin`.
  const target: MutationTarget | null = state.activeTabId && state.currentPath ? { tabId: state.activeTabId, path: state.currentPath } : null;
  const checkOrigin = () => {
    if (!repoStore.targetIsActive(target)) {
      throw Error("The active repository changed. Run the command again in the intended repository.");
    }
  };
  const navigate = (path: string) => async () => {
    const opened = await repoStore.openRepo(path);
    const current = get(repoStore);
    if (!opened || !current.currentPath || !sameRepo(current.currentPath, path, { caseInsensitive: isCaseInsensitiveFs() })) {
      throw Error(current.error || "The repository couldn't be opened.");
    }
  };
  // Read once per build, like `state`: the palette is rebuilt when it opens.
  const harness = get(harnessStore);
  const prefs = get(interfaceStore);
  const focusActive = get(focusModeStore).active;
  const presetCommands: PaletteItem[] = WORKSPACE_PRESETS.map((preset) => {
    const ergonomics = formatLayoutSummary(preset.prefsPatch);
    return {
      id: `preset:${preset.id}`,
      label: `Apply workspace preset: ${preset.name}`,
      description: ergonomics ? `${preset.summary} · ${ergonomics}` : preset.summary,
      keywords: `workspace preset profile layout ergonomics ${preset.id} ${preset.name} ${ergonomics}`,
      category: "Workspace presets",
      icon: LayoutGrid,
      badge: prefs.activeProfileId === preset.id ? "Active" : undefined,
      action: async () => {
        const res = await applyWorkspacePreset(preset);
        if (!res.ok) throw Error(res.error ?? `Preset "${preset.name}" couldn't be applied.`);
      },
    };
  });
  const savedProfileCommands: PaletteItem[] = prefs.savedProfiles.map((profile) => {
    const ergonomics = formatLayoutSummary(profile.payload);
    return {
      id: `profile:${profile.id}`,
      label: `Switch to saved profile: ${profile.name}`,
      description: ergonomics || "Apply saved workspace profile",
      keywords: `saved profile workspace preset layout ${profile.name} ${ergonomics}`,
      category: "Saved profiles",
      icon: Layers,
      badge: prefs.activeProfileId === profile.id ? "Active" : undefined,
      action: async () => {
        const res = await applySavedProfile(profile);
        if (!res.ok) throw Error(res.error ?? `Profile "${profile.name}" couldn't be applied.`);
      },
    };
  });
  const layoutCommands: PaletteItem[] = [
    {
      id: "focus.toggle",
      label: "Toggle Agent Focus",
      description: focusActive
        ? "Exit Agent Focus and restore your previous tabs and dock state"
        : "Focus Work and Mavi with the terminal dock expanded",
      keywords: "agent focus mode enter exit zen hide secondary tabs dock",
      category: "Layout",
      icon: Compass,
      shortcut: "⌘⇧Z",
      badge: focusActive ? "Active" : undefined,
      action: () => { runRegisteredAction("focus.toggle"); },
    },
    {
      id: "layout.sidebarSide",
      label: `Move sidebar to ${prefs.sidebarSide === "left" ? "right" : "left"}`,
      description: `Current sidebar side: ${prefs.sidebarSide}`,
      keywords: "layout geometry sidebar side left right position",
      category: "Layout",
      icon: LayoutGrid,
      action: () => { runRegisteredAction("layout.sidebarSide"); },
    },
    {
      id: "layout.dockPosition",
      label: `Move terminal dock to ${prefs.terminalDockPosition === "bottom" ? "right" : "bottom"}`,
      description: `Current terminal dock position: ${prefs.terminalDockPosition}`,
      keywords: "layout geometry terminal dock position bottom right edge",
      category: "Layout",
      icon: Terminal,
      action: () => { runRegisteredAction("layout.dockPosition"); },
    },
    {
      id: "layout.density",
      label: `Cycle interface density (${prefs.density})`,
      description: "Cycle between compact, comfortable, and spacious density",
      keywords: "layout geometry density compact comfortable spacious spacing",
      category: "Layout",
      icon: Layers,
      action: () => { runRegisteredAction("layout.density"); },
    },
    {
      id: "layout.panelMode.sidebar",
      label: `Switch sidebar to ${prefs.panelModes.sidebar === "docked" ? "overlay" : "docked"} mode`,
      description: `Current sidebar panel mode: ${prefs.panelModes.sidebar}`,
      keywords: "layout geometry sidebar panel mode docked overlay floating",
      category: "Layout",
      icon: LayoutGrid,
      action: () => { runRegisteredAction("layout.panelMode.sidebar"); },
    },
    {
      id: "layout.panelMode.dock",
      label: `Switch terminal dock to ${prefs.panelModes.dock === "docked" ? "overlay" : "docked"} mode`,
      description: `Current terminal dock panel mode: ${prefs.panelModes.dock}`,
      keywords: "layout geometry terminal dock panel mode docked overlay floating",
      category: "Layout",
      icon: Terminal,
      action: () => { runRegisteredAction("layout.panelMode.dock"); },
    },
  ];
  const views: PaletteItem[] = Object.values(VIEW_REGISTRY).flatMap(view => [
    { id: view.id, label: view.paletteCommand ?? `Open ${view.label}`, description: view.summary, category: "Views", icon: icons[view.id], disabledReason: unavailable, action: () => {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab(view.id);
    } },
    ...(view.sections ?? []).map(section => ({
      id: `${view.id}:${section.id}`, label: section.paletteCommand ?? `Open ${view.label} ${section.label}`,
      description: `${view.label} → ${section.label} · ${section.summary}`, keywords: `${view.label} ${section.label} ${MERGED_COMMAND_WORDS[`${view.id}:${section.id}`] ?? ""}`.trim(), category: "Views", icon: icons[view.id], disabledReason: unavailable,
      action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab(view.id, section.id);
      },
    })),
    // Reflog was a History section, and the palette was one of its doors.
    // It folded into Graph as a list (views/historyList.ts), so this door
    // lands on Graph and switches the list; the registry derives no command
    // for it because it is no longer a section.
    ...(view.id === "history" ? [{
      id: "history:head-moves", label: "Open Reflog — HEAD movements and recovery points",
      description: "History → Graph → HEAD moves · Every movement of HEAD, including commits a reset or amend left behind.",
      keywords: "History Graph reflog HEAD moves recovery undo reset", category: "Views", icon: icons.history, disabledReason: unavailable,
      action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("history", "graph");
        repoStore.setHistoryList("moves");
      },
    }, {
      id: "history:agent-ops", label: "Open Agent ops — pre-write snapshots and undo",
      description: "History → Graph → Agent ops · Pre-write ref snapshots recorded under refs/gitpulse/ops, with restorable undo.",
      keywords: "History Graph reflog agent ops snapshots undo restore", category: "Views", icon: icons.history, disabledReason: unavailable,
      action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("history", "graph");
        repoStore.setHistoryList("ops");
      },
    }, {
      // Suspects folded the same way, as Graph's third list. The id is the
      // one the registry derived for it as a section, so a remembered command
      // still finds it. The list is set after the section: naming Graph
      // resets it to the commit graph.
      id: "history:suspects", label: "Find regression suspects — which commit broke this symbol",
      description: "History → Graph → Suspects · Which commit since a known-good ref could have caused a symptom. Ranked by what the call graph reaches, not by how recent they are; the window ends at the indexed commit, not at HEAD.",
      keywords: "History Graph suspects regression bisect blame symptom broke", category: "Views", icon: icons.history, disabledReason: unavailable,
      action: () => openSuspectsFor(),
    }, {
      // Explorer's way in: the open file is the symptom. The file node is the
      // one graph node that answers for a whole file.
      id: "history:suspects-file", label: "Find suspects for the open file — which commit broke it",
      description: state.selectedFilePath
        ? `History → Graph → Suspects · Rank the commits since the last known good by what the call graph reaches from ${state.selectedFilePath}.`
        : "History → Graph → Suspects · Open a file in Explorer first; its path becomes the symptom.",
      keywords: "History Graph suspects regression file symptom broke explorer", category: "Views", icon: icons.history,
      disabledReason: unavailable ?? (state.selectedFilePath ? undefined : "Open a file in Explorer first"),
      action: () => openSuspectsFor(state.selectedFilePath),
    }, {
      id: "history:bisect", label: "Open Bisect — find the commit that introduced a regression",
      description: "History → Graph → Bisect · Start a manual or automated git bisect run with a live test log and undoable verdict history.",
      keywords: "History Graph bisect regression run good bad skip replay undo log", category: "Views", icon: icons.history, disabledReason: unavailable,
      action: () => openBisect(),
    }] : []),
    // Resolve and Policy were sections of Work, and the palette was one of
    // their doors. Their content moved to the surfaces that own its subject,
    // so the registry derives no command for them; these keep a reader who
    // types "resolve", "conflicts", "policy" or "cleanup" landing on the card
    // that answers it rather than on nothing.
    ...(view.id === "insights" ? [{
      id: "insights:search-inspector",
      label: "Open Session Search & MCP Inspector",
      description: "Insights · Search agent session transcripts and inspect recent MCP tool calls",
      keywords: "insights provenance mcp fts search transcript session inspector calls diagnostics",
      category: "Views",
      icon: Search,
      closeBefore: true,
      disabledReason: unavailable,
      action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("insights");
        openInsightsInspector("fts");
      },
    }] : []),
    ...(view.id === "work" ? [
      {
        id: "work:tasks", label: "Open repository Tasks — issues, bugs and features",
        description: "Tasks · Track this repository's issues, bugs, features and shared tasks on the unified Kanban board.",
        keywords: "Work Tasks Kanban issues bugs features repository board", category: "Workspace", icon: icons.work,
        disabledReason: unavailable,
        action: () => {
          interfaceStore.setTasksOpen(true);
        },
      },
      {
        id: "work:conflicts", label: "Resolve conflicts — open the conflict editor or finish a parked merge",
        description: "Work → Overview · Open the conflict editor, review saved drafts, or finish a parked merge, rebase or cherry-pick.",
        keywords: "Work Overview Resolve conflicts editor drafts merge rebase cherry-pick parked continue abort markers", category: "Views", icon: icons.work,
        disabledReason: unavailable ?? (state.isBare ? "This bare repository has no working tree." : undefined),
        action: () => {
          interfaceStore.setGlobalSurface("repository");
          openConflicts();
        },
      },
      ...MANVI_FOCUS_LIST.map(target => ({
        id: `manvi:${target.id}`, label: MANVI_PALETTE_LABELS[target.id],
        description: `${target.destination.label} → ${target.label}`,
        keywords: `Manvi Policy ${target.destination.label.replace("→", "")} ${target.label}`, category: "Views", icon: icons.work,
        disabledReason: target.destination.kind === "settings" ? undefined
          : unavailable ?? (target.id === "activity" && !policyActivityVisible(harness.harness, harness.actions.length, harness.error)
            ? "Manvi is not installed and nothing has been recorded." : undefined),
        action: () => {
          if (target.destination.kind === "view") interfaceStore.setGlobalSurface("repository");
          openManviFocus(target.id);
        },
      })),
    ] : []),
  ]);
  // Search and Blame were sections of Code; they are toggles inside Explorer
  // now (`files/explorerLens.ts`), so the registry no longer generates their
  // doors. They keep the ids and labels they had, so a remembered command
  // still finds them, and each lands on Explorer already showing its toggle.
  const explorerToggles: PaletteItem[] = [
    { id: "code:search", label: "Open Search — find text across the repository", description: "Code → Explorer → Search · Search file contents across the working tree or a revision, beside the editor. A capped, cut or canceled result says it is partial.", keywords: "Code Explorer Search find grep text contents", category: "Views", icon: icons.code, disabledReason: unavailable, action: () => {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("code", "explorer");
      showExplorerRail("search");
    } },
    { id: "code:blame", label: "Open Blame — line authorship and code age", description: "Code → Explorer → Blame · Who last touched each line of the open file, and how old that code is.", keywords: "Code Explorer Blame authorship annotate age", category: "Views", icon: icons.code, disabledReason: unavailable, action: () => {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("code", "explorer");
      setEditorLens("blame");
    } },
  ];
  return withFeatureReasons([
    { id: "open_repo", label: "Open repository…", description: "Choose a local Git repository", category: "Repositories", icon: FolderOpen, shortcut: "⌘T", closeBefore: true, action: () => repoStore.pickAndOpenRepo() },
    { id: "clone_repo", label: "Clone repository…", description: "Clone a remote repository to a local folder", category: "Repositories", icon: Download, closeBefore: true, disabledReason: host.onClone ? undefined : "Cloning is unavailable in this window.", action: () => host.onClone?.() },
    { id: "tasks", label: "Open Tasks — global and workspace Kanban boards", category: "Workspace", icon: LayoutGrid, action: () => interfaceStore.setGlobalSurface("tasks") },
    { id: "fleet", label: "Open Fleet — every repository at a glance", category: "Workspace", icon: LayoutGrid, action: () => interfaceStore.setFleetOpen(true) },
    { id: "agents", label: "Open Agents — sessions, worktrees, and what needs you", category: "Workspace", icon: Bot, shortcut: "⌘⇧A", action: () => interfaceStore.setAgentsOpen(true) },
    { id: "terminal-dock", label: "Toggle dock — shell, agents and files under this repository", keywords: "terminal shell console files agents", category: "Workspace", icon: Terminal, shortcut: "⌃`", disabledReason: unavailable, action: () => repoStore.toggleTerminal() },
    { id: "mavi:new", label: "New Mavi thread — ask an agent in a conversation", category: "Mavi", icon: MessagesSquare, keywords: "agent chat claude conversation", disabledReason: unavailable, action: () => composeMaviThread() },
    {
      id: "mavi:ask-file",
      label: "Ask about the open file in Mavi",
      description: state.selectedFilePath ?? undefined,
      category: "Mavi",
      icon: MessagesSquare,
      keywords: "agent chat explain review",
      disabledReason: unavailable ?? (state.selectedFilePath ? undefined : "Open a file in Explorer first."),
      action: () => composeMaviThread(`@${state.selectedFilePath} `),
    },
    // The threads people come back to: those that need them first, capped so
    // a long history cannot flood the palette.
    ...[...maviStore.records]
      .sort((a, b) => STATUS_PRIORITY.indexOf(maviStore.status(a)) - STATUS_PRIORITY.indexOf(maviStore.status(b)) || b.lastActivityAt - a.lastActivityAt)
      .slice(0, MAX_PALETTE_THREADS)
      .map((record) => ({
        id: `mavi:thread:${record.key}`,
        label: `Open Mavi thread: ${record.title}`,
        description: targetLabel(record.target),
        category: "Mavi",
        icon: MessagesSquare,
        badge: STATUS_LABEL[maviStore.status(record)],
        action: () => showMaviThread(record.key),
      })),
    // Starting a session had exactly one door: open the dock, then find the
    // launcher dropdown and the + beside it. Naming each launcher here makes
    // "give me Claude in this repository" one phrase, and it works whether or
    // not the dock is already showing.
    ...SESSION_TYPES.map((launcher) => ({
      id: `terminal-new-${launcher.kind}`,
      label: launcher.kind === "shell"
        ? "New terminal session — a shell in this repository"
        : launcher.kind === "browser"
          ? "New browser session — a local dev server in the dock"
          : `New ${launcher.label} session — in this repository`,
      keywords: launcher.kind === "browser"
        ? "terminal session new browser web page localhost dev server preview inspect"
        : `terminal shell session new ${launcher.label}`,
      category: "Workspace",
      icon: Terminal,
      disabledReason: launcher.kind === "browser" && !get(hostPlatform).browser_sessions
        ? "Browser sessions are not available on this computer yet."
        : unavailable,
      action: async () => {
        // The palette captured `state` when it was built; refuse rather than
        // start a shell in whichever repository is in front NOW.
        checkOrigin();
        const path = get(repoStore).currentPath;
        if (!path) throw Error("Open a repository first.");
        // Request first, then show the dock: the request is a bounded handoff
        // that waits for the panel, which may still be loading lazily.
        const launched = terminalLaunchRequests.request(path, launcher.kind);
        repoStore.setTerminalOpen(true);
        await launched;
      },
    })),
    // Sending code to an agent. Each is listed with its reason when it cannot run
    // now (no line selected, nothing in the tray, no open file) rather than hidden.
    ...agentSendCommands(state, unavailable, checkOrigin),
    { id: "refresh", label: "Refresh repository status", category: "Repository", icon: RefreshCw, shortcut: "⌘R", disabledReason: unavailable, action: () => repoStore.refresh() },
    { id: "quick_commit", label: "Quick commit…", description: "Stage all changes and commit with a message", category: "Git actions", icon: GitCommitHorizontal, shortcut: "⌘Enter", closeBefore: true, disabledReason: worktree ?? (state.statuses.length ? undefined : "Nothing to commit."), action: () => promptQuickCommit() },
    { id: "discard_current_file", label: "Discard changes in current file…", description: discardFilePath ? `Revert all uncommitted changes in ${discardFilePath}` : "Revert all uncommitted changes in the selected unstaged file", keywords: "discard revert undo restore reset working tree file changes", category: "Git actions", icon: Undo2, closeBefore: true, disabledReason: discardDisabledReason, action: async () => {
      if (!discardFilePath) return { ok: false };
      return confirmAndDiscardFile(discardFilePath, { target, repoPath: state.currentPath });
    } },
    { id: "new_branch", label: "Create branch…", category: "Git actions", icon: Plus, closeBefore: true, disabledReason: worktree, action: async () => {
      const name = await askText({ title: "Create branch", message: "New branch name", placeholder: "feat/name", confirmLabel: "Create" });
      if (!name?.trim()) return { ok: false };
      return repoStore.createBranch(name.trim(), undefined, target);
    } },
    { id: "rename_branch", label: "Rename current branch…", description: state.currentBranch ?? "Detached HEAD", category: "Git actions", icon: GitBranch, closeBefore: true, disabledReason: worktree ?? (!state.currentBranch ? "Check out a local branch first." : undefined), action: async () => {
      const current = state.currentBranch;
      if (!current) return { ok: false };
      const name = await askText({ title: "Rename branch", message: current, initialValue: current, confirmLabel: "Rename" });
      if (!name?.trim() || name.trim() === current) return { ok: false };
      return repoStore.renameBranch(current, name.trim(), target);
    } },
    { id: "fetch", label: "Fetch all remotes", category: "Git actions", icon: Download, disabledReason: unavailable, action: () => repoStore.fetch(undefined, target) },
    { id: "pull", label: "Pull (fast-forward)", category: "Git actions", icon: Download, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, undefined, target) },
    { id: "pull-rebase", label: "Pull (rebase local commits)", description: "git pull --rebase: replay your unpushed commits on top of the upstream instead of merging", category: "Git actions", icon: Download, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, true, target) },
    { id: "push", label: "Push current branch", category: "Git actions", icon: Upload, disabledReason: unavailable ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.push(undefined, undefined, false, target) },
    { id: "push-force-lease", label: "Force push current branch (with lease)…", description: "git push --force-with-lease --force-if-includes: safely overwrite remote history after a rebase or amend", category: "Git actions", icon: Upload, closeBefore: true, disabledReason: unavailable ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: async () => {
      const branchLabel = state.currentBranch ?? "current branch";
      const ok = await askConfirm({
        title: "Force push with lease",
        message: `Force-push ${branchLabel} using --force-with-lease --force-if-includes?\n\nThis overwrites remote history only if no unseen commits were pushed to the remote.`,
        confirmLabel: "Force Push with Lease",
        destructive: true,
      });
      if (!ok) return { ok: false };
      return repoStore.push(undefined, undefined, true, target);
    } },
    { id: "rebase", label: "Interactive rebase…", description: "Open the rebase planner to review commits before applying changes", category: "Git actions", icon: GitBranch, closeBefore: true, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : !host.onRebase ? "The rebase planner is unavailable in this window." : undefined), action: () => host.onRebase?.() },
    { id: "clean_branches", label: "Clean stale / dead branches…", description: "Identify and safely prune merged and stale branches with deadbranch", category: "Git actions", icon: Trash, closeBefore: true, disabledReason: unavailable, action: () => dispatch("waylode:branch-cleanup") },
    { id: "export_patches", label: "Export patches…", description: "Export commits, ranges, or local diffs as .patch or .mbox series", category: "Git actions", icon: FileCode, closeBefore: true, disabledReason: unavailable, action: () => openPatchDrawer({ tab: "export", commitId: state.selectedCommitId }) },
    { id: "apply_patches", label: "Apply patches…", description: "Preview dry-run conflicts and apply .patch or .mbox files", category: "Git actions", icon: FileCode, closeBefore: true, disabledReason: worktree, action: () => openPatchDrawer({ tab: "apply" }) },
    { id: "stash", label: "Stash working tree", category: "Git actions", icon: Layers, disabledReason: worktree ?? (state.statuses.length ? undefined : "The working tree is clean."), action: () => repoStore.stashSave(undefined, undefined, target) },
    { id: "stash_pop", label: "Pop stash", description: state.stashEntries[0]?.subject ?? "Apply and remove the latest stash", category: "Git actions", icon: Layers, disabledReason: worktree ?? (state.stashFailed ? "Stash status is unavailable. Refresh first." : !state.stashEntries.length ? "No stash entries in this repository." : undefined), action: () => repoStore.stashPop(target) },
    { id: "bisect_start", label: "Start bisect…", description: "Open History → Graph → Bisect to configure bad/good refs or run git bisect run", keywords: "git bisect start regression run", category: "Git actions", icon: Compass, disabledReason: worktree, action: () => openBisect() },
    { id: "bisect_good", label: "Bisect: mark current commit good", description: "Record the current commit as good and step to the next candidate", keywords: "git bisect good verdict", category: "Git actions", icon: GitCommitHorizontal, disabledReason: unavailable ?? (state.operation.operation?.kind === "Bisect" ? undefined : "Start a bisect session first."), action: async () => { checkOrigin(); if (!state.currentPath) return { ok: false }; return bisectMark(state.currentPath, "good"); } },
    { id: "bisect_bad", label: "Bisect: mark current commit bad", description: "Record the current commit as bad and step to the next candidate", keywords: "git bisect bad verdict", category: "Git actions", icon: GitCommitHorizontal, disabledReason: unavailable ?? (state.operation.operation?.kind === "Bisect" ? undefined : "Start a bisect session first."), action: async () => { checkOrigin(); if (!state.currentPath) return { ok: false }; return bisectMark(state.currentPath, "bad"); } },
    { id: "bisect_skip", label: "Bisect: skip current commit", description: "Skip an untestable commit and move to another bisect candidate", keywords: "git bisect skip verdict", category: "Git actions", icon: GitCommitHorizontal, disabledReason: unavailable ?? (state.operation.operation?.kind === "Bisect" ? undefined : "Start a bisect session first."), action: async () => { checkOrigin(); if (!state.currentPath) return { ok: false }; return bisectMark(state.currentPath, "skip"); } },
    { id: "bisect_undo", label: "Bisect: undo last step", description: "Replay BISECT_LOG up to the previous verdict", keywords: "git bisect undo replay", category: "Git actions", icon: RefreshCw, disabledReason: unavailable ?? (state.operation.operation?.kind === "Bisect" && state.operation.operation.bisect?.can_undo ? undefined : "No bisect step is available to undo."), action: async () => { checkOrigin(); if (!state.currentPath) return { ok: false }; return bisectReplay(state.currentPath, { undoLast: true }); } },
    { id: "bisect_reset", label: "Bisect: end bisect (reset)", description: "End the active bisect session and return to your starting checkout", keywords: "git bisect reset end abort", category: "Git actions", icon: X, disabledReason: unavailable ?? (state.operation.operation?.kind === "Bisect" ? undefined : "No bisect session is in progress."), action: async () => { checkOrigin(); if (!state.currentPath) return { ok: false }; return bisectReset(state.currentPath); } },
    ...views,
    ...explorerToggles,
    ...PALETTE_MODES.filter(entry => entry.mode !== "commands").map(entry => ({ id: `search:${entry.mode}`, label: `Search ${entry.label.toLowerCase()}`, description: entry.hint, category: "Search", icon: Search, keepOpen: true, action: () => changeMode(entry.mode) })),
    { id: "close_tab", label: "Close repository tab", category: "Repositories", icon: X, shortcut: "⌘⇧W", disabledReason: unavailable, action: () => repoStore.closeActiveTab() },
    { id: "next_tab", label: "Next repository tab", category: "Repositories", icon: FolderGit2, shortcut: "Ctrl+Tab", disabledReason: state.openTabs.length < 2 ? "Open another repository tab first." : undefined, action: () => repoStore.nextTab() },
    { id: "prev_tab", label: "Previous repository tab", category: "Repositories", icon: FolderGit2, shortcut: "Ctrl+⇧+Tab", disabledReason: state.openTabs.length < 2 ? "Open another repository tab first." : undefined, action: () => repoStore.prevTab() },
    { id: "reopen_tab", label: "Reopen closed repository", category: "Repositories", icon: FolderGit2, disabledReason: state.lastClosed.length ? undefined : "No closed repository to reopen.", action: () => repoStore.reopenLastClosed() },
    { id: "move_tab_left", label: "Move repository tab left", category: "Repositories", icon: FolderGit2, shortcut: "Ctrl+⇧+←", disabledReason: !active || !repoStore.canMoveTab(active.id, -1) ? "This tab is already first." : undefined, action: () => { if (active) repoStore.moveTabBy(active.id, -1); } },
    { id: "move_tab_right", label: "Move repository tab right", category: "Repositories", icon: FolderGit2, shortcut: "Ctrl+⇧+→", disabledReason: !active || !repoStore.canMoveTab(active.id, 1) ? "This tab is already last." : undefined, action: () => { if (active) repoStore.moveTabBy(active.id, 1); } },
    { id: "group_by_parent_folder", label: "Group all repositories by parent folder", category: "Repositories", icon: FolderGit2, disabledReason: state.openTabs.length < 2 ? "Open multiple repositories first." : undefined, action: () => repoStore.groupByParentFolder() },
    { id: "collapse_all_groups", label: "Collapse all repository groups", category: "Repositories", icon: FolderGit2, disabledReason: state.openTabs.every(t => !t.group) ? "No repositories are currently grouped." : undefined, action: () => repoStore.collapseAllGroups() },
    { id: "collapse_inactive_groups", label: "Collapse inactive repository groups", category: "Repositories", icon: FolderGit2, disabledReason: state.openTabs.every(t => !t.group) ? "No repositories are currently grouped." : undefined, action: () => repoStore.collapseInactiveGroups() },
    { id: "collapse_inactive_group_tabs", label: "Collapse inactive tabs in groups", category: "Repositories", icon: FolderGit2, disabledReason: state.openTabs.every(t => !t.group) ? "No repositories are currently grouped." : undefined, action: () => interfaceStore.setCollapseInactiveGroupTabs(!get(interfaceStore).collapseInactiveGroupTabs) },
    { id: "collapse_inactive_include_shells", label: "Toggle collapsing active shells in inactive tabs", category: "Repositories", icon: FolderGit2, action: () => interfaceStore.toggleCollapseInactiveIncludeShells() },
    { id: "expand_all_groups", label: "Expand all repository groups", category: "Repositories", icon: FolderGit2, disabledReason: (!state.collapsedGroups || state.collapsedGroups.length === 0) ? "No repository groups are currently collapsed." : undefined, action: () => repoStore.expandAllGroups() },
    { id: "ungroup_all", label: "Ungroup all repositories", category: "Repositories", icon: FolderGit2, disabledReason: state.openTabs.every(t => !t.group) ? "No repositories are currently grouped." : undefined, action: () => repoStore.ungroupTabs() },
    ...state.openTabs.map(tab => ({
      id: `switch:${tab.id}`,
      label: `Switch to ${tab.label}`,
      description: tab.path,
      keywords: tab.isActive ? "active current" : undefined,
      category: "Open repositories",
      icon: FolderGit2,
      badge: tab.isActive ? "Active" : undefined,
      disabledReason: tab.isActive ? `Already on ${tab.label}. Choose another repository to switch.` : undefined,
      action: navigate(tab.path),
    })),
    ...state.recentRepos.filter(path => !isPathAmong(path, state.openTabs.map(tab => tab.path), { caseInsensitive: isCaseInsensitiveFs() })).map(path => ({ id: `recent:${path}`, label: `Open recent ${displayName(path)}`, description: path, category: "Recent repositories", icon: FolderGit2, action: navigate(path) })),
    { id: "theme", label: "Toggle dark / light theme", category: "Appearance", icon: Moon, keywords: "appearance color", action: () => themeStore.toggle() },
    { id: "theme_system", label: "Use system appearance", category: "Appearance", icon: Moon, action: () => themeStore.setPreference("system") },
    { id: "theme_light", label: "Use light appearance", category: "Appearance", icon: Moon, action: () => themeStore.setPreference("light") },
    { id: "theme_dark", label: "Use dark appearance", category: "Appearance", icon: Moon, action: () => themeStore.setPreference("dark") },
    { id: "toggle_author_avatars", label: "Toggle author avatars", category: "Appearance", icon: CircleUserRound, action: () => interfaceStore.toggleGraphAvatars() },
    { id: "zoom_in", label: "Zoom in", keywords: "zoom in", category: "Appearance", icon: Plus, shortcut: "⌘+", action: () => interfaceStore.zoomIn() },
    { id: "zoom_out", label: "Zoom out", keywords: "zoom out", category: "Appearance", icon: Search, shortcut: "⌘−", action: () => interfaceStore.zoomOut() },
    { id: "zoom_reset", label: "Actual size", keywords: "zoom reset", category: "Appearance", icon: RefreshCw, shortcut: "⌘0", action: () => interfaceStore.resetZoom() },
    ...presetCommands,
    ...savedProfileCommands,
    ...layoutCommands,
    { id: "shortcuts", label: "Keyboard shortcuts cheat sheet", category: "Help", icon: Keyboard, shortcut: "⌘/", closeBefore: true, action: () => dispatch("waylode:shortcuts") },
    { id: "terminal_flicker", label: "Mark terminal flicker", description: "Stamp this moment and copy the last minute of terminal resizes, renderer swaps and context losses", keywords: "terminal flicker resize repaint renderer webgl glitch", category: "Help", icon: Bug, closeBefore: true, action: () => import("../terminal/resizeLogDiagnostics").then(({ markTerminalFlicker }) => markTerminalFlicker()).then(({ copied }) => { toastStore.add(copied ? { kind: "success", message: "Terminal flicker marked; the last minute of resizes is on the clipboard." } : { kind: "warning", message: "Terminal flicker marked, but the clipboard refused the report. In the desktop app the resize lines are in the app log." }); }).catch((error: unknown) => { toastStore.add({ kind: "error", message: `Terminal flicker was not marked: ${error instanceof Error ? error.message : String(error)}` }); }) },
    { id: "diagnostics", label: "Open diagnostics", category: "Help", icon: Bug, closeBefore: true, action: () => dispatch("waylode:diagnostics") },
    { id: "walkthrough", label: "Open Guided Walkthrough", description: "Replay the interactive walkthrough", keywords: "tour onboarding guide tutorial walkthrough replay", category: "Help", icon: Compass, closeBefore: true, action: () => dispatch("waylode:open-walkthrough") },
    { id: "settings", label: "Open Settings", category: "Settings", icon: Settings, shortcut: "⌘,", closeBefore: true, action: () => dispatch("waylode:open-settings") },
    { id: "updates_check", label: "Check for Waylode updates", description: "Compare the installed build against published Waylode releases", keywords: "update upgrade version release check beta", category: "Settings", icon: RefreshCw, closeBefore: true, action: () => checkUpdatesFromMenu() },
    { id: "updates_settings", label: "Open Updates settings", description: "Configure automatic update checks, beta channel, and install guidance", keywords: "update upgrade version release channel beta settings", category: "Settings", icon: Download, closeBefore: true, action: () => { window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "updates" } })); } },
    { id: "permissions", label: "Open Privacy & Permissions", description: "Inspect system privacy access, signing identity, and trusted repositories", keywords: "privacy permissions macos signing translocation trusted repositories settings", category: "Settings", icon: Lock, closeBefore: true, action: () => { window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "permissions" } })); } },
    { id: "mcp_setup", label: "Connect an agent (MCP 2.0 / Agent Plugins)", category: "Settings", icon: Plug, closeBefore: true, action: () => dispatch("waylode:open-settings") },
    { id: "optional_tools_setup", label: "Set up optional tools (code map and Manvi)", category: "Settings", icon: Wrench, closeBefore: true, action: () => openSetupWizard("devmap", "explain") },
  ]);
}

export function helpCommands(changeMode: (mode: PaletteMode) => void): PaletteItem[] {
  return [
    ...PALETTE_MODES.filter(entry => entry.mode !== "help").map(entry => ({ id: `help_${entry.mode}`, label: `Type ${entry.prefix} to search ${entry.label.toLowerCase()}`, description: entry.hint, category: "Search modes", icon: Search, keepOpen: true, action: () => changeMode(entry.mode) })),
    { id: "help_shortcuts", label: "View all keyboard shortcuts", category: "Help", icon: Keyboard, closeBefore: true, action: () => dispatch("waylode:shortcuts") },
    { id: "help_map_docs", label: "Open Map for docs search, doc graph, and cross-repository link candidates", category: "Help", icon: FileCode, disabledReason: featureReasonForItem("code:map", disabledFeatures()) ?? repoUnavailable(get(repoStore)), action: () => repoStore.setActiveTab("code", "map") },
  ];
}
