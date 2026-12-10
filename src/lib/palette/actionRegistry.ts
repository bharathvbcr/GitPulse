import { Layers, Sparkles } from "@lucide/svelte";
import { get } from "svelte/store";
import type { PaletteItem } from "./model";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { focusModeStore } from "../stores/focusModeStore";
import { themeStore } from "../stores/themeStore";
import type { Density } from "../ui/appearance/density";
import { isViewTab, type ViewTab } from "../repos/persist";
import { featureReason, sectionOff, viewDisabled } from "../features/clamp";

const DENSITY_CYCLE: readonly Density[] = ["compact", "comfortable", "spacious"];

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
  | "layout.sidebarSide"
  | "layout.dockPosition"
  | "layout.density"
  | "layout.panelMode.sidebar"
  | "layout.panelMode.dock"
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
  "layout.sidebarSide": {
    id: "layout.sidebarSide",
    label: "Toggle Sidebar Side",
    run: () => {
      const side = get(interfaceStore).sidebarSide;
      interfaceStore.setSidebarSide(side === "left" ? "right" : "left");
    },
  },
  "layout.dockPosition": {
    id: "layout.dockPosition",
    label: "Toggle Terminal Dock Position",
    run: () => {
      const pos = get(interfaceStore).terminalDockPosition;
      interfaceStore.setTerminalDockPosition(pos === "bottom" ? "right" : "bottom");
    },
  },
  "layout.density": {
    id: "layout.density",
    label: "Cycle Interface Density",
    run: () => {
      const current = get(interfaceStore).density;
      const next = DENSITY_CYCLE[(DENSITY_CYCLE.indexOf(current) + 1) % DENSITY_CYCLE.length];
      interfaceStore.setDensity(next);
    },
  },
  "layout.panelMode.sidebar": {
    id: "layout.panelMode.sidebar",
    label: "Toggle Sidebar Panel Mode",
    run: () => interfaceStore.togglePanelMode("sidebar"),
  },
  "layout.panelMode.dock": {
    id: "layout.panelMode.dock",
    label: "Toggle Terminal Dock Panel Mode",
    run: () => interfaceStore.togglePanelMode("dock"),
  },
  "theme.toggle": { id: "theme.toggle", label: "Toggle Dark / Light Appearance", run: () => themeStore.toggle() },
  "settings.open": { id: "settings.open", label: "Open Settings", run: () => dispatchWindowEvent("waylode:open-settings") },
  "shortcuts.open": { id: "shortcuts.open", label: "Open Keyboard Shortcuts", run: () => dispatchWindowEvent("waylode:shortcuts") },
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
  const seen = new Set<string>();
  const items: PaletteItem[] = [];
  for (const cmd of commands) {
    if (!isRegisteredActionId(cmd.actionId)) continue;
    const id = `mod:${cmd.id}`;
    if (seen.has(id)) continue;
    seen.add(id);
    const spec = ACTION_REGISTRY[cmd.actionId];
    const disabledReason = spec.feature ? featureReason(spec.feature, disabledFeatures) : undefined;
    items.push({
      id,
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
