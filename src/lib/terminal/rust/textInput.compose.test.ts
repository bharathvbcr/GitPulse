// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Typing as a browser reports it, event for event. `harness/rustTerminalWorkerChecks.ts` compares the same sequences with xterm. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeElement } from "./__tests__/fakes";
import { attachTextInput, type TextInputDeps } from "./textInput";

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); });

function setup(options: Partial<Pick<TextInputDeps, "mac" | "metaIsAlt" | "allow">> = {}) {
  const textarea = new FakeElement("textarea"), preedit = new FakeElement("div");
  /** What went to the program: text as it is, a key as `<name>`. */
  const sent: string[] = [];
  const page = vi.fn(), selectAll = vi.fn();
  const detach = attachTextInput({
    textarea: textarea as unknown as HTMLTextAreaElement, preedit: preedit as unknown as HTMLElement,
    text: (text) => sent.push(text), key: (event) => sent.push(`<${event.key}>`),
    allow: () => true, page, selectAll, metaIsAlt: () => false, mac: true, ...options,
  });
  const key = (type: string, name: string, keyCode: number, held: object = {}) =>
    textarea.fire(type, { key: name, code: name.length === 1 ? `Key${name.toUpperCase()}` : name, keyCode, charCode: type === "keypress" ? keyCode : 0, shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, ...held });
  return {
    textarea, preedit, sent, page, selectAll, detach,
    down: (name: string, keyCode: number, held?: object) => key("keydown", name, keyCode, held),
    press: (name: string, held?: object) => key("keypress", name, name.charCodeAt(0), held),
    up: (name: string) => key("keyup", name, 0),
    start: () => textarea.fire("compositionstart", { data: "" }),
    /** The browser changes the text between the update and the next task. */
    update: async (data: string, value = data) => { textarea.fire("compositionupdate", { data }); textarea.value = value; await vi.runAllTimersAsync(); },
    end: (data: string) => textarea.fire("compositionend", { data }),
    insert: (data: string, more: object = {}) => textarea.fire("input", { data, inputType: "insertText", composed: true, ...more }),
    wait: () => vi.runAllTimersAsync(),
  };
}

describe("composed text", () => {
  it("is shown over the cursor while it is written, and sent once when it is done", async () => {
    const t = setup();
    t.down("Process", 229);
    t.start();
    expect(t.preedit.classes).toContain("active");
    await t.update("にほ");
    expect(t.preedit.textContent).toBe("にほ");
    t.down("Process", 229);
    await t.update("日本");
    expect(t.sent).toEqual([]);
    t.end("日本");
    expect(t.preedit.classes).not.toContain("active");
    await t.wait();
    expect(t.sent).toEqual(["日本"]);
  });

  it("is not sent when it was given up", async () => {
    const t = setup();
    t.start();
    await t.update("に");
    await t.update("");
    t.end("");
    await t.wait();
    expect(t.sent).toEqual([]);
  });

  it("goes ahead of the key that ends it, and that key is still a key", async () => {
    const t = setup();
    t.start();
    await t.update("ni");
    t.down("Enter", 13);
    expect(t.sent).toEqual(["ni", "<Enter>"]);
    t.end("ni");
    await t.wait();
    expect(t.sent).toEqual(["ni", "<Enter>"]);
  });

  it("goes ahead of a key that comes before its last text has settled", async () => {
    const t = setup();
    t.start();
    await t.update("あ");
    t.end("あ");
    t.down("Tab", 9);
    await t.wait();
    expect(t.sent).toEqual(["あ", "<Tab>"]);
  });

  it("is not ended by a modifier alone", async () => {
    const t = setup();
    t.start();
    await t.update("ni");
    t.down("Shift", 16);
    expect(t.sent).toEqual([]);
    expect(t.preedit.classes).toContain("active");
  });

  it("runs on, Hangul's syllables one after another each sent once", async () => {
    const t = setup();
    t.start();
    await t.update("한");
    t.end("한");
    t.start();
    await t.update("그", "한그");
    await t.update("글", "한글");
    t.end("글");
    await t.wait();
    expect(t.sent.join("")).toBe("한글");
  });

  it("leaves out what already stood behind the caret", async () => {
    const t = setup();
    t.textarea.value = "tail";
    t.textarea.selectionStart = t.textarea.selectionEnd = 0;
    t.start();
    await t.update("漢", "漢tail");
    t.end("漢");
    await t.wait();
    expect(t.sent).toEqual(["漢"]);
  });
});

