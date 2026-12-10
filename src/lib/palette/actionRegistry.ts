import { get } from "svelte/store";
import { Layers, Sparkles } from "@lucide/svelte";
import type { PaletteItem } from "./model";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";
import { focusModeStore } from "../stores/focusModeStore";
import { isViewTab, type ViewTab } from "../repos/persist";
import { featureReason, sectionOff, viewDisabled } from "../features/clamp";

export type RegisteredActionId =
  | "view.work"
  | "view.code"
  | "view.history"
  | "view.insights"
  | "view.mavi"
  | "surface.repository"
  | "surface.fleet"
  | "surface.agents"
  | "surface.tasks"
  | "dock.toggle"
  | "zen.toggle"
  | "focus.toggle"
  | "preset.full-agentic"
  | "preset.pure-git"
  | "preset.minimal"
  | "profile.unpin"
  | "layout.sidebar.side"
  | "layout.sidebar.mode"
  | "layout.dock.position"
  | "layout.dock.mode"
  | "layout.density.cycle"
  | "layout.diff.toggle"
  | "theme.toggle"
  | "settings.open"
  | "shortcuts.open"
  | "zoom.in"
  | "zoom.out"
  | "zoom.reset"
  | "repo.refresh";

export interface RegisteredActionSpec {
  readonly id: RegisteredActionId;
  readonly label: string;
  /** The feature id (spec 005) that must not be off for this action to run. */
  readonly feature?: string;
  run(): void;
}

function dispatchWindowEvent(name: string) {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(name));
  }
}

const DENSITY_CYCLE = ["compact", "comfortable", "spacious"] as const;

export const ACTION_REGISTRY: Readonly<Record<RegisteredActionId, RegisteredActionSpec>> = {
  "view.work": { id: "view.work", label: "Open Work", feature: "view:work", run: () => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab("work"); } },
  "view.code": { id: "view.code", label: "Open Code", feature: "view:code", run: () => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab("code"); } },
  "view.history": { id: "view.history", label: "Open History", feature: "view:history", run: () => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab("history"); } },
  "view.insights": { id: "view.insights", label: "Open Insights", feature: "view:insights", run: () => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab("insights"); } },
  "view.mavi": { id: "view.mavi", label: "Open Mavi", feature: "view:mavi", run: () => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab("mavi"); } },
  "surface.repository": { id: "surface.repository", label: "Show Repository Surface", run: () => interfaceStore.setGlobalSurface("repository") },
  "surface.fleet": { id: "surface.fleet", label: "Open Fleet", feature: "surface:fleet", run: () => interfaceStore.setGlobalSurface("fleet") },
  "surface.agents": { id: "surface.agents", label: "Open Agents", feature: "surface:agents", run: () => interfaceStore.setGlobalSurface("agents") },
  "surface.tasks": { id: "surface.tasks", label: "Open Tasks", feature: "surface:tasks", run: () => interfaceStore.setGlobalSurface("tasks") },
  "dock.toggle": { id: "dock.toggle", label: "Toggle Terminal Dock", feature: "hide:terminal", run: () => repoStore.toggleTerminal() },
  "zen.toggle": { id: "zen.toggle", label: "Toggle Zen Mode", run: () => interfaceStore.toggleZenMode() },
  "focus.toggle": { id: "focus.toggle", label: "Toggle Agent Focus", run: () => { focusModeStore.toggle(); } },
  "preset.full-agentic": { id: "preset.full-agentic", label: "Apply Full Agentic Preset", run: () => { void import("../settings/layoutCoordinator").then(({ layoutCoordinator }) => layoutCoordinator.applyProfileGlobally("full-agentic")); } },
  "preset.pure-git": { id: "preset.pure-git", label: "Apply Pure Git Preset", run: () => { void import("../settings/layoutCoordinator").then(({ layoutCoordinator }) => layoutCoordinator.applyProfileGlobally("pure-git")); } },
  "preset.minimal": { id: "preset.minimal", label: "Apply Minimal Preset", run: () => { void import("../settings/layoutCoordinator").then(({ layoutCoordinator }) => layoutCoordinator.applyProfileGlobally("minimal")); } },
  "profile.unpin": { id: "profile.unpin", label: "Unpin Repository Layout Profile", run: () => { void import("../settings/layoutCoordinator").then(({ layoutCoordinator }) => layoutCoordinator.pinProfileToActiveRepo(null)); } },
  "layout.sidebar.side": {
    id: "layout.sidebar.side",
    label: "Toggle Sidebar Side (Left / Right)",
    run: () => interfaceStore.setSidebarSide(get(interfaceStore).sidebarSide === "left" ? "right" : "left"),
  },
  "layout.sidebar.mode": {
    id: "layout.sidebar.mode",
    label: "Toggle Sidebar Mode (Docked / Overlay)",
    run: () => interfaceStore.togglePanelMode("sidebar"),
  },
  "layout.dock.position": {
    id: "layout.dock.position",
    label: "Toggle Terminal Dock Position (Bottom / Right)",
    run: () => interfaceStore.setTerminalDockPosition(get(interfaceStore).terminalDockPosition === "bottom" ? "right" : "bottom"),
  },
  "layout.dock.mode": {
    id: "layout.dock.mode",
    label: "Toggle Terminal Dock Mode (Docked / Overlay)",
    run: () => interfaceStore.togglePanelMode("dock"),
  },
  "layout.density.cycle": {
    id: "layout.density.cycle",
    label: "Cycle Interface Density",
    run: () => {
      const current = get(interfaceStore).density;
      const next = DENSITY_CYCLE[(DENSITY_CYCLE.indexOf(current) + 1) % DENSITY_CYCLE.length];
      interfaceStore.setDensity(next);
    },
  },
  "layout.diff.toggle": {
    id: "layout.diff.toggle",
    label: "Toggle Diff Layout (Unified / Split)",
    run: () => interfaceStore.setDiffLayout(get(interfaceStore).diffLayout === "split" ? "unified" : "split"),
  },
  "theme.toggle": { id: "theme.toggle", label: "Toggle Dark / Light Appearance", run: () => themeStore.toggle() },
  "settings.open": { id: "settings.open", label: "Open Settings", run: () => dispatchWindowEvent("gitpulse:settings") },
  "shortcuts.open": { id: "shortcuts.open", label: "Open Keyboard Shortcuts", run: () => dispatchWindowEvent("gitpulse:shortcuts") },
  "zoom.in": { id: "zoom.in", label: "Zoom In", run: () => interfaceStore.zoomIn() },
  "zoom.out": { id: "zoom.out", label: "Zoom Out", run: () => interfaceStore.zoomOut() },
  "zoom.reset": { id: "zoom.reset", label: "Reset Zoom", run: () => interfaceStore.resetZoom() },
  "repo.refresh": { id: "repo.refresh", label: "Refresh Repository", run: () => void repoStore.refresh() },
};

