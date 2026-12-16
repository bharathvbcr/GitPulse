import { describe, expect, it } from "vitest";
import { createDoubleEscGuard, DOUBLE_ESC_WINDOW_MS, type DoubleEscContext } from "./composerInput";

function idleEmptyCtx(overrides: Partial<DoubleEscContext> = {}): DoubleEscContext {
  return {
    key: "Escape",
    disabled: false,
    working: false,
    draft: "",
    attachmentCount: 0,
    hasActiveTrigger: false,
    hasPendingHandoff: false,
    pendingApprovals: 0,
    hasOpenDialog: false,
    ...overrides,
  };
}

describe("createDoubleEscGuard", () => {
  it("opens Checkpoints on two Escape presses within the window when composer is empty and idle", () => {
    const guard = createDoubleEscGuard(DOUBLE_ESC_WINDOW_MS);
    expect(guard.handleKeydown(idleEmptyCtx(), 1000)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx(), 1250)).toBe(true);
    // Consumed: a third immediate Escape arms fresh instead of re-triggering.
    expect(guard.handleKeydown(idleEmptyCtx(), 1300)).toBe(false);
  });

  it("does not trigger when the second Escape falls outside the window", () => {
    const guard = createDoubleEscGuard(400);
    expect(guard.handleKeydown(idleEmptyCtx(), 1000)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx(), 1500)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx(), 1700)).toBe(true);
  });

  it("refuses to trigger when draft is non-empty, attachments exist, or a menu/dialog/approval is open", () => {
    const cases: Partial<DoubleEscContext>[] = [
      { draft: "fix auth" },
      { attachmentCount: 1 },
      { hasActiveTrigger: true },
      { hasPendingHandoff: true },
      { pendingApprovals: 1 },
      { hasOpenDialog: true },
      { working: true },
      { disabled: true },
      { shiftKey: true },
    ];
    for (const overrides of cases) {
      const guard = createDoubleEscGuard();
      expect(guard.handleKeydown(idleEmptyCtx(overrides), 1000)).toBe(false);
      expect(guard.handleKeydown(idleEmptyCtx(overrides), 1100)).toBe(false);
    }
  });

  it("resets an armed Escape when another key is pressed in between", () => {
    const guard = createDoubleEscGuard();
    expect(guard.handleKeydown(idleEmptyCtx(), 1000)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx({ key: "a" }), 1050)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx(), 1100)).toBe(false);
    expect(guard.handleKeydown(idleEmptyCtx(), 1200)).toBe(true);
  });
});