describe("text typed with an input method on", () => {
  it.each([
    ["a character that was added", "", "。", ["。"]],
    ["a deletion", "ab", "a", ["\x7f"]],
    ["a replacement of the same length", "a", "b", ["b"]],
    ["nothing at all", "a", "a", []],
  ])("sends %s", async (_name, before, after, expected) => {
    const t = setup();
    t.textarea.value = before;
    t.down("Process", 229);
    t.down("Process", 229);
    t.textarea.value = after;
    await t.wait();
    expect(t.sent).toEqual(expected);
  });

  it("leaves a key that opens a composition to the composition", async () => {
    const t = setup();
    t.down("Process", 229);
    t.start();
    t.textarea.value = "に";
    await t.wait();
    expect(t.sent).toEqual([]);
  });
});

describe("a key", () => {
  it("is sent on keydown when it is encoded, else on keypress: never twice", () => {
    const t = setup();
    expect(t.down("ArrowUp", 38).defaultPrevented).toBe(true);
    expect(t.down("A", 65, { shiftKey: true }).defaultPrevented).toBe(false);
    const press = t.press("A", { shiftKey: true });
    expect([press.defaultPrevented, press.stopped]).toEqual([true, true]);
    t.insert("A", { composed: false });
    expect(t.sent).toEqual(["<ArrowUp>", "A"]);
  });

  it("after a dead key is the accented letter, once", () => {
    const t = setup();
    t.down("Dead", 222);
    expect(t.down("é", 69).defaultPrevented).toBe(false);
    t.press("é");
    expect(t.down("e", 69).defaultPrevented).toBe(true);
    expect(t.sent).toEqual(["é", "<e>"]);
  });

  it("the app took is not sent, on keydown or on keypress", () => {
    const t = setup({ allow: () => false });
    expect(t.down("Enter", 13).defaultPrevented).toBe(false);
    expect(t.press("x").defaultPrevented).toBe(false);
    expect(t.sent).toEqual([]);
  });

  it("with Command or Control held types no character", () => {
    const t = setup();
    t.press("v", { metaKey: true });
    t.press("v", { ctrlKey: true });
    expect(t.sent).toEqual([]);
    t.press("√", { altKey: true });
    expect(t.sent).toEqual(["√"]);
  });

  it("turns pages of history with Shift, and goes to the program without", () => {
    const t = setup();
    t.down("PageUp", 33, { shiftKey: true });
    t.down("PageDown", 34, { shiftKey: true });
    t.down("PageUp", 33);
    expect(t.page.mock.calls).toEqual([[-1], [1]]);
    expect(t.sent).toEqual(["<PageUp>"]);
  });

  it("selects all with Command+A on a Mac only", () => {
    const mac = setup(), other = setup({ mac: false });
    expect(mac.down("a", 65, { metaKey: true }).defaultPrevented).toBe(true);
    expect(other.down("a", 65, { metaKey: true }).defaultPrevented).toBe(false);
    expect([mac.selectAll.mock.calls.length, other.selectAll.mock.calls.length]).toEqual([1, 0]);
  });

  it("that ends a line or interrupts empties the helper, so that a later composition starts clean", () => {
    const t = setup();
    for (const [name, code, held] of [["Enter", 13, {}], ["c", 67, { ctrlKey: true }]] as const) {
      t.textarea.value = "left over";
      t.down(name, code, held);
      expect(t.textarea.value).toBe("");
    }
    t.textarea.value = "kept";
    t.down("ArrowLeft", 37);
    expect(t.textarea.value).toBe("kept");
  });
});

describe("text no key announced", () => {
  it("is sent, as from dictation or the emoji picker", () => {
    const t = setup();
    const event = t.insert("🚀");
    expect(t.sent).toEqual(["🚀"]);
    expect(event.defaultPrevented).toBe(true);
  });

  it("is not taken for that while a key is down, or when it is no insert", () => {
    const t = setup();
    t.down("a", 65);
    t.insert("a");
    t.up("a");
    t.insert("a", { inputType: "insertReplacementText" });
    expect(t.sent).toEqual(["<a>"]);
    t.insert("b");
    expect(t.sent).toEqual(["<a>", "b"]);
  });
});

it("a detached input hears nothing more, and what it was about to send is dropped", async () => {
  const t = setup();
  t.down("Process", 229);
  t.textarea.value = "。";
  expect(t.textarea.listening).toBeGreaterThan(0);
  t.detach();
  await t.wait();
  t.down("Enter", 13);
  expect(t.sent).toEqual([]);
  expect(t.textarea.listening).toBe(0);
});
