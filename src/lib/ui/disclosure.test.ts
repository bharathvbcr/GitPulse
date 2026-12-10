import { describe, expect, it } from "vitest";
import {
  disclosureTrigger,
  disclosureTriggerAttrs,
  type DisclosureTriggerOptions,
} from "./disclosure";

function fakeElement() {
  const attrs = new Map<string, string>();
  return {
    attrs,
    setAttribute(name: string, value: string) {
      attrs.set(name, value);
    },
    removeAttribute(name: string) {
      attrs.delete(name);
    },
    snapshot() {
      return Object.fromEntries(attrs.entries());
    },
  };
}

describe("disclosureTriggerAttrs", () => {
  it("omits aria-controls when collapsed and emits it when open (default expanded kind)", () => {
    const closed = disclosureTriggerAttrs({ open: false, controls: "panel-1" });
    expect(closed).toEqual({ "aria-expanded": false });
    expect("aria-controls" in closed).toBe(false);
    expect("aria-pressed" in closed).toBe(false);

    const opened = disclosureTriggerAttrs({ open: true, controls: "panel-1" });
    expect(opened).toEqual({
      "aria-expanded": true,
      "aria-controls": "panel-1",
    });
  });

  it("supports toolbar toggle buttons with kind: 'pressed'", () => {
    const closed = disclosureTriggerAttrs({
      open: false,
      controls: "task-search-help",
      kind: "pressed",
    });
    expect(closed).toEqual({ "aria-pressed": false });
    expect("aria-expanded" in closed).toBe(false);
    expect("aria-controls" in closed).toBe(false);

    const opened = disclosureTriggerAttrs({
      open: true,
      controls: "task-search-help",
      kind: "pressed",
    });
    expect(opened).toEqual({
      "aria-pressed": true,
      "aria-controls": "task-search-help",
    });
  });

  it("supports controls-only triggers with kind: 'none'", () => {
    expect(
      disclosureTriggerAttrs({ open: false, controls: "view-pane", kind: "none" }),
    ).toEqual({});
    expect(
      disclosureTriggerAttrs({ open: true, controls: "view-pane", kind: "none" }),
    ).toEqual({ "aria-controls": "view-pane" });
  });

  it("omits both state and aria-controls when open is undefined", () => {
    expect(
      disclosureTriggerAttrs({ open: undefined, controls: "work-conflicts" }),
    ).toEqual({});
    expect(
      disclosureTriggerAttrs({
        open: undefined,
        controls: "work-conflicts",
        kind: "pressed",
      }),
    ).toEqual({});
  });

  it("supports haspopup variants and ignores false/undefined", () => {
    expect(
      disclosureTriggerAttrs({
        open: false,
        controls: "repo-overflow-menu",
        haspopup: "menu",
      }),
    ).toEqual({
      "aria-haspopup": "menu",
      "aria-expanded": false,
    });

    expect(
      disclosureTriggerAttrs({
        open: true,
        controls: "terminal-launcher-menu",
        haspopup: "listbox",
      }),
    ).toEqual({
      "aria-haspopup": "listbox",
      "aria-expanded": true,
      "aria-controls": "terminal-launcher-menu",
    });

    expect(
      disclosureTriggerAttrs({
        open: true,
        controls: "agent-commit-panel",
        haspopup: "dialog",
      }),
    ).toEqual({
      "aria-haspopup": "dialog",
      "aria-expanded": true,
      "aria-controls": "agent-commit-panel",
    });

    expect(
      disclosureTriggerAttrs({
        open: false,
        controls: "x",
        haspopup: false,
      }),
    ).toEqual({ "aria-expanded": false });
  });

  it("never emits an empty aria-controls even when open is true", () => {
    expect(disclosureTriggerAttrs({ open: true, controls: "" })).toEqual({
      "aria-expanded": true,
    });
    expect(disclosureTriggerAttrs({ open: true, controls: null })).toEqual({
      "aria-expanded": true,
    });
    expect(disclosureTriggerAttrs({ open: true })).toEqual({
      "aria-expanded": true,
    });
  });
});

describe("disclosureTrigger action", () => {
  it("syncs attributes on mount and removes aria-controls when closing", () => {
    const el = fakeElement();
    const action = disclosureTrigger(el, {
      open: false,
      controls: "branch-create-menu",
      haspopup: "menu",
    });

    expect(el.snapshot()).toEqual({
      "aria-expanded": "false",
      "aria-haspopup": "menu",
    });

    action.update({
      open: true,
      controls: "branch-create-menu",
      haspopup: "menu",
    });
    expect(el.snapshot()).toEqual({
      "aria-expanded": "true",
      "aria-haspopup": "menu",
      "aria-controls": "branch-create-menu",
    });

    action.update({
      open: false,
      controls: "branch-create-menu",
      haspopup: "menu",
    });
    expect(el.snapshot()).toEqual({
      "aria-expanded": "false",
      "aria-haspopup": "menu",
    });

    action.destroy();
  });

  it("preserves unmanaged sibling ARIA attributes when updating", () => {
    const el = fakeElement();
    el.setAttribute("aria-pressed", "true");

    const action = disclosureTrigger(el, {
      open: true,
      controls: "terminal-pill-menu",
    });
    expect(el.snapshot()).toEqual({
      "aria-pressed": "true",
      "aria-expanded": "true",
      "aria-controls": "terminal-pill-menu",
    });

    action.update({
      open: false,
      controls: "terminal-pill-menu",
    });
    expect(el.snapshot()).toEqual({
      "aria-pressed": "true",
      "aria-expanded": "false",
    });
  });

  it("clears previous state attribute when switching kind or open becomes undefined", () => {
    const el = fakeElement();
    const action = disclosureTrigger(el, {
      open: true,
      controls: "panel-a",
      kind: "pressed",
    });
    expect(el.snapshot()).toEqual({
      "aria-pressed": "true",
      "aria-controls": "panel-a",
    });

    action.update({
      open: undefined,
      controls: "panel-a",
      kind: "pressed",
    });
    expect(el.snapshot()).toEqual({});
  });

  it("no-ops safely when given a non-DOM stub", () => {
    const stub = {} as unknown as HTMLElement;
    const action = disclosureTrigger(stub, {
      open: true,
      controls: "panel-a",
    } as DisclosureTriggerOptions);
    expect(() => action.update({ open: false, controls: "panel-a" })).not.toThrow();
    expect(() => action.destroy()).not.toThrow();
  });
});
