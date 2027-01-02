// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import Bot from "@lucide/svelte/icons/bot";
import Bug from "@lucide/svelte/icons/bug";
import Compass from "@lucide/svelte/icons/compass";
import MessagesSquare from "@lucide/svelte/icons/messages-square";
import ClipboardCopy from "@lucide/svelte/icons/clipboard-copy";
import CircleUserRound from "@lucide/svelte/icons/circle-user-round";
import Download from "@lucide/svelte/icons/download";
import FileCode from "@lucide/svelte/icons/file-code";
import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
import FolderOpen from "@lucide/svelte/icons/folder-open";
import GitBranch from "@lucide/svelte/icons/git-branch";
import GitCommit from "@lucide/svelte/icons/git-commit";
import Keyboard from "@lucide/svelte/icons/keyboard";
import Layers from "@lucide/svelte/icons/layers";
import LayoutGrid from "@lucide/svelte/icons/layout-grid";
import Lock from "@lucide/svelte/icons/lock";
import Moon from "@lucide/svelte/icons/moon";
import Percent from "@lucide/svelte/icons/percent";
import Plug from "@lucide/svelte/icons/plug";
import Plus from "@lucide/svelte/icons/plus";
import RefreshCw from "@lucide/svelte/icons/refresh-cw";
import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
import RotateCw from "@lucide/svelte/icons/rotate-cw";
import Search from "@lucide/svelte/icons/search";
import Settings from "@lucide/svelte/icons/settings";
import SquareArrowOutUpRight from "@lucide/svelte/icons/square-arrow-out-up-right";
import Terminal from "@lucide/svelte/icons/terminal";
import Trash2 from "@lucide/svelte/icons/trash-2";
import Upload from "@lucide/svelte/icons/upload";
import Wrench from "@lucide/svelte/icons/wrench";
import X from "@lucide/svelte/icons/x";
import { repoStore, type MutationTarget, type RepoState } from "../stores/repoStore";
import { themeStore } from "../stores/themeStore";
import { interfaceStore } from "../stores/interfaceStore";
import { keymapStore } from "../stores/keymapStore";
import { askText } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import { confirmForcePush, planForcePush } from "../branches/forcePush";
import { promptQuickCommit } from "../commit/quickCommit";
import { VIEW_REGISTRY, describeDestination } from "../views/viewRegistry";
import { featureReasonForItem } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import { openSuspectsFor } from "../codeintel/openSuspects";
import { setEditorLens, showExplorerRail } from "../files/explorerLens";
import { MARGIN_SIDES, marginPref } from "../files/margin/marginPref";
import { hasUnstagedChanges } from "../files/fileStatus";
import { filterStore } from "../stores/filterStore";
import { graphStore } from "../stores/graphStore";
import { headTip } from "../stores/headTip";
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
import { policyActivityVisible } from "../harness/policyActivityVisible";
import { maviStore } from "../mavi/store.svelte";
import { composeMaviThread, showMaviThread } from "../mavi/navigate";
import { STATUS_LABEL, STATUS_PRIORITY, targetLabel } from "../mavi/threads";
import { harnessStore } from "../stores/harnessStore";
import { activeSelection } from "../terminal/activeSelection";
import { trayFor, trayProblem, trayText } from "../terminal/contextTray";
import { sendToAgentFromPage } from "../terminal/sendFromPage";
import { copyText } from "../desktop/clipboard";
import { openInPreferredEditor } from "../desktop/openInEditor";
import { checkUpdatesFromMenu } from "../desktop/menuCommands";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";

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
  "work:overview": "overview worktrees glance summary",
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
      keywords: "file open external editor ide vscode vs code antigravity cursor zed line goto launch", category: "Workspace", icon: SquareArrowOutUpRight,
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

