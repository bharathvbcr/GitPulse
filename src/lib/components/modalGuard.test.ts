// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { describe, expect, it, vi } from "vitest";
import { guardedDismiss, modalDismiss } from "./modalGuard";

describe("guardedDismiss", () => {
  it("closes when the modal is idle", () => {
    const onClose = vi.fn();
    guardedDismiss(false, onClose);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("is a no-op while the operation runs — dismiss cannot bypass a disabled Cancel", () => {
    const onClose = vi.fn();
    guardedDismiss(true, onClose);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("tolerates a missing onClose either way", () => {
    expect(() => guardedDismiss(false)).not.toThrow();
    expect(() => guardedDismiss(true)).not.toThrow();
  });
});

describe("modalDismiss", () => {
  const scrim = {} as EventTarget;
  const field = {} as EventTarget;
  const on = (target: EventTarget) => ({ target, currentTarget: scrim });
  const key = (init: { key: string; isComposing?: boolean; keyCode?: number }) => ({
    isComposing: false,
    keyCode: 0,
    ...init,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
  });

  it("closes on a click that began and ended on the scrim, and on no other", () => {
    const close = vi.fn();
    const dismiss = modalDismiss(close);
    // Text selected in a field and released over the scrim: the browser
    // reports a click on the scrim, their common ancestor.
    dismiss.onpointerdown(on(field));
    dismiss.onclick(on(scrim));
    dismiss.onpointerdown(on(scrim));
    dismiss.onclick(on(field));
    dismiss.onclick(on(scrim));
    expect(close).not.toHaveBeenCalled();
    dismiss.onpointerdown(on(scrim));
    dismiss.onclick(on(scrim));
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("closes on Escape and keeps it from the modal behind", () => {
    const close = vi.fn();
    const escape = key({ key: "Escape" });
    modalDismiss(close).onkeydown(escape);
    expect(close).toHaveBeenCalledTimes(1);
    expect(escape.stopPropagation).toHaveBeenCalled();
  });

  it("leaves an IME's Escape and every other key alone", () => {
    const close = vi.fn();
    for (const event of [key({ key: "Escape", isComposing: true }), key({ key: "Escape", keyCode: 229 }), key({ key: "Enter" })]) {
      modalDismiss(close).onkeydown(event);
      expect(event.stopPropagation).not.toHaveBeenCalled();
    }
    expect(close).not.toHaveBeenCalled();
  });
});

describe("hand-rolled modals hear Escape and the scrim", () => {
  const read = (name: string) => readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");

  it.each([
    ["PolicyActivity", "modalDismiss(closeGrantModal)"],
    ["forge/ForgeImportModal", "modalDismiss(() => guardedDismiss(busy, onClose))"],
    ["settings/WorkspaceImportModal", "modalDismiss(() => onClose?.())"],
  ])("%s uses the shared handlers", (name, owner) => {
    const source = read(name);
    expect(source).toContain(owner);
    for (const handler of ["onpointerdown", "onclick", "onkeydown"]) {
      expect(source).toContain(`${handler}={dismiss.${handler}}`);
    }
    const { warnings } = compile(source, { generate: "client", filename: `${name}.svelte` });
    expect(warnings).toEqual([]);
  });

  it("does not drop a capability grant that is being sent", () => {
    expect(read("PolicyActivity")).toContain("guardedDismiss(grantSubmitting, () => (grantModalOpen = false))");
  });

  it.each(["CloneModal", "RebaseModal"])("%s ignores the Escape that cancels an IME candidate", (name) => {
    const source = read(name);
    expect(source).toContain("onkeydown={(e) => isDialogEscape(e) && requestClose()}");
    expect(source).not.toContain('=== "Escape"');
  });
});

describe("every modal with an in-flight operation uses this owner", () => {
  it("is the single implementation of the rule, not a third copy", () => {
    // The helper documented the rule and had no callers; both modals carried
    // their own inline copy of it. A rule with two implementations is a rule
    // that will drift.
    const read = (name: string) =>
      readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");
    for (const [name, busy] of [
      ["CloneModal", "isCloning"],
      ["RebaseModal", "isExecuting"],
    ] as const) {
      const source = read(name);
      expect(source).toContain("guardedDismiss");
      expect(source).toContain(`guardedDismiss(${busy}, onClose)`);
      // The inline shape this replaced.
      expect(source).not.toContain(`if (${busy}) return;\n    onClose?.();`);
    }
  });
});
