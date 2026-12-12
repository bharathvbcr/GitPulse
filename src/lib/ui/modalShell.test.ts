import { afterEach, describe, expect, it, vi } from "vitest";
import { modalShell } from "./modalShell";

class FakeClassList {
  private readonly classes: Set<string>;
  constructor(initial: string[] = []) {
    this.classes = new Set(initial);
  }
  contains(name: string): boolean {
    return this.classes.has(name);
  }
}

class FakeElement {
  attrs = new Map<string, string>();
  listeners = new Map<string, Set<(e: unknown) => void>>();
  children: FakeElement[] = [];
  parentElement: FakeElement | null = null;
  classList: FakeClassList;
  isConnected = true;

  constructor(
    readonly name: string,
    opts: { attrs?: Record<string, string>; classes?: string[] } = {},
  ) {
    for (const [k, v] of Object.entries(opts.attrs ?? {})) {
      this.attrs.set(k, v);
    }
    this.classList = new FakeClassList(opts.classes);
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name);
  }

  focus(): void {
    (globalThis as unknown as { document: { activeElement: unknown } }).document.activeElement = this;
  }

  addEventListener(type: string, fn: (e: unknown) => void): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(fn);
  }

  removeEventListener(type: string, fn: (e: unknown) => void): void {
    this.listeners.get(type)?.delete(fn);
  }

  dispatch(type: string, event: Record<string, unknown>): void {
    if (!("target" in event)) event.target = this;
    if (!("composedPath" in event)) {
      const path: FakeElement[] = [];
      let cur: FakeElement | null = (event.target as FakeElement | null) ?? this;
      while (cur) {
        path.push(cur);
        cur = cur.parentElement;
      }
      event.composedPath = () => path;
    }
    for (const fn of [...(this.listeners.get(type) ?? [])]) {
      fn.call(this, event);
    }
  }

  querySelectorAll(): FakeElement[] {
    return this.children;
  }
}

const g = globalThis as unknown as Record<string, unknown>;

afterEach(() => {
  delete g.document;
  delete g.HTMLElement;
});

function setup(scrimClasses: string[] = ["gp-scrim", "gp-scrim-modal"]) {
  g.HTMLElement = FakeElement;
  const opener = new FakeElement("opener");
  g.document = { activeElement: opener };

  const scrim = new FakeElement("scrim", { classes: scrimClasses });
  const card = new FakeElement("card", { attrs: { tabindex: "-1" } });
  const first = new FakeElement("first");
  const second = new FakeElement("second");
  card.children = [first, second];
  card.parentElement = scrim;
  scrim.children = [card];

  return { opener, scrim, card, first, second };
}

function keyEvent(overrides: Record<string, unknown> = {}) {
  let defaultPrevented = false;
  let propagationStopped = false;
  const event = {
    key: "Escape",
    isComposing: false,
    keyCode: 27,
    get defaultPrevented() {
      return defaultPrevented;
    },
    preventDefault() {
      defaultPrevented = true;
    },
    stopPropagation() {
      propagationStopped = true;
    },
    ...overrides,
  };
  return {
    event,
    wasPrevented: () => defaultPrevented,
    wasStopped: () => propagationStopped,
  };
}