/** Copies `text`, and says so: nothing else on screen shows that a copy worked. */
export async function copyFromPalette(text: string, what: string): Promise<{ ok: boolean; error?: string }> {
  if (!(await copyText(text))) return { ok: false, error: `The ${what} couldn't be copied. The clipboard refused it.` };
  toastStore.success(`Copied ${what}: ${text.length > 80 ? `${text.slice(0, 79)}…` : text}`);
  return { ok: true };
}

/** The graph's query splits on spaces and has no quoting, so a path with one has none. */
function graphPathQuery(path: string): string | null {
  return !path || /\s/.test(path) ? null : `path:${path}`;
}
const GRAPH_PATH_REASON = "The graph can't be filtered by a path with spaces. Use History in Explorer's path bar.";

/** One-step commands for the repository, branch and file in front. */
function quickCommands(state: RepoState, unavailable: string | undefined, worktree: string | undefined, checkOrigin: () => void): PaletteItem[] {
  const file = state.selectedFilePath;
  const noFile = file ? undefined : "Open a file in Explorer first.";
  const line = file ? lineInEditor(file) : undefined;
  const head = headTip(state, get(graphStore));
  const copy = (id: string, label: string, keywords: string, text: string | null | undefined, what: string, missing: string): PaletteItem => ({
    id, label, description: text || undefined, keywords: `clipboard yank ${keywords}`, category: "Copy", icon: ClipboardCopy,
    disabledReason: unavailable ?? (text ? undefined : missing),
    action: () => copyFromPalette(text ?? "", what),
  });
  const fallback = state.defaultBranch;
  const history = file ? graphPathQuery(file) : null;
  // A partly staged file still has something to stage.
  const unstaged = state.statuses.some(hasUnstagedChanges);
  const local = state.branches.some((branch) => !branch.is_remote && branch.name === fallback);
  return [
    copy("copy_branch", "Copy branch name", "current git", state.currentBranch, "branch name", "HEAD is not on a branch."),
    copy("copy_head", "Copy HEAD commit hash", "sha revision current", head, "commit hash", "HEAD has no commit yet."),
    copy("copy_file_path", "Copy path of open file", "relative filename", file, "path", noFile ?? ""),
    copy("copy_file_line", "Copy path and line of open file", "relative reference location selection", file && line ? `${file}:${line}` : null, "path", noFile ?? "Select a line in the open file first."),
    copy("copy_repo_path", "Copy repository path", "folder directory absolute", state.currentPath, "path", "Open a repository first."),
    {
      id: "checkout_default", label: `Check out ${fallback ?? "default branch"}`, description: "Go back to the default branch", keywords: "checkout switch default main master trunk", category: "Git actions", icon: GitBranch,
      disabledReason: worktree ?? (!fallback || !local ? "The default branch has no local copy to check out." : state.currentBranch === fallback ? `Already on ${fallback}.` : undefined),
      action: () => { checkOrigin(); return repoStore.checkoutBranch(fallback ?? ""); },
    },
    {
      id: "stage_all", label: "Stage all changes", keywords: "add index", category: "Git actions", icon: Plus,
      disabledReason: worktree ?? (unstaged ? undefined : "Nothing left to stage."),
      action: () => { checkOrigin(); return repoStore.stageAll(); },
    },
    {
      id: "unstage_all", label: "Unstage all changes", keywords: "reset index", category: "Git actions", icon: Layers,
      disabledReason: worktree ?? (state.stagedCount > 0 ? undefined : "Nothing is staged."),
      action: () => { checkOrigin(); return repoStore.unstageAll(); },
    },
    {
      id: "history:file", label: "Show history of open file", description: file ? `Commits that changed ${file}, in the graph` : undefined, keywords: "log commits changed file", category: "Views", icon: icons.history,
      disabledReason: unavailable ?? noFile ?? (history ? undefined : GRAPH_PATH_REASON),
      action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("history", "graph");
        repoStore.setHistoryList("commits");
        filterStore.setSearch(history ?? "");
      },
    },
  ];
}

