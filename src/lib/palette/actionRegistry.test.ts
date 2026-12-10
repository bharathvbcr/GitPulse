import { describe, expect, it } from "vitest";
import { buildModPaletteItems } from "./actionRegistry";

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
