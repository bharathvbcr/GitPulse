import { get } from "svelte/store";
import { beforeEach, describe, expect, it } from "vitest";
import {
  ACTION_REGISTRY,
  buildModPaletteItems,
  isRegisteredActionId,
  registeredActionIds,
  runRegisteredAction,
} from "./actionRegistry";
import { interfaceStore } from "../stores/interfaceStore";
import { focusModeStore } from "../stores/focusModeStore";
import { panelModes } from "../ui/panelMode";
import { HIDDEN_REASON } from "../features/clamp";

const NEW_LAYOUT_AND_FOCUS_ACTIONS = [
  "focus.toggle",
  "layout.sidebarSide",
  "layout.dockPosition",
  "layout.density",
  "layout.panelMode.sidebar",
  "layout.panelMode.dock",
] as const;

describe("ACTION_REGISTRY layout and focus actions", () => {
  beforeEach(() => {
    interfaceStore.reset();
    focusModeStore.exit();
    panelModes.set("sidebar", "docked");
    panelModes.set("dock", "docked");
  });

  it("registers all 6 focus and layout geometry actions", () => {
    const ids = registeredActionIds();
    for (const id of NEW_LAYOUT_AND_FOCUS_ACTIONS) {
      expect(isRegisteredActionId(id), id).toBe(true);
      expect(ids, id).toContain(id);
      expect(ACTION_REGISTRY[id].id).toBe(id);
    }
  });

  it("toggles Agent Focus via focus.toggle", () => {
    expect(get(focusModeStore).active).toBe(false);
    expect(runRegisteredAction("focus.toggle")).toBe(true);
    expect(get(focusModeStore).active).toBe(true);
    expect(runRegisteredAction("focus.toggle")).toBe(true);
    expect(get(focusModeStore).active).toBe(false);
  });

  it("flips sidebarSide and terminalDockPosition and cycles density", () => {
    expect(get(interfaceStore).sidebarSide).toBe("left");
    expect(runRegisteredAction("layout.sidebarSide")).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("right");
    expect(runRegisteredAction("layout.sidebarSide")).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("left");

    expect(get(interfaceStore).terminalDockPosition).toBe("bottom");
    expect(runRegisteredAction("layout.dockPosition")).toBe(true);
    expect(get(interfaceStore).terminalDockPosition).toBe("right");
    expect(runRegisteredAction("layout.dockPosition")).toBe(true);
    expect(get(interfaceStore).terminalDockPosition).toBe("bottom");

    interfaceStore.setDensity("compact");
    expect(runRegisteredAction("layout.density")).toBe(true);
    expect(get(interfaceStore).density).toBe("comfortable");
    expect(runRegisteredAction("layout.density")).toBe(true);
    expect(get(interfaceStore).density).toBe("spacious");
    expect(runRegisteredAction("layout.density")).toBe(true);
    expect(get(interfaceStore).density).toBe("compact");
  });

  it("toggles sidebar and dock panel modes directly on panelModes", () => {
    expect(get(panelModes)).toEqual({ sidebar: "docked", dock: "docked" });
    expect(runRegisteredAction("layout.panelMode.sidebar")).toBe(true);
    expect(get(panelModes).sidebar).toBe("overlay");
    expect(runRegisteredAction("layout.panelMode.dock")).toBe(true);
    expect(get(panelModes).dock).toBe("overlay");
  });

  it("respects hide:terminal for dock layout actions in both direct runs and declarative mods", () => {
    const disabled = ["hide:terminal"];
    expect(runRegisteredAction("layout.dockPosition", disabled)).toBe(false);
    expect(get(interfaceStore).terminalDockPosition).toBe("bottom");

    expect(runRegisteredAction("layout.panelMode.dock", disabled)).toBe(false);
    expect(get(panelModes).dock).toBe("docked");

    const modItems = buildModPaletteItems(
      NEW_LAYOUT_AND_FOCUS_ACTIONS.map((actionId) => ({
        id: actionId,
        label: `Mod ${actionId}`,
        actionId,
        modName: "LayoutMod",
      })),
      disabled,
    );
    expect(modItems).toHaveLength(6);
    expect(modItems.find((item) => item.id === "mod:layout.dockPosition")?.disabledReason).toBe(
      HIDDEN_REASON,
    );
    expect(modItems.find((item) => item.id === "mod:layout.panelMode.dock")?.disabledReason).toBe(
      HIDDEN_REASON,
    );
    expect(modItems.find((item) => item.id === "mod:focus.toggle")?.disabledReason).toBeUndefined();
    expect(
      modItems.find((item) => item.id === "mod:layout.sidebarSide")?.disabledReason,
    ).toBeUndefined();
  });
});
