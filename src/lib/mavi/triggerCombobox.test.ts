import { describe, expect, it } from "vitest";
import {
  createTriggerComboboxIds,
  triggerComboboxAttrs,
  triggerListboxId,
  triggerOptionId,
} from "./triggerCombobox";

describe("triggerCombobox", () => {
  it("generates deterministic listbox and option IDs from a component uid", () => {
    expect(triggerListboxId("c1")).toBe("mavi-trigger-listbox-c1");
    expect(triggerOptionId("c1", 0)).toBe("mavi-trigger-option-c1-0");
    expect(triggerOptionId("c1", 4)).toBe("mavi-trigger-option-c1-4");

    const ids = createTriggerComboboxIds("comp-42");
    expect(ids.listboxId).toBe("mavi-trigger-listbox-comp-42");
    expect(ids.optionId(2)).toBe("mavi-trigger-option-comp-42-2");
  });

  it("exposes collapsed combobox semantics without dangling IDs when closed", () => {
    expect(
      triggerComboboxAttrs({ uid: "c1", open: false, itemCount: 3, activeIndex: 0 }),
    ).toEqual({
      role: "combobox",
      "aria-expanded": false,
      "aria-controls": undefined,
      "aria-autocomplete": "list",
      "aria-activedescendant": undefined,
    });
  });

  it("synchronizes aria-controls and aria-activedescendant with the menu IDs when open", () => {
    const ids = createTriggerComboboxIds("c7");
    const attrs = triggerComboboxAttrs({ uid: "c7", open: true, itemCount: 5, activeIndex: 2 });
    expect(attrs).toEqual({
      role: "combobox",
      "aria-expanded": true,
      "aria-controls": ids.listboxId,
      "aria-autocomplete": "list",
      "aria-activedescendant": ids.optionId(2),
    });
  });

  it("omits aria-activedescendant when open with zero items or out-of-range activeIndex", () => {
    expect(
      triggerComboboxAttrs({ uid: "c7", open: true, itemCount: 0, activeIndex: 0 }),
    ).toEqual({
      role: "combobox",
      "aria-expanded": true,
      "aria-controls": "mavi-trigger-listbox-c7",
      "aria-autocomplete": "list",
      "aria-activedescendant": undefined,
    });

    expect(
      triggerComboboxAttrs({ uid: "c7", open: true, itemCount: 2, activeIndex: -1 })[
        "aria-activedescendant"
      ],
    ).toBeUndefined();
    expect(
      triggerComboboxAttrs({ uid: "c7", open: true, itemCount: 2, activeIndex: 2 })[
        "aria-activedescendant"
      ],
    ).toBeUndefined();
  });
});
