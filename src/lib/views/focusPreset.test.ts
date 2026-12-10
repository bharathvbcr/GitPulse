import { describe, expect, it } from "vitest";
import {
  AGENT_FOCUS_HIDDEN_VIEWS,
  AGENT_FOCUS_VISIBLE_VIEWS,
  createFocusPresetState,
  enterAgentFocus,
  exitAgentFocus,
  getFocusVisibleNav,
  isAgentFocusActive,
  toggleAgentFocus,
} from "./focusPreset";

describe("focusPreset (Agent Focus over viewVisibility)", () => {
  it("hides secondary views while keeping Work, Mavi, and Terminal dock front and center", () => {
    const initial = createFocusPresetState({
      hiddenViews: ["insights"],
      activeTab: "code",
      dockExpanded: false,
    });

    const focused = enterAgentFocus(initial);
    expect(isAgentFocusActive(focused)).toBe(true);
    expect(focused.hiddenViews).toEqual(AGENT_FOCUS_HIDDEN_VIEWS);
    expect(focused.activeTab).toBe("work");
    expect(focused.dockExpanded).toBe(true);

    const visibleIds = getFocusVisibleNav(focused).map((item) => item.id);
    expect(visibleIds).toEqual(AGENT_FOCUS_VISIBLE_VIEWS);
  });

  it("keeps Mavi active when entering Agent Focus from Mavi", () => {
    const initial = createFocusPresetState({ activeTab: "mavi", dockExpanded: true });
    const focused = enterAgentFocus(initial);
    expect(focused.activeTab).toBe("mavi");
  });

  it("restores the exact pre-focus layout in one click", () => {
    const initial = createFocusPresetState({
      hiddenViews: ["insights"],
      activeTab: "history",
      dockExpanded: false,
    });
    const focused = toggleAgentFocus(initial);
    expect(focused.active).toBe(true);

    const restored = toggleAgentFocus(focused);
    expect(restored.active).toBe(false);
    expect(restored.hiddenViews).toEqual(["insights"]);
    expect(restored.activeTab).toBe("history");
    expect(restored.dockExpanded).toBe(false);
    expect(restored.snapshot).toBeNull();
  });

  it("preserves viewVisibility active-tab pin if user jumps to a hidden tab via palette", () => {
    const focused = enterAgentFocus(createFocusPresetState({ activeTab: "work" }));
    const visibleIds = getFocusVisibleNav(focused, { activeTab: "code" }).map((item) => item.id);
    expect(visibleIds).toEqual(["work", "mavi", "code"]);

    const idle = createFocusPresetState({ activeTab: "work" });
    expect(exitAgentFocus(idle)).toBe(idle);
  });

  it("falls back to work when view:mavi is disabled in featureStore and never writes cosmetic hiddenViews for disabled views", () => {
    const fromCode = createFocusPresetState({ activeTab: "code", dockExpanded: false });
    const focused = enterAgentFocus(fromCode, "mavi", ["view:mavi", "view:insights"]);
    expect(focused.active).toBe(true);
    expect(focused.activeTab).toBe("work");
    expect(focused.hiddenViews).toEqual(["code", "history"]);

    const fromMavi = createFocusPresetState({ activeTab: "mavi", dockExpanded: true });
    const focusedFromMavi = enterAgentFocus(fromMavi, "mavi", ["view:mavi"]);
    expect(focusedFromMavi.activeTab).toBe("work");
  });
});
