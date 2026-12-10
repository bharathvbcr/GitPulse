import type { HostOS } from "../platform";
import { platformChord, shortcutTextLabel } from "../ui/platformCopy";
import {
  DEFAULT_TERMINOLOGY_MODE,
  productCopy,
  type TerminologyMode,
} from "../ui/copy/productCopy";
import { TOUR_STEPS, type TourStepId } from "./productTour";

export interface TourChapterMeta {
  readonly id: TourStepId;
  readonly shortLabel: string;
  readonly title: string;
  readonly eyebrow: string;
}

export const TOUR_CHAPTERS: Readonly<Record<TourStepId, TourChapterMeta>> = {
  welcome: {
    id: "welcome",
    shortLabel: "Welcome",
    title: "Your work, in one place",
    eyebrow: "Welcome to Waylode",
  },
  repository: {
    id: "repository",
    shortLabel: "Repo",
    title: "Start with a repository",
    eyebrow: "Step 2 · Repositories",
  },
  views: {
    id: "views",
    shortLabel: "Views",
    title: "Find your way around",
    eyebrow: "Step 3 · Views & Lenses",
  },
  workspace: {
    id: "workspace",
    shortLabel: "Workspace",
    title: "Fleet, Agents, and the Dock",
    eyebrow: "Step 4 · Workspace Surfaces",
  },
  tasks: {
    id: "tasks",
    shortLabel: "Tasks",
    title: "Turn an idea into a task",
    eyebrow: "Step 5 · Shared Task Board",
  },
  "agents-setup": {
    id: "agents-setup",
    shortLabel: "Tools",
    title: "Connect agents and tools",
    eyebrow: "Step 6 · Agents & Optional CLIs",
  },
  permissions: {
    id: "permissions",
    shortLabel: "Privacy",
    title: "Access, on your terms",
    eyebrow: "Step 7 · Privacy & Permissions",
  },
  tips: {
    id: "tips",
    shortLabel: "Tips",
    title: "Shortcuts and power tips",
    eyebrow: "Step 8 · Speed & Craft",
  },
  ready: {
    id: "ready",
    shortLabel: "Ready",
    title: "Ready when you are",
    eyebrow: "Setup Complete",
  },
};

export function getTourChapters(): readonly TourChapterMeta[] {
  return TOUR_STEPS.map((id) => TOUR_CHAPTERS[id]);
}

export interface WelcomePillar {
  readonly id: string;
  readonly title: string;
  readonly detail: string;
}

export function welcomePillars(
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): readonly WelcomePillar[] {
  const copy = productCopy(mode);
  return [
    {
      id: "git-views",
      title: "Git + 5 Views",
      detail: copy.onboarding.welcomeGitViewsDetail,
    },
    {
      id: "agents-worktrees",
      title: "Parallel Agents + Worktrees",
      detail: "Live sessions, collision radar, peer inbox, and isolated checkouts.",
    },
    {
      id: "task-board",
      title: "Shared Task Board",
      detail: "5-column Kanban with quick-add syntax and one-click agent handoff.",
    },
    {
      id: "local-privacy",
      title: "Local-First Privacy",
      detail: copy.onboarding.welcomeLocalPrivacyDetail,
    },
  ];
}

export const WELCOME_PILLARS: readonly WelcomePillar[] = welcomePillars();

export interface WorkspaceSurfaceCard {
  readonly id: "fleet" | "agents" | "dock";
  readonly name: string;
  readonly shortcut: string;
  readonly summary: string;
}

export function workspaceSurfaces(
  os: HostOS,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): readonly WorkspaceSurfaceCard[] {
  const copy = productCopy(mode);
  return [
    {
      id: "fleet",
      name: "Fleet",
      shortcut: shortcutTextLabel("⌘⇧F", os),
      summary: "Multi-repository command center for dirty trees, sync counts, worktrees, and health.",
    },
    {
      id: "agents",
      name: "Agents",
      shortcut: shortcutTextLabel("⌘⇧A", os),
      summary: "Live session tree, overlapping-edit collision radar, peer inbox, and APFS worktrees.",
    },
    {
      id: "dock",
      name: "Terminal Dock",
      shortcut: shortcutTextLabel("⌃`", os),
      summary: copy.onboarding.dockSummary,
    },
  ];
}

