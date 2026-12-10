import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { get } from "svelte/store";
import { VIEW_REGISTRY, sectionsFor } from "./viewRegistry";
import { resolveKeymap, findMigratedOverrideConflicts } from "../keyboard/keymap";
import { buildCommands } from "../palette/catalog";
import { repoStore } from "../stores/repoStore";
import { HEALTH_SECTIONS, HEALTH_SECTION_IDS, HOST_DIAGNOSTIC_SECTIONS, healthSection } from "../health/sections";
import { SECTION_OVERFLOW_MIN_WIDTH } from "../ui/headerSlots";
import { setFleetTab } from "../fleet/fleetSection";
import FleetView from "../components/FleetView.svelte";
import ViewSectionTabs from "../components/ViewSectionTabs.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

describe("Unified navigation, view switcher, and workspace diagnostics", () => {
  it("AC1: removes duplicate Work -> Tasks section and routes all task commands to global TaskBoard", () => {
    expect(sectionsFor("work").map((s) => s.id)).toEqual(["overview", "remote"]);
    expect(VIEW_REGISTRY.work.sections?.some((s) => s.id === "tasks")).toBe(false);
    expect(existsSync(join(here, "../components/RepositoryTasks.svelte"))).toBe(false);

    const state = { ...get(repoStore), currentPath: "/work/demo" };
    const commands = buildCommands(state, () => {});
    const openTasksCmd = commands.find((c) => c.id === "tasks");
    const scopedTasksCmd = commands.find((c) => c.id === "tasks:current-repo");
    expect(openTasksCmd?.label).toMatch(/^Open Tasks\b/);
    expect(openTasksCmd?.shortcut).toBe("⌘⇧T");
    expect(scopedTasksCmd?.label).toBe("Open Tasks for current repository");
    expect(commands.filter((c) => c.id === "tasks" || c.label.startsWith("Open Tasks —"))).toHaveLength(1);

    const taskBoardSource = read("../components/TaskBoard.svelte");
    expect(taskBoardSource).toContain('data-testid="task-board-repo-scope"');
    expect(taskBoardSource).toContain("taskScopeRequest");
  });

  it("AC2: ViewTabBar supports keyboard ArrowDown/Escape and touch flyout discovery", () => {
    const tabBarSource = read("../components/ViewTabBar.svelte");
    expect(tabBarSource).toContain('event.key === "ArrowDown"');
    expect(tabBarSource).toContain('event.key === "Escape"');
    expect(tabBarSource).toContain('lastPointerType === "touch"');
    expect(tabBarSource).toContain("focusViewButton(");
  });

  it("AC3: ViewSectionTabs keeps text labels visible down to 768px and collapses overflow into a labeled More menu", () => {
    expect(SECTION_OVERFLOW_MIN_WIDTH).toBe(768);
    const sectionTabsSource = read("../components/ViewSectionTabs.svelte");
    expect(sectionTabsSource).not.toContain("hidden @min-[1100px]:inline");
    expect(sectionTabsSource).toContain('data-testid="view-section-more"');

    const { body } = render(ViewSectionTabs, {
      props: {
        view: "insights",
        sections: sectionsFor("insights"),
        activeSection: "health",
        groupLabel: "Insights",
        onSelect: () => {},
      },
    });
    for (const section of sectionsFor("insights")) {
      expect(body).toContain(section.label);
    }
  });

  it("AC4: keymap aligns with header order (Work=1..Insights=5) and binds Tasks and Fleet cleanly", () => {
    const mac = Object.fromEntries(resolveKeymap({}, "macos").map((b) => [b.id, b.chord]));
    expect([
      mac["view.work"],
      mac["view.mavi"],
      mac["view.code"],
      mac["view.history"],
      mac["view.insights"],
    ]).toEqual(["⌥⌘1", "⌥⌘2", "⌥⌘3", "⌥⌘4", "⌥⌘5"]);
    expect(mac["surface.tasks"]).toBe("⌘⇧T");
    expect(mac["surface.fleet"]).toBe("⌘⇧L");

    const conflicts = findMigratedOverrideConflicts({ "zen.toggle": "⌘⇧L" }, "macos");
    expect(conflicts).toHaveLength(1);
    expect(conflicts[0].reason).toBe("already used by surface.fleet");
  });

  it("AC5: FleetView exposes Host Diagnostics tab with zero repos open and palette exposes direct commands", () => {
    setFleetTab("diagnostics");
    const { body } = render(FleetView, { props: { active: true } });
    expect(body).toContain('data-testid="fleet-tab-repositories"');
    expect(body).toContain('data-testid="fleet-tab-diagnostics"');
    expect(body).toContain('data-testid="fleet-diagnostics-panel"');
    expect(body).toContain('data-health-section="terminal-incidents"');
    expect(body).toContain('data-health-section="host-load"');
    setFleetTab("repositories");

    const zeroRepoState = { ...get(repoStore), currentPath: null, openTabs: [] };
    const zeroRepoCommands = buildCommands(zeroRepoState, () => {});
    const hostLoadCmd = zeroRepoCommands.find((c) => c.id === "fleet:host-load");
    const terminalIncidentsCmd = zeroRepoCommands.find((c) => c.id === "fleet:terminal-incidents");
    expect(hostLoadCmd?.label).toMatch(/^Open Host Load\b/);
    expect(hostLoadCmd?.disabledReason).toBeUndefined();
    expect(terminalIncidentsCmd?.label).toMatch(/^Open Terminal Incidents\b/);
    expect(terminalIncidentsCmd?.disabledReason).toBeUndefined();
  });

  it("AC6: HealthPanel removes host diagnostics sections, keeps HEALTH_SECTIONS per-repo, and renders alert banner", () => {
    expect(HEALTH_SECTION_IDS).not.toContain("host-load");
    expect(HEALTH_SECTION_IDS).not.toContain("terminal-incidents");
    expect(HEALTH_SECTIONS.some((s) => s.id === "host-load" || s.id === "terminal-incidents")).toBe(false);
    expect(HOST_DIAGNOSTIC_SECTIONS.map((s) => s.id)).toEqual(["terminal-incidents", "host-load"]);
    // healthSection still resolves host sections for <HealthSection> inside FleetView.
    expect(healthSection("host-load")?.id).toBe("host-load");
    expect(healthSection("terminal-incidents")?.id).toBe("terminal-incidents");

    const healthPanelSource = read("../components/HealthPanel.svelte");
    expect(healthPanelSource).not.toContain("<TerminalIncidentsSection");
    expect(healthPanelSource).not.toContain("<HostLoadSection");
    expect(healthPanelSource).not.toContain("<HostReliefSection");
    expect(healthPanelSource).toContain('data-testid="health-host-diagnostics-banner"');
    expect(healthPanelSource).toContain("openHostDiagnostics");
  });
});
