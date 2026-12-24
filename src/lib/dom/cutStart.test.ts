// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
import { describe, expect, it } from "vitest";
import { cutStart, startIsCut } from "./cutStart";

/** As much of the elements as the action reads. */
function rig(text: number, box: number) {
  const size = { text, box, says: "bank.example" };
  const inner = { getBoundingClientRect: () => ({ width: size.text }), get textContent() { return size.says; } };
  const frame = { get clientWidth() { return size.box; }, firstElementChild: inner };
  const marks = new Set<string>(["data-cut"]);
  const node = {
    parentElement: null,
    querySelector: () => frame,
    toggleAttribute: (name: string, on: boolean) => { if (on) marks.add(name); else marks.delete(name); return on; },
  };
  return { size, node: node as unknown as HTMLElement, cut: () => marks.has("data-cut") };
}

describe("the mark that a text's start is cut off", () => {
  it("counts from a whole pixel on", () => {
    expect([startIsCut(100, 100), startIsCut(100.9, 100), startIsCut(101.1, 100), startIsCut(300, 100)]).toEqual([false, false, true, true]);
  });

  it("goes once the text was measured to fit, and comes back with a longer one", async () => {
    const r = rig(80, 100);
    const action = cutStart(r.node, "bank.example");
    expect(r.cut()).toBe(false);
    // As Svelte does it: the action is told first, then the new text is put in.
    action.update("evilbank.example");
    r.size.text = 160;
    await Promise.resolve();
    expect(r.cut()).toBe(true);
    action.update("bank.example");
    r.size.text = 80;
    expect(r.cut()).toBe(true);
    await Promise.resolve();
    expect(r.cut()).toBe(false);
    action.destroy();
  });

  it("is not there without a text, whose box has no width", () => {
    const r = rig(0, 0);
    r.size.says = "";
    cutStart(r.node, "").destroy();
    expect(r.cut()).toBe(false);
  });

  it("stands when nothing can be measured", () => {
    const hidden = rig(80, 0);
    cutStart(hidden.node, "bank.example").destroy();
    expect(hidden.cut()).toBe(true);
    const empty = rig(80, 100);
    (empty.node as unknown as { querySelector: () => null }).querySelector = () => null;
    cutStart(empty.node, "bank.example").destroy();
    expect(empty.cut()).toBe(true);
  });
});