describe("modalShell", () => {
  it("dismisses on Escape, prevents default, and stops propagation", () => {
    const { card } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, { onClose });

    const { event, wasPrevented, wasStopped } = keyEvent();
    card.dispatch("keydown", event);

    expect(onClose).toHaveBeenCalledTimes(1);
    expect(wasPrevented()).toBe(true);
    expect(wasStopped()).toBe(true);
    action.destroy();
  });

  it("ignores Escape during IME composition (isComposing or keyCode 229)", () => {
    const { card } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, { onClose });

    card.dispatch("keydown", keyEvent({ isComposing: true }).event);
    card.dispatch("keydown", keyEvent({ keyCode: 229 }).event);
    card.dispatch("keydown", keyEvent({ key: "Enter" }).event);

    expect(onClose).not.toHaveBeenCalled();
    action.destroy();
  });

  it("ignores Escape when a child handler already called preventDefault()", () => {
    const { card } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, { onClose });

    const { event } = keyEvent();
    event.preventDefault();
    card.dispatch("keydown", event);

    expect(onClose).not.toHaveBeenCalled();
    action.destroy();
  });

  it("blocks Escape and scrim clicks when dismissable is false, and re-enables on update", () => {
    const { card, scrim } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, {
      onClose,
      dismissable: false,
    });

    card.dispatch("keydown", keyEvent().event);
    scrim.dispatch("pointerdown", { target: scrim, currentTarget: scrim });
    scrim.dispatch("click", { target: scrim, currentTarget: scrim });
    expect(onClose).not.toHaveBeenCalled();

    action.update({ onClose, dismissable: true });
    card.dispatch("keydown", keyEvent().event);
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("supports synchronous and async beforeClose cancellation and prevents re-entrancy", async () => {
    const { card } = setup();
    const onClose = vi.fn();
    let resolveGuard!: (allowed: boolean) => void;
    const beforeClose = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveGuard = resolve;
        }),
    );

    const action = modalShell(card as unknown as HTMLElement, {
      onClose,
      beforeClose,
    });

    // Two rapid Escape presses while async guard is in flight only invoke guard once.
    card.dispatch("keydown", keyEvent().event);
    card.dispatch("keydown", keyEvent().event);
    expect(beforeClose).toHaveBeenCalledTimes(1);
    expect(beforeClose).toHaveBeenCalledWith("escape");
    expect(onClose).not.toHaveBeenCalled();

    // Guard cancels dismissal.
    resolveGuard(false);
    await Promise.resolve();
    expect(onClose).not.toHaveBeenCalled();

    // Next attempt approves dismissal.
    beforeClose.mockImplementationOnce(() => Promise.resolve(true));
    card.dispatch("keydown", keyEvent().event);
    await Promise.resolve();
    expect(onClose).toHaveBeenCalledTimes(1);

    // Synchronous false cancels dismissal.
    action.update({ onClose, beforeClose: () => false });
    card.dispatch("keydown", keyEvent().event);
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("ignores scrim clicks when pointerdown began inside the card (drag-out guard)", () => {
    const { card, scrim, first } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, { onClose });

    // Drag selection started inside the card and released on the scrim.
    scrim.dispatch("pointerdown", { target: first, currentTarget: scrim });
    scrim.dispatch("click", { target: scrim, currentTarget: scrim });
    expect(onClose).not.toHaveBeenCalled();

    // Click without prior pointerdown on scrim.
    scrim.dispatch("click", { target: scrim, currentTarget: scrim });
    expect(onClose).not.toHaveBeenCalled();

    // Genuine press-and-release directly on the scrim dismisses.
    scrim.dispatch("pointerdown", { target: scrim, currentTarget: scrim });
    scrim.dispatch("click", { target: scrim, currentTarget: scrim });
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("respects closeOnScrim: false", () => {
    const { card, scrim } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, {
      onClose,
      closeOnScrim: false,
    });

    scrim.dispatch("pointerdown", { target: scrim, currentTarget: scrim });
    scrim.dispatch("click", { target: scrim, currentTarget: scrim });
    expect(onClose).not.toHaveBeenCalled();

    action.destroy();
  });

  it("traps focus on mount, cycles Tab, and restores focus to opener on destroy", () => {
    const { opener, card, first, second } = setup();
    const active = () => (g.document as { activeElement: FakeElement }).activeElement;

    const action = modalShell(card as unknown as HTMLElement, {
      initial: () => second as unknown as HTMLElement,
    });
    expect(active()).toBe(second);

    card.dispatch("keydown", {
      key: "Tab",
      shiftKey: false,
      preventDefault() {},
    });
    expect(active()).toBe(first);

    action.destroy();
    expect(active()).toBe(opener);
  });

  it("contains non-Escape keydown events when containKeys is true", () => {
    const { card } = setup();
    const onClose = vi.fn();
    const action = modalShell(card as unknown as HTMLElement, {
      onClose,
      containKeys: true,
    });

    const find = keyEvent({ key: "f", ctrlKey: true });
    card.dispatch("keydown", find.event);
    expect(find.wasStopped()).toBe(true);
    expect(find.wasPrevented()).toBe(false);
    expect(onClose).not.toHaveBeenCalled();

    // Escape still dismisses normally.
    const esc = keyEvent();
    card.dispatch("keydown", esc.event);
    expect(esc.wasPrevented()).toBe(true);
    expect(esc.wasStopped()).toBe(true);
    expect(onClose).toHaveBeenCalledTimes(1);

    // Default containKeys: false allows non-Escape keys to bubble.
    action.update({ onClose, containKeys: false });
    const bubbling = keyEvent({ key: "f", ctrlKey: true });
    card.dispatch("keydown", bubbling.event);
    expect(bubbling.wasStopped()).toBe(false);

    action.destroy();
  });

  it("is a safe no-op when document is undefined (SSR)", () => {
    const { card } = setup();
    delete g.document;
    const action = modalShell(card as unknown as HTMLElement, { onClose: vi.fn() });
    expect(() => action.update({ dismissable: false })).not.toThrow();
    expect(() => action.destroy()).not.toThrow();
  });
});