export const TASKS_BOARD_COLUMNS = ["Backlog", "Ready", "In Progress", "Review", "Done"] as const;
export const TASKS_QUICK_ADD_SAMPLE = "Fix parser #bug :: Add edge-case tests";

export interface OptionalToolHighlight {
  readonly id: string;
  readonly name: string;
  readonly badge: string;
  readonly summary: string;
}

export function agentToolHighlights(
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): readonly OptionalToolHighlight[] {
  const copy = productCopy(mode);
  return [
    {
      id: "mcp",
      name: "Connect your agent",
      badge: "Bundled · No Rust needed",
      summary: "Links bundled waylode-mcp (86 tools) and waylode-hook for Claude Code, Codex, and Cursor.",
    },
    {
      id: "devmap",
      name: copy.onboarding.analysisToolName,
      badge: "Optional CLI",
      summary: copy.onboarding.analysisToolSummary,
    },
    {
      id: "manvi",
      name: copy.onboarding.policyToolName,
      badge: "Optional CLI",
      summary: "Local command policy gate, build leases, and optional local AI model routing.",
    },
    {
      id: "gh",
      name: "GitHub CLI (gh)",
      badge: "Optional CLI",
      summary: "Powers pull requests, issues, Actions runs, and releases inside Work → Remote.",
    },
  ];
}

export const AGENT_TOOL_HIGHLIGHTS: readonly OptionalToolHighlight[] = agentToolHighlights();

export interface PrivacyLayerCard {
  readonly id: string;
  readonly title: string;
  readonly summary: string;
}

export function privacyLayers(os: HostOS): readonly PrivacyLayerCard[] {
  const osLayerSummary =
    os === "macos"
      ? "Files & Folders asked on-demand (Desktop, Documents, Downloads), Notifications, plus optional Full Disk Access."
      : os === "windows"
        ? "Standard account folder read/write permissions and Windows Security exclusions when needed."
        : os === "linux"
          ? "Standard user filesystem ownership and permissions for your repository folders."
          : "Operating-system folder permissions enforced by your host environment.";

  return [
    {
      id: "os-layer",
      title: os === "macos" ? "1. macOS Privacy & Security" : "1. OS Folder Permissions",
      summary: osLayerSummary,
    },
    {
      id: "repo-trust",
      title: "2. Waylode Repository Trust",
      summary: "Waylode asks (Trust and Open) before anything in a repository can run its own code; a repository whose Git setup runs nothing opens for reading without a prompt. Separate from OS folder access.",
    },
    {
      id: "never-requested",
      title: "3. Never Requested",
      summary: "No Camera, Microphone, Screen Recording, Accessibility/Keylogging, or remote Telemetry.",
    },
  ];
}

export interface PowerTipItem {
  readonly id: string;
  readonly title: string;
  readonly keys: string;
  readonly detail: string;
}

export function powerTips(
  os: HostOS,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): readonly PowerTipItem[] {
  const copy = productCopy(mode);
  return [
    {
      id: "palette",
      title: "Command Palette (8 modes)",
      keys: shortcutTextLabel("⌘K", os),
      detail: "Switch prefixes: > commands, / files, % repositories, # commits, @ branches, : symbols, :: workspace, ? help.",
    },
    {
      id: "nav-chords",
      title: "Tabs, Views & Lenses",
      keys: `${shortcutTextLabel("⌘1–9", os)} · ${platformChord("⌥⌘1–4", "Ctrl+Shift+1–4", os)} · ${shortcutTextLabel("⌥1–4", os)}`,
      detail: "Jump repository tabs, switch views, or switch active-view sections without leaving the keyboard.",
    },
    {
      id: "undo",
      title: `Undo Snapshots & ${copy.names.reflog}`,
      keys: "History → Graph",
      detail:
        mode === "technical"
          ? "Pre-operation undo snapshots and HEAD-moves reflog recovery protect branch and rebase moves."
          : "Pre-operation undo snapshots and branch movement recovery protect branch and rebase moves.",
    },
    {
      id: "appearance",
      title: "Host-Load Dot & 21 Themes",
      keys: "Status Bar · Settings",
      detail: "Live host-load governor dot beside 21 themes, 11 wallpapers, and custom image backdrops.",
    },
  ];
}

export const READY_REPLAY_PATH =
  "Help → Guided Walkthrough… or Settings → Appearance → Guided walkthrough";
