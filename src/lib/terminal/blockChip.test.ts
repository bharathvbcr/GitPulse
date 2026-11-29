import { describe, expect, it, vi } from "vitest";
import { blockChipLabel, renderBlockChip, type BlockChipAction } from "./blockChip";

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
    add: (...names: string[]) => names.forEach((n) => this.classes.add(n)),
    toggle: (name: string, on: boolean) => (on ? this.classes.add(name) : this.classes.delete(name)),
  };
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
    (this.listeners[type] ??= []).push(fn);
  }
  fire(type: string, ev: Record<string, unknown> = {}) {
    for (const fn of this.listeners[type] ?? []) fn({ preventDefault() {}, stopPropagation() {}, ...ev });
  }
}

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
      expect(el.style.display).toBe("inline-flex");
    }
  });

  it("builds the children once however many times xterm renders", () => {
    const el = new FakeEl();
    const detail = { exitCode: 1, durationMs: 120 };
    for (let i = 0; i < 4; i++) {
      xtermRender(el);
      renderBlockChip(asEl(el), detail, [action("copy"), action("ask", vi.fn(), true)]);
    }
    expect(el.children).toHaveLength(3);
    expect(el.children[0].textContent).toBe("✕ exit 1 120ms");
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
    expect(el.style.display).toBe("inline-flex");
  });

  it("keeps button behaviour: mousedown never reaches the terminal, click presses once", () => {
    const el = new FakeEl();
    const press = vi.fn();
    renderBlockChip(asEl(el), { exitCode: 0, durationMs: 5 }, [action("terminal-osc133-copy-block", press)]);
    const btn = el.children[1];
    expect(btn.attrs["data-testid"]).toBe("terminal-osc133-copy-block");
    const stop = vi.fn();
    btn.fire("mousedown", { stopPropagation: stop });
    expect(stop).toHaveBeenCalledOnce();
    const ev = { shiftKey: true };
    btn.fire("click", ev);
    expect(press).toHaveBeenCalledOnce();
    expect(press.mock.calls[0][0]).toMatchObject({ shiftKey: true });
  });

  it("labels success, failure, and missing durations", () => {
    expect(blockChipLabel({ exitCode: 0, durationMs: 3900 })).toBe("✓ 3.9s");
    expect(blockChipLabel({ exitCode: null, durationMs: null })).toBe("✓ ok");
    expect(blockChipLabel({ exitCode: 2, durationMs: null })).toBe("✕ exit 2");
  });
});
