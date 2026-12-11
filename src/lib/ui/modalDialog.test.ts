import { describe, expect, it, vi } from "vitest";
import { nativeModalDialog } from "./modalDialog";

function fakeDialog() {
  const listeners = new Map<string, Set<EventListener>>();
  const node = {
    open: false,
    showModal: vi.fn(function (this: { open: boolean }) {
      this.open = true;
    }),
    close: vi.fn(function (this: { open: boolean }) {
      this.open = false;
    }),
    addEventListener(type: string, fn: EventListener) {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(fn);
    },
    removeEventListener(type: string, fn: EventListener) {
      listeners.get(type)?.delete(fn);
    },
    dispatch(type: string) {
      const event = { type, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
      for (const fn of listeners.get(type) ?? []) {
        fn(event as unknown as Event);
      }
      return event;
    },
  };
  return node;
}

describe("nativeModalDialog", () => {
  it("opens via showModal() on mount and closes via close() on destroy", () => {
    const dialog = fakeDialog();
    const action = nativeModalDialog(dialog as unknown as HTMLDialogElement);
    expect(dialog.showModal).toHaveBeenCalledTimes(1);
    expect(dialog.open).toBe(true);

    action.destroy();
    expect(dialog.close).toHaveBeenCalledTimes(1);
    expect(dialog.open).toBe(false);
  });

  it("intercepts cancel and invokes onCancel when dismissable", () => {
    const dialog = fakeDialog();
    const onCancel = vi.fn();
    const action = nativeModalDialog(dialog as unknown as HTMLDialogElement, {
      dismissable: true,
      onCancel,
    });

    const event = dialog.dispatch("cancel");
    expect(event.defaultPrevented).toBe(true);
    expect(onCancel).toHaveBeenCalledTimes(1);
    action.destroy();
  });

  it("blocks cancel when dismissable is false", () => {
    const dialog = fakeDialog();
    const onCancel = vi.fn();
    const action = nativeModalDialog(dialog as unknown as HTMLDialogElement, {
      dismissable: false,
      onCancel,
    });

    const event = dialog.dispatch("cancel");
    expect(event.defaultPrevented).toBe(true);
    expect(onCancel).not.toHaveBeenCalled();

    action.update({ dismissable: true, onCancel });
    dialog.dispatch("cancel");
    expect(onCancel).toHaveBeenCalledTimes(1);
    action.destroy();
  });

  it("ignores cancel while an IME composition is active", () => {
    const dialog = fakeDialog();
    const onCancel = vi.fn();
    const action = nativeModalDialog(dialog as unknown as HTMLDialogElement, {
      dismissable: true,
      onCancel,
    });

    dialog.dispatch("compositionstart");
    const duringIme = dialog.dispatch("cancel");
    expect(duringIme.defaultPrevented).toBe(true);
    expect(onCancel).not.toHaveBeenCalled();

    dialog.dispatch("compositionend");
    dialog.dispatch("cancel");
    expect(onCancel).toHaveBeenCalledTimes(1);
    action.destroy();
  });
});
