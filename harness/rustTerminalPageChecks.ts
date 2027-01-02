// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The page's half of a Rust terminal (`src/lib/terminal/rust/rustTerminal.ts`)
 * in a real browser, with the worker's messages scripted: what is sent, in
 * which order, and what a session reads back.
 */
import { createCommandBlockTracker } from "../src/lib/terminal/commandBlocks";
import type { FromWorker, PaneState, ToWorker } from "../src/lib/terminal/rust/protocol";
import { RustTerminal } from "../src/lib/terminal/rust/rustTerminal";

const STATE: PaneState = { cols: 80, rows: 24, baseY: 0, viewportY: 0, cursorX: 0, cursorY: 0, alternate: false, bracketedPaste: false, applicationCursor: false, kittyKeyboard: 0, modifyOtherKeys: 0, mouse: 0, lines: 1, evicted: 0, offset: 0 };

function setup(host: HTMLElement, open = true) {
  const sent: ToWorker[] = [];
  let receive: (message: FromWorker) => void = () => {};
  const term = new RustTerminal(
    { post: (message) => { sent.push(message); }, listen: (_id, run) => { receive = run; return () => {}; } },
    { fontFamily: "monospace", fontSize: 13, lineHeight: 1.15, scrollback: 1000, theme: {}, macOptionIsMeta: false, smooth: true, mac: true, openLink: () => {}, hoverLink: () => {} },
  );
  if (open) term.open(host);
  return {
    term, sent, receive: (message: FromWorker) => receive(message),
    state: (part: Partial<PaneState>) => receive({ t: "state", id: term.id, state: { ...STATE, ...part } }),
    of: <T extends ToWorker["t"]>(t: T) => sent.filter((m): m is Extract<ToWorker, { t: T }> => m.t === t),
  };
}

function key(type: string, init: KeyboardEventInit & { keyCode?: number; charCode?: number }) {
  const event = new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init });
  for (const name of ["keyCode", "charCode"] as const) if (init[name] !== undefined) Object.defineProperty(event, name, { value: init[name] });
  return event;
}
const later = (ms = 5) => new Promise((resolve) => setTimeout(resolve, ms));

