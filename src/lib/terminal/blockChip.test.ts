import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  blockChipAriaLabel,
  blockChipLabel,
  renderBlockChip,
  type BlockChipAction,
} from "./blockChip";

/**
 * Just enough DOM for the chip builder (the suite runs in `node`, with no DOM
 * library): style bag, dataset, classes, attributes, children, listeners.
 */
class FakeEl {
  style: Record<string, string> = {};
  dataset: Record<string, string> = {};
  attrs: Record<string, string> = {};
  classes = new Set<string>();
  classList = {
    add: (...names: string[]) =>
      names.forEach((n) => {
        this.classes.add(n);
      }),
  };
  set className(value: string) {
    this.classes = new Set(value.split(/\s+/).filter(Boolean));
  }
  children: FakeEl[] = [];
  listeners: Record<string, ((ev: unknown) => void)[]> = {};
  textContent = "";
  title = "";
  type = "";
  ownerDocument = { createElement: (_tag: string) => new FakeEl() };
  appendChild(child: FakeEl) {
    this.children.push(child);
    return child;
  }
  setAttribute(name: string, value: string) {
    this.attrs[name] = value;
  }
  addEventListener(type: string, fn: (ev: unknown) => void) {
    const list = this.listeners[type] ?? [];
    list.push(fn);
    this.listeners[type] = list;
  }
  fire(type: string, ev: Record<string, unknown> = {}) {
    for (const fn of this.listeners[type] ?? [])
      fn({ preventDefault() {}, stopPropagation() {}, ...ev });
  }
}

const chipOf = (el: FakeEl) => el.children[0];
const buttonsOf = (el: FakeEl) => chipOf(el).children[0].children;
const badgeOf = (el: FakeEl) => chipOf(el).children.at(-1)!;
const asEl = (el: FakeEl) => el as unknown as HTMLElement;

/** What xterm's BufferDecorationRenderer does to the element before every onRender. */
function xtermRender(el: FakeEl, visible = true) {
  el.style.display = visible ? "block" : "none";
  el.style.width = "9px";
  el.style.right = "";
}

const action = (testId: string, onPress = vi.fn(), danger = false): BlockChipAction => ({
  testId,
  label: testId,
  title: testId,
  onPress,
  danger,
});

