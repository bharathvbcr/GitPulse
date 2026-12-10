import { describe, expect, it } from "vitest";
import { featureReasonForItem, DISABLED_REASON } from "../features/clamp";
import { isSectionVisible, isViewVisible, visibleSectionsFor } from "./viewVisibility";
import { sectionForChord } from "./viewShortcuts";

const chord = (code: string) => ({ alt: true, ctrl: false, meta: false, shift: false, code });

describe("hidden removes only the tab; disabled closes the doors", () => {
  it("a hidden section is gone from the bar but its palette door and ⌥ chord still work", () => {
    const bar = visibleSectionsFor("code", ["code:map"], { activeSection: "explorer" }, []);
    expect(bar.map((s) => s.id)).toEqual(["explorer"]);
    expect(featureReasonForItem("code:map", [])).toBeUndefined();
    expect(sectionForChord("code", chord("Digit2"), [])?.id).toBe("map");
  });

  it("a disabled section is gone from the bar, the palette and the chord, even while active", () => {
    const off = ["section:code:map"];
    expect(isSectionVisible("code", "map", [], { activeSection: "map" }, off)).toBe(false);
    expect(featureReasonForItem("code:map", off)).toBe(DISABLED_REASON);
    expect(sectionForChord("code", chord("Digit2"), off)).toBeNull();
  });

  it("a hidden view keeps every door and a disabled view loses all of them", () => {
    expect(isViewVisible("insights", ["insights"], { activeTab: "work" }, [])).toBe(false);
    expect(featureReasonForItem("insights", [])).toBeUndefined();
    expect(isViewVisible("insights", [], { activeTab: "insights" }, ["view:insights"])).toBe(false);
    expect(featureReasonForItem("insights", ["view:insights"])).toBe(DISABLED_REASON);
  });

  it("a hidden surface is still reachable from the palette", () => {
    expect(featureReasonForItem("fleet", [])).toBeUndefined();
    expect(featureReasonForItem("fleet", ["surface:fleet"])).toBe(DISABLED_REASON);
    expect(featureReasonForItem("host-diagnostics", [])).toBeUndefined();
    expect(featureReasonForItem("host-diagnostics", ["surface:diagnostics"])).toBe(DISABLED_REASON);
  });
});