export async function pageChecks(host: HTMLElement, check: (name: string, assertion: () => unknown, detail?: () => unknown) => void) {
  {
    const { term, sent } = setup(host, false);
    term.write("early");
    const before = sent.length;
    term.open(host);
    check("what was asked before it opened is held, then sent after the canvas",
      () => before === 0 && sent[0].t === "open" && sent.some((m) => m.t === "write"), () => sent.map((m) => m.t));
    term.dispose();
  }
  {
    const { term, receive } = setup(host);
    const done: string[] = [];
    term.write("a", () => done.push("a"));
    term.write("b", () => done.push("b"));
    receive({ t: "ack", id: term.id, tokens: [1] });
    check("a write's credit is released when Rust has it", () => done.join() === "a", () => done);
    const asked = term.serialize();
    receive({ t: "failed", id: term.id, reason: "gone", alive: false });
    check("every write's credit is released when the worker dies", () => done.join() === "a,b", () => done);
    const answers = [await asked, await term.find("x", { caseSensitive: false, backwards: false, incremental: false })];
    check("a question to a dead worker is answered, not left waiting", () => answers.every((a) => a === null));
    term.dispose();
  }
  {
    const { term, receive } = setup(host);
    term.input("x");
    receive({ t: "failed", id: term.id, reason: "gone", alive: false });
    const began = performance.now();
    await term.inputSent(1_000);
    const took = performance.now() - began;
    check("nobody waits for a dead worker to take the input", () => took < 500 && term.unsentInput.typed === 1, () => JSON.stringify({ took, unsent: term.unsentInput }));
    term.dispose();
  }
  {
    const { term, of } = setup(host);
    const whole = new Uint8Array([1, 2, 3, 4]);
    term.write(whole.subarray(1, 3));
    const [write] = of("write");
    check("a buffer a larger view still uses is copied, not handed over", () => write.bytes.join() === "2,3" && write.bytes.buffer !== whole.buffer);
    term.dispose();
  }
  {
    const { term, state, receive, of } = setup(host);
    state({ baseY: 2 });
    check("a row nobody loaded is absent, not blank", () => term.buffer.active.getLine(0) === undefined);
    const loading = term.load(0, 2);
    receive({ t: "rows", id: term.id, request: of("rows")[0].request, rows: [
      { line: 0, wrapped: false, text: "one  ", columns: null, widths: null, links: [] }, { line: 1, wrapped: true, text: "two", columns: null, widths: null, links: [] },
    ], more: false });
    await loading;
    check("loaded rows read as xterm's do: printed spaces are text, cells never written are not", () => term.buffer.active.getLine(0)?.translateToString(true) === "one  "
      && term.buffer.active.getLine(1)?.isWrapped && term.buffer.active.getLine(0)?.translateToString().length === 80);
    const main = term.load(0, 1, "normal");
    receive({ t: "rows", id: term.id, request: of("rows")[1].request, rows: [{ line: 0, wrapped: false, text: "main", columns: null, widths: null, links: [] }], more: false });
    await main;
    check("a row loaded from the main screen is the active screen's row too", () => term.buffer.active.getLine(0)?.translateToString(true) === "main");
    state({ baseY: 0, alternate: true, lines: 1 });
    check("but not while a program has the alternate screen", () => term.buffer.active.getLine(0) === undefined && term.buffer.normal.getLine(0) !== undefined);
    state({ baseY: 3, lines: 2 });
    check("loaded rows are forgotten once their numbers change", () => term.buffer.active.getLine(0) === undefined);
    term.dispose();
  }
  {
    const { term, state, receive } = setup(host);
    const blocks = createCommandBlockTracker();
    const marks = [{ kind: "prompt_start" }, { kind: "command_executed" }, { kind: "command_finished", exitCode: 0 }] as const;
    term.parser.registerOscHandler(133, (payload) => { blocks.onMark(marks[Number(payload)], () => term.registerMarker(0)); return true; });
    for (const [n, cursorY] of [[0, 0], [1, 0], [2, 3]]) {
      state({ cursorY });
      receive({ t: "osc", id: term.id, code: 133, payload: String(n), anchor: n + 1, row: cursorY });
    }
    state({ baseY: 10, cursorY: 23 });
    check("a command block keeps its lines while history grows", () => {
      const block = blocks.lastCompletedBlock();
      return block?.promptLine === 0 && block.outputEndLine === 3;
    }, () => JSON.stringify(blocks.lastCompletedBlock()));
    receive({ t: "anchors", id: term.id, moved: Int32Array.of(1, -1, 2, -1) });
    state({ baseY: 10, cursorY: 23, evicted: 2, lines: 2 });
    check("a command block whose prompt was trimmed away is gone", () => blocks.lastCompletedBlock() === null);
    term.dispose();
  }
  {
    const { term, of } = setup(host);
    const { textarea } = term;
    const up = key("keydown", { key: "ArrowUp", code: "ArrowUp", keyCode: 38 });
    textarea.dispatchEvent(up);
    const capital = key("keydown", { key: "A", code: "KeyA", keyCode: 65, shiftKey: true });
    textarea.dispatchEvent(capital);
    textarea.dispatchEvent(key("keypress", { key: "A", code: "KeyA", keyCode: 65, charCode: 65, shiftKey: true }));
    check("each key is sent once: on keydown when Rust encodes it, else on keypress",
      () => up.defaultPrevented && !capital.defaultPrevented && of("key").length === 1 && of("input").map((m) => m.text).join() === "A");
    const option = () => { const e = key("keydown", { key: "∂", code: "KeyD", keyCode: 68, altKey: true }); textarea.dispatchEvent(e); return e.defaultPrevented; };
    const plain = option();
    term.options.macOptionIsMeta = true;
    const meta = option();
    check("Option types its own character unless it is Meta", () => !plain && meta && of("key").at(-1)?.mods === 2);
    term.attachCustomKeyEventHandler((event) => event.key !== "t");
    const sentBefore = of("key").length;
    textarea.dispatchEvent(key("keydown", { key: "t", code: "KeyT", keyCode: 84, ctrlKey: true }));
    check("the app is asked about a chord before the terminal takes it", () => of("key").length === sentBefore);
    term.dispose();
  }
  {
    const { term, sent, of } = setup(host);
    const { textarea } = term;
    const compose = (type: string, data: string) => textarea.dispatchEvent(new CompositionEvent(type, { data, bubbles: true }));
    compose("compositionstart", "");
    compose("compositionupdate", "かn");
    textarea.dispatchEvent(key("keydown", { key: "n", keyCode: 229 }));
    await later();
    const during = of("input").length;
    textarea.value = "漢字";
    compose("compositionend", "漢字");
    await later();
    check("a composition is sent once, when it ends", () => during === 0 && of("input").map((m) => m.text).join() === "漢字" && of("key").length === 0, () => JSON.stringify(of("input")));
    textarea.value = "";
    sent.length = 0;
    compose("compositionstart", "");
    textarea.value = "ni";
    textarea.setSelectionRange(2, 2);
    compose("compositionupdate", "ni");
    await later();
    textarea.dispatchEvent(key("keydown", { key: "Enter", code: "Enter", keyCode: 13 }));
    check("a composition a key cuts short goes ahead of that key", () => sent.map((m) => (m.t === "input" ? m.text : m.t)).join() === "ni,key", () => sent.map((m) => m.t));
    term.dispose();
  }
}