describe("OSC 133 block chip", () => {
  it("re-anchors to the right edge, content width, on every render xterm resets", () => {
    const el = new FakeEl();
    const detail = { exitCode: 0, durationMs: 3900 };
    xtermRender(el);
    renderBlockChip(asEl(el), detail, [action("copy"), action("rerun")]);
    for (let i = 0; i < 3; i++) {
      xtermRender(el); // xterm: display block, width = 1 cell, right cleared (x = 0)
      renderBlockChip(asEl(el), detail, [action("copy"), action("rerun")]);
      expect(el.style.right).toBe("6px");
      expect(el.style.left).toBe("auto");
      expect(el.style.width).toBe("auto");
      expect(el.style.flexWrap).toBe("nowrap");
      expect(el.style.whiteSpace).toBe("nowrap");
      expect(el.style.display).toBe("flex");
    }
  });

  it("builds the children once however many times xterm renders", () => {
    const el = new FakeEl();
    const detail = { exitCode: 1, durationMs: 120 };
    for (let i = 0; i < 4; i++) {
      xtermRender(el);
      renderBlockChip(asEl(el), detail, [action("copy"), action("ask", vi.fn(), true)]);
    }
    expect(el.children).toHaveLength(1);
    expect(badgeOf(el).textContent).toBe("✕ 1 · 120ms");
    expect(buttonsOf(el)).toHaveLength(2);
  });

  it("respects display:none when the marker row is out of view", () => {
    const el = new FakeEl();
    const detail = { exitCode: 0, durationMs: null };
    xtermRender(el);
    renderBlockChip(asEl(el), detail, []);
    xtermRender(el, false);
    renderBlockChip(asEl(el), detail, []);
    expect(el.style.display).toBe("none");
    xtermRender(el, true);
    renderBlockChip(asEl(el), detail, []);
    expect(el.style.display).toBe("flex");
  });

  it("keeps button behaviour: mousedown never reaches the terminal, click presses once", () => {
    const el = new FakeEl();
    const press = vi.fn();
    renderBlockChip(asEl(el), { exitCode: 0, durationMs: 5 }, [
      action("terminal-osc133-copy-block", press),
    ]);
    const btn = buttonsOf(el)[0];
    expect(btn.attrs["data-testid"]).toBe("terminal-osc133-copy-block");
    const stop = vi.fn();
    btn.fire("mousedown", { stopPropagation: stop });
    expect(stop).toHaveBeenCalledOnce();
    const ev = { shiftKey: true };
    btn.fire("click", ev);
    expect(press).toHaveBeenCalledOnce();
    expect(press.mock.calls[0][0]).toMatchObject({ shiftKey: true });
  });

  it("labels success, failure, and missing or very quick durations", () => {
    expect(blockChipLabel({ exitCode: 0, durationMs: 3900 })).toBe("✓ 3.9s");
    expect(blockChipLabel({ exitCode: 0, durationMs: 42 })).toBe("✓");
    expect(blockChipLabel({ exitCode: null, durationMs: null })).toBe("✓");
    expect(blockChipLabel({ exitCode: 1, durationMs: 3900 })).toBe("✕ 1 · 3.9s");
    expect(blockChipLabel({ exitCode: 2, durationMs: null })).toBe("✕ 2");
    expect(blockChipLabel({ exitCode: 2, durationMs: 40 })).toBe("✕ 2 · 40ms");
  });

  it("names the chip and every button for assistive tech, and tones failure apart", () => {
    const ok = new FakeEl();
    renderBlockChip(asEl(ok), { exitCode: 0, durationMs: 3900 }, [action("copy")]);
    expect(chipOf(ok).attrs["aria-label"]).toBe("Command succeeded in 3.9s");
    expect(chipOf(ok).classes.has("gp-block-chip--ok")).toBe(true);
    const bad = new FakeEl();
    renderBlockChip(asEl(bad), { exitCode: 1, durationMs: 3900 }, [
      { ...action("ask"), ariaLabel: "Ask the agent" },
      action("copy"),
    ]);
    expect(chipOf(bad).attrs["aria-label"]).toBe("Command failed with exit code 1 after 3.9s");
    expect(chipOf(bad).classes.has("gp-block-chip--fail")).toBe(true);
    expect(buttonsOf(bad)[0].attrs["aria-label"]).toBe("Ask the agent");
    expect(buttonsOf(bad)[1].attrs["aria-label"]).toBe("copy"); // falls back to the title
    expect(blockChipAriaLabel({ exitCode: null, durationMs: null })).toBe("Command succeeded");
  });

  it("hides actions inside a tray the stylesheet reveals on hover and focus-within", () => {
    const el = new FakeEl();
    renderBlockChip(asEl(el), { exitCode: 0, durationMs: 900 }, [action("copy")]);
    expect(el.classes.has("gp-block-deco")).toBe(true);
    expect(el.style.pointerEvents).toBe("none"); // only the chip takes the pointer
    expect(chipOf(el).children[0].classes.has("gp-block-chip__actions")).toBe(true);
    expect(chipOf(el).children.at(-1)!.classes.has("gp-block-chip__badge")).toBe(true);
    const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");
    expect(css).toMatch(
      /\.gp-block-chip:hover \.gp-block-chip__actions,\s*\.gp-block-chip:focus-within \.gp-block-chip__actions/,
    );
    expect(css).toMatch(
      /@media \(prefers-reduced-motion: no-preference\) \{\s*\.gp-block-chip__actions \{\s*transition/,
    );
    expect(css).toMatch(/\.gp-block-chip__btn:focus-visible/);
  });
});