export function isRegisteredActionId(value: unknown): value is RegisteredActionId {
  return typeof value === "string" && Object.hasOwn(ACTION_REGISTRY, value);
}

export function registeredActionIds(): RegisteredActionId[] {
  return Object.keys(ACTION_REGISTRY) as RegisteredActionId[];
}

export function runRegisteredAction(
  actionId: string,
  disabledFeatures: readonly string[] = [],
): boolean {
  if (!isRegisteredActionId(actionId)) return false;
  const spec = ACTION_REGISTRY[actionId];
  if (spec.feature && featureReason(spec.feature, disabledFeatures) !== undefined) return false;
  spec.run();
  return true;
}

export function openViewSectionDestination(
  view: string,
  section?: string | null,
  disabledFeatures: readonly string[] = [],
): boolean {
  if (!isViewTab(view)) return false;
  if (viewDisabled(view, disabledFeatures)) return false;
  if (section && sectionOff(view, section, disabledFeatures)) return false;
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab(view as ViewTab, section ?? undefined);
  return true;
}

export interface ModPaletteCommandInput {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly actionId: string;
  readonly modName: string;
  readonly shortcut?: string;
}

/**
 * Converts validated declarative mod palette entries into safe PaletteItems
 * bound strictly to pre-registered action ids (no arbitrary JS strings).
 */
export function buildModPaletteItems(
  commands: readonly ModPaletteCommandInput[],
  disabledFeatures: readonly string[],
): PaletteItem[] {
  const items: PaletteItem[] = [];
  for (const cmd of commands) {
    if (!isRegisteredActionId(cmd.actionId)) continue;
    const spec = ACTION_REGISTRY[cmd.actionId];
    const disabledReason = spec.feature ? featureReason(spec.feature, disabledFeatures) : undefined;
    items.push({
      id: `mod:${cmd.id}`,
      label: cmd.label,
      description: cmd.description ?? `Mod: ${cmd.modName}`,
      category: `Mod · ${cmd.modName}`,
      icon: Sparkles,
      shortcut: cmd.shortcut,
      disabledReason,
      action: () => {
        runRegisteredAction(cmd.actionId, disabledFeatures);
      },
    });
  }
  return items;
}

export const MOD_SLOT_ICON = Layers;
