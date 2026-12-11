import { afterEach, describe, expect, it, vi } from "vitest";
import { isBackdropHit, nativeDialog } from "./nativeDialog";

class FakeDialog {
  open = false;
  isConnected = true;
  attrs = new Map<string, string>();
  listeners = new Map<string, Array<(e: unknown) => void>>();
  children: FakeDialog[] = [];
  rect = { left: 100, right: 500, top: 100, bottom: 400, width: 400, height: 300 };
  showModalCalls = 0;
  showCalls = 0;
  closeCalls = 0;

  constructor(readonly name = "dialog", attrs: Record<string, string> = {}) {
    for (const [k, v] of Object.entries(attrs)) this.attrs.set(k, v);
  }
  showModal() {
    this.open = true;
    this.showModalCalls += 1;
  }
  show() {
    this.open = true;
    this.showCalls += 1;
  }
  close() {
    this.open = false;
    this.closeCalls += 1;
  }
  getAttribute(n: string) {
    return this.attrs.get(n) ?? null;
  }
  hasAttribute(n: string) {
    return this.attrs.has(n);
  }
  getBoundingClientRect() {
    return this.rect as DOMRect;
  }
  contains(other: unknown) {
    return other === this || this.children.includes(other as FakeDialog);
  }
  focus() {
    (globalThis as unknown as { document: { activeElement: unknown } }).document.activeElement = this;
  }
  addEventListener(type: string, fn: (e: unknown) => void) {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
  }
  removeEventListener(type: string, fn: (e: unknown) => void) {
    const list = this.listeners.get(type) ?? [];
    this.listeners.set(
      type,
      list.filter((entry) => entry !== fn),
    );
  }
  dispatch(type: string, event: Record<string, unknown>) {
    for (const fn of this.listeners.get(type) ?? []) fn(event);
  }
  querySelectorAll() {
    return this.children;
  }
}

const g = globalThis as unknown as Record<string, unknown>;

afterEach(() => {
  delete g.document;
  delete g.HTMLElement;
});

function setup() {
  g.HTMLElement = FakeDialog;
  const opener = new FakeDialog("opener");
  g.document = { activeElement: opener };
  const dialog = new FakeDialog("dialog", { tabindex: "-1" });
  const field = new FakeDialog("field");
  dialog.children = [field];
  return { opener, dialog, field };
}

describe("nativeDialog", () => {
  it("opens via showModal() on mount and closes via close() on destroy", () => {
    const { dialog, opener, field } = setup();
    const action = nativeDialog(dialog as unknown as HTMLDialogElement, {
      initialFocus: () => field as unknown as HTMLElement,
    });
    expect(dialog.open).toBe(true);
    expect(dialog.showModalCalls).toBe(1);
    expect((g.document as { activeElement: unknown }).activeElement).toBe(field);

    action.destroy();
    expect(dialog.open).toBe(false);
    expect(dialog.closeCalls).toBe(1);
    expect((g.document as { activeElement: unknown }).activeElement).toBe(opener);
  });

  it("handles the native cancel event and respects dismissable={false}", () => {
    const { dialog } = setup();
    const onDismiss = vi.fn();
    const action = nativeDialog(dialog as unknown as HTMLDialogElement, {
      dismissable: false,
      onDismiss,
    });
    const preventDefault = vi.fn();
    dialog.dispatch("cancel", { preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
    expect(onDismiss).not.toHaveBeenCalled();

    action.update({ dismissable: true, onDismiss });
    dialog.dispatch("cancel", { preventDefault });
    expect(onDismiss).toHaveBeenCalledTimes(1);
    action.destroy();
  });

  it("dismisses on backdrop click only when the press began on the backdrop", () => {
    const { dialog, field } = setup();
    const onDismiss = vi.fn();
    const action = nativeDialog(dialog as unknown as HTMLDialogElement, { onDismiss });

    // Drag from inside the dialog out to the backdrop: must NOT dismiss.
    dialog.dispatch("pointerdown", { target: field, clientX: 200, clientY: 200 });
    dialog.dispatch("click", { target: dialog, clientX: 10, clientY: 10 });
    expect(onDismiss).not.toHaveBeenCalled();

    // Press and release on the backdrop: dismisses.
    dialog.dispatch("pointerdown", { target: dialog, clientX: 10, clientY: 10 });
    dialog.dispatch("click", { target: dialog, clientX: 10, clientY: 10 });
    expect(onDismiss).toHaveBeenCalledTimes(1);
    action.destroy();
  });

  it("supports switching between modal showModal() and non-modal show()", () => {
    const { dialog } = setup();
    const action = nativeDialog(dialog as unknown as HTMLDialogElement, { modal: false });
    expect(dialog.showCalls).toBe(1);
    expect(dialog.showModalCalls).toBe(0);

    action.update({ modal: true });
    expect(dialog.closeCalls).toBe(1);
    expect(dialog.showModalCalls).toBe(1);
    action.destroy();
  });

  it("skips focus restoration when restoreFocus is false", () => {
    const { dialog, field } = setup();
    const action = nativeDialog(dialog as unknown as HTMLDialogElement, {
      initialFocus: () => field as unknown as HTMLElement,
      restoreFocus: false,
    });
    action.destroy();
    expect((g.document as { activeElement: unknown }).activeElement).toBe(field);
  });

  it("detects backdrop hits accurately by bounding rect", () => {
    const { dialog, field } = setup();
    expect(isBackdropHit(dialog as unknown as HTMLElement, { target: field as unknown as EventTarget, clientX: 10, clientY: 10 })).toBe(false);
    expect(isBackdropHit(dialog as unknown as HTMLElement, { target: dialog as unknown as EventTarget, clientX: 200, clientY: 200 })).toBe(false);
    expect(isBackdropHit(dialog as unknown as HTMLElement, { target: dialog as unknown as EventTarget, clientX: 10, clientY: 10 })).toBe(true);
  });
});