export function buildCommands(state: RepoState, changeMode: (mode: PaletteMode) => void, host: PaletteHostActions = {}): PaletteItem[] {
  const unavailable = repoUnavailable(state);
  const worktree = worktreeUnavailable(state);
  const active = state.openTabs.find(tab => tab.isActive);
  // The repository this palette was built for. Every command that mutates it
  // passes this to the store, which runs there or refuses; a command that does
  // not go through the store (the terminal launch) checks it with `checkOrigin`.
  const target: MutationTarget | null = state.activeTabId && state.currentPath ? { tabId: state.activeTabId, path: state.currentPath } : null;
  // After an undo the latest snapshot is the one that redoes it.
  const undoOp = state.latestOp?.is_redo ? null : state.latestOp;
  const currentInfo = state.branches.find((branch) => branch.is_current && !branch.is_remote);
  const forcePush = planForcePush(currentInfo);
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
  const os = get(hostPlatform).os;
  const shortcutFor = (actionId: string) => keymapStore.formattedChordForAction(actionId, os) ?? undefined;
  const views: PaletteItem[] = Object.values(VIEW_REGISTRY).flatMap(view => [
    { id: view.id, label: view.paletteCommand ?? `Open ${view.label}`, description: view.summary, category: "Views", icon: icons[view.id], shortcut: shortcutFor(`view.${view.id}`), disabledReason: unavailable, action: () => {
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
    }] : []),
    // Resolve and Policy were sections of Work, and the palette was one of
    // their doors. Their content moved to the surfaces that own its subject,
    // so the registry derives no command for them; these keep a reader who
    // types "resolve", "conflicts", "policy" or "cleanup" landing on the card
    // that answers it rather than on nothing.
    ...(view.id === "work" ? [
      {
        id: "work:conflicts", label: "Resolve conflicts — open the conflict editor or finish a parked merge",
        description: "Work → Dashboard · Open the conflict editor, review saved drafts, or finish a parked merge, rebase or cherry-pick.",
        keywords: "Work Dashboard Overview Resolve conflicts editor drafts merge rebase cherry-pick parked continue abort markers", category: "Views", icon: icons.work,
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
    // The slim form of the same answers, in the editor itself. Its other door
    // is the Margin menu in the editor's status bar.
    ...MARGIN_SIDES.map(({ id, label }): PaletteItem => ({
      id: `code:margin:${id}`, label: `Beside the code: ${label.toLowerCase()}`, description: "Code → Explorer · What stands on the left of the open file: its changed lines, who last changed each line, or nothing.", keywords: "Code Explorer margin gutter strip minimal at a glance blame authorship age diff changes line", category: "Views", icon: icons.code, disabledReason: unavailable, action: () => {
        interfaceStore.setGlobalSurface("repository");
        repoStore.setActiveTab("code", "explorer");
        setEditorLens("edit");
        marginPref.change({ side: id });
      },
    })),
  ];
  return withFeatureReasons([
    { id: "open_repo", label: "Open repository…", description: "Choose a local Git repository", category: "Repositories", icon: FolderOpen, shortcut: "⌘T", closeBefore: true, action: () => repoStore.pickAndOpenRepo() },
    { id: "open_folder", label: "Open folder…", description: "Browse any folder, in a Git repository or not", keywords: "plain directory files notes", category: "Repositories", icon: FolderOpen, closeBefore: true, action: () => void import("../files/openDropped").then(({ pickAndOpenFolder }) => pickAndOpenFolder()).catch((error) => toastStore.error(formatError(error))) },
    { id: "clone_repo", label: "Clone repository…", description: "Clone a remote repository to a local folder", category: "Repositories", icon: Download, closeBefore: true, disabledReason: host.onClone ? undefined : "Cloning is unavailable in this window.", action: () => host.onClone?.() },
    { id: "tasks", label: "Open Tasks — global and workspace Kanban boards", category: "Workspace", icon: LayoutGrid, action: () => interfaceStore.setGlobalSurface("tasks") },
    { id: "fleet", label: "Open Fleet — every repository at a glance", category: "Workspace", icon: LayoutGrid, shortcut: shortcutFor("fleet.open"), action: () => interfaceStore.setFleetOpen(true) },
    { id: "agents", label: "Open Agents — sessions, worktrees, and what needs you", category: "Workspace", icon: Bot, shortcut: shortcutFor("agents.open"), action: () => interfaceStore.setAgentsOpen(true) },
    { id: "terminal-dock", label: "Toggle dock — shell, agents and files under this repository", keywords: "terminal shell console files agents", category: "Workspace", icon: Terminal, shortcut: shortcutFor("terminal.dock"), disabledReason: unavailable, action: () => repoStore.toggleTerminal() },
    { id: "mavi:new", label: "New Manvi thread — ask an agent in a conversation", category: "Manvi", icon: MessagesSquare, keywords: "agent chat claude conversation", disabledReason: unavailable, action: () => composeMaviThread() },
    {
      id: "mavi:ask-file",
      label: "Ask about the open file in Manvi",
      description: state.selectedFilePath ?? undefined,
      category: "Manvi",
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
        label: `Open Manvi thread: ${record.title}`,
        description: targetLabel(record.target),
        category: "Manvi",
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
    ...quickCommands(state, unavailable, worktree, checkOrigin),
    { id: "refresh", label: "Refresh repository status", category: "Repository", icon: RefreshCw, shortcut: "⌘R", disabledReason: unavailable, action: () => repoStore.refresh() },
    { id: "quick_commit", label: "Quick commit…", description: "Stage all changes and commit with a message", category: "Git actions", icon: GitCommit, shortcut: shortcutFor("git.quick_commit"), closeBefore: true, disabledReason: worktree ?? (state.statuses.length ? undefined : "Nothing to commit."), action: () => promptQuickCommit() },
    {
      id: "undo_op",
      label: undoOp ? `Undo ${undoOp.label}` : "Undo last Git operation",
      description: undoOp ? `Restore refs and working tree before ${undoOp.label}` : "Undo the most recent recorded Git operation",
      keywords: "undo revert rollback snapshot operation history",
      category: "Git actions",
      icon: RotateCcw,
      shortcut: shortcutFor("git.undo_op"),
      disabledReason: worktree ?? (undoOp ? undefined : "No recorded Git operation to undo."),
      action: () => repoStore.undoLastOp(target),
    },
    {
      id: "redo_op",
      label: state.latestOp?.is_redo ? `Redo ${state.latestOp.label}` : "Redo last Git operation",
      description: state.latestOp?.is_redo ? `Re-apply ${state.latestOp.label}` : "Redo the most recently undone Git operation",
      keywords: "redo replay restore snapshot operation",
      category: "Git actions",
      icon: RotateCw,
      shortcut: shortcutFor("git.redo_op"),
      disabledReason: worktree ?? (state.latestOp?.is_redo ? undefined : "Nothing to redo."),
      action: () => repoStore.redoLastOp(target),
    },
    { id: "new_branch", label: "Create branch…", category: "Git actions", icon: Plus, shortcut: shortcutFor("git.create_branch"), closeBefore: true, disabledReason: worktree, action: async () => {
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
    { id: "fetch", label: "Fetch all remotes", category: "Git actions", icon: Download, shortcut: shortcutFor("git.fetch"), disabledReason: unavailable, action: () => repoStore.fetch(undefined, target) },
    { id: "pull", label: "Pull", description: "git pull: merge or rebase, as this repository's settings say", category: "Git actions", icon: Download, shortcut: shortcutFor("git.pull"), disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, undefined, target) },
    { id: "pull-ff-only", label: "Pull (fast-forward only)", description: "git pull --ff-only: move the branch forward, or stop if it has diverged from its upstream", category: "Git actions", icon: Download, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, undefined, target, { ffOnly: true }) },
    { id: "pull-autostash", label: "Pull (autostash)", description: "git pull --autostash: set uncommitted changes aside, pull, then put them back", category: "Git actions", icon: Download, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, undefined, target, { autostash: true }) },
    { id: "pull-rebase", label: "Pull (rebase local commits)", description: "git pull --rebase: replay your unpushed commits on top of the upstream instead of merging", category: "Git actions", icon: Download, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.pull(undefined, undefined, true, target) },
    { id: "push", label: "Push current branch", category: "Git actions", icon: Upload, shortcut: shortcutFor("git.push"), disabledReason: unavailable ?? (!state.currentBranch ? "Check out a branch first." : undefined), action: () => repoStore.push(undefined, undefined, false, target) },
    { id: "push-force", label: "Force push current branch…", description: "git push --force-with-lease: replace the published branch after an amend, rebase or restack", category: "Git actions", icon: Upload, closeBefore: true, disabledReason: unavailable ?? (!state.currentBranch ? "Check out a branch first." : forcePush.ok ? undefined : forcePush.reason), action: async () => {
      const outcome = await confirmForcePush(currentInfo, target);
      if (!outcome) return { ok: false };
      // The palette closed for the question, so it can't show why nothing was pushed.
      reportFailure(outcome, "Couldn't force push the branch");
      return outcome;
    } },
    { id: "rebase", label: "Interactive rebase…", description: "Open the rebase planner to review commits before applying changes", category: "Git actions", icon: GitBranch, closeBefore: true, disabledReason: worktree ?? (!state.currentBranch ? "Check out a branch first." : !host.onRebase ? "The rebase planner is unavailable in this window." : undefined), action: () => host.onRebase?.() },
    { id: "clean_branches", label: "Clean stale / dead branches…", description: "Identify and safely prune merged and stale branches with deadbranch", category: "Git actions", icon: Trash2, closeBefore: true, disabledReason: unavailable, action: () => dispatch("gitpulse:branch-cleanup") },
    { id: "stash", label: "Stash working tree", category: "Git actions", icon: Layers, shortcut: shortcutFor("git.stash_save"), disabledReason: worktree ?? (state.statuses.length ? undefined : "The working tree is clean."), action: () => repoStore.stashSave(undefined, undefined, target) },
    { id: "stash_pop", label: "Pop stash", description: state.stashEntries[0]?.subject ?? "Apply and remove the latest stash", category: "Git actions", icon: Layers, shortcut: shortcutFor("git.stash_pop"), disabledReason: worktree ?? (state.stashFailed ? "Stash status is unavailable. Refresh first." : !state.stashEntries.length ? "No stash entries in this repository." : undefined), action: () => repoStore.stashPop(target) },
    ...views,
    ...explorerToggles,
    ...PALETTE_MODES.filter(entry => entry.mode !== "commands").map(entry => ({ id: `search:${entry.mode}`, label: `Search ${entry.label.toLowerCase()}`, description: entry.hint, category: "Search", icon: Search, shortcut: entry.mode === "branches" ? shortcutFor("git.checkout_branch") : undefined, keepOpen: true, action: () => changeMode(entry.mode) })),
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
    { id: "zoom_in", label: "Zoom in", keywords: "zoom in", category: "Appearance", icon: Plus, shortcut: shortcutFor("zoom.in"), action: () => interfaceStore.zoomIn() },
    { id: "zoom_out", label: "Zoom out", keywords: "zoom out", category: "Appearance", icon: Search, shortcut: shortcutFor("zoom.out"), action: () => interfaceStore.zoomOut() },
    { id: "zoom_reset", label: "Actual size", keywords: "zoom reset", category: "Appearance", icon: RefreshCw, shortcut: shortcutFor("zoom.reset"), action: () => interfaceStore.resetZoom() },
    { id: "shortcuts", label: "Keyboard shortcuts cheat sheet", category: "Help", icon: Keyboard, shortcut: shortcutFor("shortcuts.open"), closeBefore: true, action: () => dispatch("gitpulse:shortcuts") },
    { id: "terminal_flicker", label: "Mark terminal flicker", description: "Stamp this moment and copy the last minute of terminal resizes, renderer swaps and context losses", keywords: "terminal flicker resize repaint renderer webgl glitch", category: "Help", icon: Bug, closeBefore: true, action: () => import("../terminal/resizeLogDiagnostics").then(({ markTerminalFlicker }) => markTerminalFlicker()).then(({ copied }) => { toastStore.add(copied ? { kind: "success", message: "Terminal flicker marked; the last minute of resizes is on the clipboard." } : { kind: "warning", message: "Terminal flicker marked, but the clipboard refused the report. In the desktop app the resize lines are in the app log." }); }).catch((error: unknown) => { toastStore.add({ kind: "error", message: `Terminal flicker was not marked: ${error instanceof Error ? error.message : String(error)}` }); }) },
    { id: "diagnostics", label: "Open diagnostics", category: "Help", icon: Bug, closeBefore: true, action: () => dispatch("gitpulse:diagnostics") },
    { id: "walkthrough", label: "Open Guided Walkthrough", description: "Replay the interactive walkthrough", keywords: "tour onboarding guide tutorial walkthrough replay", category: "Help", icon: Compass, closeBefore: true, action: () => dispatch("waylode:open-walkthrough") },
    { id: "settings", label: "Open Settings", category: "Settings", icon: Settings, shortcut: shortcutFor("settings.open"), closeBefore: true, action: () => dispatch("gitpulse:settings") },
    { id: "updates_check", label: "Check for Waylode updates", description: "Compare the installed build against published Waylode releases", keywords: "update upgrade version release check beta", category: "Settings", icon: RefreshCw, closeBefore: true, action: () => checkUpdatesFromMenu() },
    { id: "updates_settings", label: "Open Updates settings", description: "Configure automatic update checks, beta channel, and install guidance", keywords: "update upgrade version release channel beta settings", category: "Settings", icon: Download, closeBefore: true, action: () => { window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "updates" } })); } },
    { id: "permissions", label: "Open Privacy & Permissions", description: "Inspect system privacy access, signing identity, and trusted repositories", keywords: "privacy permissions macos signing translocation trusted repositories settings", category: "Settings", icon: Lock, closeBefore: true, action: () => { window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "permissions" } })); } },
    { id: "mcp_setup", label: "Connect an agent (MCP 2.0 / Agent Plugins)", category: "Settings", icon: Plug, closeBefore: true, action: () => { window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "agents", setting: "mcp-plugin" } })); } },
    { id: "optional_tools_setup", label: "Set up optional tools (code map and Manvi)", category: "Settings", icon: Wrench, closeBefore: true, action: () => openSetupWizard("devmap", "explain") },
  ]);
}

export function helpCommands(changeMode: (mode: PaletteMode) => void): PaletteItem[] {
  return [
    ...PALETTE_MODES.filter(entry => entry.mode !== "help").map(entry => ({ id: `help_${entry.mode}`, label: entry.prefix ? `Type ${entry.prefix} to search ${entry.label.toLowerCase()}` : "Just type to search everything", description: entry.hint, category: "Search modes", icon: Search, keepOpen: true, action: () => changeMode(entry.mode) })),
    { id: "help_shortcuts", label: "View all keyboard shortcuts", category: "Help", icon: Keyboard, closeBefore: true, action: () => dispatch("gitpulse:shortcuts") },
    { id: "help_map_docs", label: "Open Map for docs search, doc graph, and cross-repository link candidates", category: "Help", icon: FileCode, disabledReason: featureReasonForItem("code:map", disabledFeatures()) ?? repoUnavailable(get(repoStore)), action: () => repoStore.setActiveTab("code", "map") },
  ];
}
