import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { focusModeStore } from "../stores/focusModeStore";
import { panelModes } from "../ui/panelMode";
import {
  ACTION_REGISTRY,
  buildModPaletteItems,
  isRegisteredActionId,
  runRegisteredAction,
} from "./actionRegistry";

describe("actionRegistry Agent Focus and layout geometry actions", () => {
  beforeEach(() => {
    focusModeStore.exit();
    interfaceStore.reset();
  });

  it("registers focus.toggle and all layout geometry action ids", () => {
    for (const id of [
      "focus.toggle",
      "layout.sidebarSide",
      "layout.dockPosition",
      "layout.density",
      "layout.panelMode.sidebar",
      "layout.panelMode.dock",
    ]) {
      expect(isRegisteredActionId(id), id).toBe(true);
      expect(ACTION_REGISTRY[id as keyof typeof ACTION_REGISTRY].label).toBeTruthy();
    }
  });

  it("toggles Agent Focus, sidebar side, dock position, density, and panel modes immediately", () => {
    expect(get(focusModeStore).active).toBe(false);
    expect(runRegisteredAction("focus.toggle")).toBe(true);
    expect(get(focusModeStore).active).toBe(true);
    expect(runRegisteredAction("focus.toggle")).toBe(true);
    expect(get(focusModeStore).active).toBe(false);

    expect(get(interfaceStore).sidebarSide).toBe("left");
    expect(runRegisteredAction("layout.sidebarSide")).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("right");

    expect(get(interfaceStore).terminalDockPosition).toBe("bottom");
    expect(runRegisteredAction("layout.dockPosition")).toBe(true);
    expect(get(interfaceStore).terminalDockPosition).toBe("right");

    expect(get(interfaceStore).density).toBe("comfortable");
    expect(runRegisteredAction("layout.density")).toBe(true);
    expect(get(interfaceStore).density).toBe("spacious");
    expect(runRegisteredAction("layout.density")).toBe(true);
    expect(get(interfaceStore).density).toBe("compact");

    expect(get(panelModes).sidebar).toBe("docked");
    expect(runRegisteredAction("layout.panelMode.sidebar")).toBe(true);
    expect(get(panelModes).sidebar).toBe("overlay");

    expect(get(panelModes).dock).toBe("docked");
    expect(runRegisteredAction("layout.panelMode.dock")).toBe(true);
    expect(get(panelModes).dock).toBe("overlay");
  });
});

describe("buildModPaletteItems", () => {
  it("deduplicates colliding mod command IDs before CommandPalette renders them", () => {
    const items = buildModPaletteItems(
      [
        { id: "m:go", label: "First", actionId: "view.code", modName: "Mod A" },
        { id: "m:go", label: "Duplicate", actionId: "view.work", modName: "Mod B" },
        { id: "m:other", label: "Other", actionId: "view.history", modName: "Mod A" },
      ],
      [],
    );
    expect(items.map((item) => item.id)).toEqual(["mod:m:go", "mod:m:other"]);
    expect(items[0].label).toBe("First");
  });
});
