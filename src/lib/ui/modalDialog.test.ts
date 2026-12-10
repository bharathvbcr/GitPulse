import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { modalDialog } from "./modalDialog";

type Listener = (event: Record<string, unknown>) => void;

class FakeElement {
  listeners = new Map<string, Set<Listener>>();

  addEventListener(type: string, fn: Listener) {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(fn);
  }

  removeEventListener(type: string, fn: Listener) {
    this.listeners.get(type)?.delete(fn);
  }

  dispatch(type: string, event: Record<string, unknown>) {
    for (const fn of this.listeners.get(type) ?? []) {
      fn(event);
    }
  }
}

function keyEvent(overrides: Record<string, unknown> = {}) {
  return {
    key: "Escape",
    isComposing: false,
    keyCode: 27,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
    ...overrides,
  };
}

describe("modalDialog action", () => {
  it("dismisses on a plain Escape and prevents/stops propagation", () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(scrim as unknown as HTMLElement, { onClose });

    const ev = keyEvent();
    scrim.dispatch("keydown", ev);

    expect(onClose).toHaveBeenCalledTimes(1);
    expect(ev.preventDefault).toHaveBeenCalledTimes(1);
    expect(ev.stopPropagation).toHaveBeenCalledTimes(1);
    action.destroy();
  });

  it("ignores Escape during IME composition (isComposing or keyCode 229)", () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(scrim as unknown as HTMLElement, { onClose });

    const composing = keyEvent({ isComposing: true });
    scrim.dispatch("keydown", composing);
    expect(onClose).not.toHaveBeenCalled();
    expect(composing.preventDefault).not.toHaveBeenCalled();

    const webkitIme = keyEvent({ keyCode: 229 });
    scrim.dispatch("keydown", webkitIme);
    expect(onClose).not.toHaveBeenCalled();
    expect(webkitIme.preventDefault).not.toHaveBeenCalled();

    action.destroy();
  });

  it("dismisses on scrim click only when pointerdown started on the scrim", () => {
    const scrim = new FakeElement();
    const card = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(scrim as unknown as HTMLElement, { onClose });

    // Drag-out: pointerdown inside card, click ends on scrim -> must NOT close.
    scrim.dispatch("pointerdown", { target: card });
    scrim.dispatch("click", { target: scrim });
    expect(onClose).not.toHaveBeenCalled();

    // Drag-in: pointerdown on scrim, click ends on card -> must NOT close.
    scrim.dispatch("pointerdown", { target: scrim });
    scrim.dispatch("click", { target: card });
    expect(onClose).not.toHaveBeenCalled();

    // Click without prior pointerdown on scrim -> must NOT close.
    scrim.dispatch("click", { target: scrim });
    expect(onClose).not.toHaveBeenCalled();

    // True scrim click: pointerdown and click both on scrim -> closes.
    scrim.dispatch("pointerdown", { target: scrim });
    scrim.dispatch("click", { target: scrim });
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("ignores scrim clicks when dismissOnScrim is false while still handling Escape", () => {
    const dialog = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(dialog as unknown as HTMLElement, { onClose, dismissOnScrim: false });

    dialog.dispatch("pointerdown", { target: dialog });
    dialog.dispatch("click", { target: dialog });
    expect(onClose).not.toHaveBeenCalled();

    dialog.dispatch("keydown", keyEvent());
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("blocks Escape and scrim click while busy and respects update()", () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(scrim as unknown as HTMLElement, { onClose, busy: true });

    scrim.dispatch("keydown", keyEvent());
    scrim.dispatch("pointerdown", { target: scrim });
    scrim.dispatch("click", { target: scrim });
    expect(onClose).not.toHaveBeenCalled();

    action.update({ onClose, busy: false });
    scrim.dispatch("keydown", keyEvent());
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("supports synchronous and asynchronous canClose guards", async () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    let allow = false;
    const action = modalDialog(scrim as unknown as HTMLElement, {
      onClose,
      canClose: () => allow,
    });

    scrim.dispatch("keydown", keyEvent());
    expect(onClose).not.toHaveBeenCalled();

    allow = true;
    scrim.dispatch("keydown", keyEvent());
    expect(onClose).toHaveBeenCalledTimes(1);

    // Async guard resolving false, then true.
    let resolveGuard!: (value: boolean) => void;
    action.update({
      onClose,
      canClose: () => new Promise<boolean>((resolve) => { resolveGuard = resolve; }),
    });

    scrim.dispatch("keydown", keyEvent());
    // Second Escape while confirmation is pending is ignored.
    scrim.dispatch("keydown", keyEvent());
    resolveGuard(false);
    await Promise.resolve();
    expect(onClose).toHaveBeenCalledTimes(1);

    scrim.dispatch("keydown", keyEvent());
    resolveGuard(true);
    await Promise.resolve();
    expect(onClose).toHaveBeenCalledTimes(2);

    action.destroy();
  });

  it("runs beforeKeydown hook and skips Escape when it returns true", () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    const beforeKeydown = vi.fn((e: KeyboardEvent) => {
      if ((e as unknown as { metaKey?: boolean }).metaKey && e.key === "f") {
        e.preventDefault();
        return true;
      }
      return false;
    });
    const action = modalDialog(scrim as unknown as HTMLElement, {
      onClose,
      beforeKeydown,
      stopPropagation: true,
    });

    const cmdF = keyEvent({ key: "f", metaKey: true });
    scrim.dispatch("keydown", cmdF);
    expect(beforeKeydown).toHaveBeenCalledTimes(1);
    expect(cmdF.preventDefault).toHaveBeenCalledTimes(1);
    expect(cmdF.stopPropagation).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();

    scrim.dispatch("keydown", keyEvent());
    expect(onClose).toHaveBeenCalledTimes(1);

    action.destroy();
  });

  it("detaches all listeners on destroy", () => {
    const scrim = new FakeElement();
    const onClose = vi.fn();
    const action = modalDialog(scrim as unknown as HTMLElement, { onClose });
    action.destroy();

    scrim.dispatch("keydown", keyEvent());
    scrim.dispatch("pointerdown", { target: scrim });
    scrim.dispatch("click", { target: scrim });
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe("modal migration contract", () => {
  const componentsDir = join(dirname(fileURLToPath(import.meta.url)), "../components");
  const readComponent = (rel: string) => readFileSync(join(componentsDir, rel), "utf8");

  it.each([
    "CloneModal.svelte",
    "PromptModal.svelte",
    "MergeBranchDialog.svelte",
    "RebaseModal.svelte",
    "TaskActionDialog.svelte",
    "TaskMergeDialog.svelte",
    "PolicyActivity.svelte",
  ])("migrates %s onto shared Dialog.svelte without gp-section-edge", (rel) => {
    const src = readComponent(rel);
    expect(src).toContain('import Dialog from "./Dialog.svelte"');
    expect(src).toContain("<Dialog");
    expect(src).not.toContain("gp-section-edge");
  });

  it.each([
    "BranchCleanupModal.svelte",
    "DiagnosticsModal.svelte",
    "SettingsModal.svelte",
    "ShortcutsModal.svelte",
    "CrashReportDialog.svelte",
    "forge/ForgeImportModal.svelte",
    "settings/WorkspaceImportModal.svelte",
    "onboarding/SetupWizard.svelte",
    "QuickEnhanceSheet.svelte",
    "TaskHandoffSheet.svelte",
    "CommandPalette.svelte",
    "NativeNotificationBridgeView.svelte",
  ])("wires use:modalDialog into %s", (rel) => {
    const src = readComponent(rel);
    expect(src).toContain("use:modalDialog");
  });
});
