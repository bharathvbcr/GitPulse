// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { themeStore } from "../stores/themeStore";
import {
  ACTION_REGISTRY,
  buildModPaletteItems,
  runRegisteredAction,
  type RegisteredActionId,
} from "./actionRegistry";

/** Every store call an action can make, recorded in the order it happened. */
let calls: unknown[][] = [];
let events: string[] = [];

beforeEach(() => {
  calls = [];
  events = [];
  const record = (name: string) => (...args: unknown[]) => {
    calls.push([name, ...args]);
  };
  vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(record("surface") as never);
  vi.spyOn(interfaceStore, "toggleZenMode").mockImplementation(record("zen") as never);
  vi.spyOn(interfaceStore, "zoomIn").mockImplementation(record("zoomIn") as never);
  vi.spyOn(interfaceStore, "zoomOut").mockImplementation(record("zoomOut") as never);
  vi.spyOn(interfaceStore, "resetZoom").mockImplementation(record("zoomReset") as never);
  vi.spyOn(repoStore, "setActiveTab").mockImplementation(record("tab") as never);
  vi.spyOn(repoStore, "toggleTerminal").mockImplementation(record("dock") as never);
  vi.spyOn(repoStore, "refresh").mockImplementation(record("refresh") as never);
  vi.spyOn(themeStore, "toggle").mockImplementation(record("theme") as never);
  vi.stubGlobal("window", {
    dispatchEvent: (event: Event) => {
      events.push(event.type);
      return true;
    },
  });
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const view = (tab: string): unknown[][] => [["surface", "repository"], ["tab", tab]];

const EXPECTED: Record<RegisteredActionId, { calls: unknown[][]; events: string[] }> = {
  "view.work": { calls: view("work"), events: [] },
  "view.code": { calls: view("code"), events: [] },
  "view.history": { calls: view("history"), events: [] },
  "view.insights": { calls: view("insights"), events: [] },
  "view.mavi": { calls: view("mavi"), events: [] },
  "surface.repository": { calls: [["surface", "repository"]], events: [] },
  "surface.fleet": { calls: [["surface", "fleet"]], events: [] },
  "surface.agents": { calls: [["surface", "agents"]], events: [] },
  "surface.tasks": { calls: [["surface", "tasks"]], events: [] },
  "dock.toggle": { calls: [["dock"]], events: [] },
  "zen.toggle": { calls: [["zen"]], events: [] },
  "theme.toggle": { calls: [["theme"]], events: [] },
  "settings.open": { calls: [], events: ["gitpulse:settings"] },
  "shortcuts.open": { calls: [], events: ["gitpulse:shortcuts"] },
  "zoom.in": { calls: [["zoomIn"]], events: [] },
  "zoom.out": { calls: [["zoomOut"]], events: [] },
  "zoom.reset": { calls: [["zoomReset"]], events: [] },
  "repo.refresh": { calls: [["refresh"]], events: [] },
};

describe("what each registered action does", () => {
  it("has an expectation for every registered id, each filed under its own id", () => {
    expect(Object.keys(ACTION_REGISTRY).sort()).toEqual(Object.keys(EXPECTED).sort());
    for (const [key, spec] of Object.entries(ACTION_REGISTRY)) expect(spec.id).toBe(key);
  });

  it.each(Object.entries(EXPECTED))("%s", (id, expected) => {
    expect(runRegisteredAction(id)).toBe(true);
    expect(calls).toEqual(expected.calls);
    expect(events).toEqual(expected.events);
  });

  it("window events are dropped, not thrown, where there is no window", () => {
    vi.stubGlobal("window", undefined);
    expect(() => runRegisteredAction("settings.open")).not.toThrow();
    expect(events).toEqual([]);
  });

  it("an unknown or inherited name runs nothing", () => {
    expect(runRegisteredAction("toString")).toBe(false);
    expect(runRegisteredAction("view.nope")).toBe(false);
    expect(calls).toEqual([]);
  });
});

describe("mod palette items", () => {
  const command = (over: Partial<Parameters<typeof buildModPaletteItems>[0][number]> = {}) => ({
    id: "m:go",
    label: "Go",
    actionId: "view.code",
    modName: "Mod",
    ...over,
  });

  it("drops a command bound to anything that is not a registered action", () => {
    const items = buildModPaletteItems([command({ actionId: "alert(1)" }), command({ id: "m:ok" })], []);
    expect(items.map((item) => item.id)).toEqual(["mod:m:ok"]);
  });

  it("names the mod, keeps its own description and shortcut, and runs the bound action", () => {
    const [plain, described] = buildModPaletteItems(
      [command(), command({ id: "m:two", description: "Mine", shortcut: "⌘9" })],
      [],
    );
    expect(plain).toMatchObject({ description: "Mod: Mod", category: "Mod · Mod", disabledReason: undefined });
    expect(described).toMatchObject({ description: "Mine", shortcut: "⌘9" });
    plain!.action();
    expect(calls).toEqual(view("code"));
  });

  it("says why a command is off and refuses to run it", () => {
    const [item] = buildModPaletteItems([command()], ["view:code"]);
    expect(item!.disabledReason).toEqual(expect.any(String));
    item!.action();
    expect(calls).toEqual([]);
  });
});
