import { describe, expect, it, vi } from "vitest";
import { dispatchWaylodeEvent, onWaylodeEvent, WAYLODE_EVENTS } from "./windowEvents";

describe("windowEvents", () => {
  it("defines canonical waylode:* event names", () => {
    expect(WAYLODE_EVENTS).toEqual({
      diagnostics: "waylode:diagnostics",
      shortcuts: "waylode:shortcuts",
      settings: "waylode:settings",
      branchCleanup: "waylode:branch-cleanup",
    });
  });

  it("dispatches and listens on an explicit EventTarget and cleans up on unsubscribe", () => {
    const target = new EventTarget();
    const handler = vi.fn();
    const unsubscribe = onWaylodeEvent(WAYLODE_EVENTS.settings, handler, target);

    dispatchWaylodeEvent(WAYLODE_EVENTS.settings, target);
    expect(handler).toHaveBeenCalledTimes(1);
    expect(handler.mock.calls[0]?.[0]?.type).toBe("waylode:settings");

    unsubscribe();
    dispatchWaylodeEvent(WAYLODE_EVENTS.settings, target);
    expect(handler).toHaveBeenCalledTimes(1);
  });

  it("no-ops safely when no target is available", () => {
    const handler = vi.fn();
    const unsubscribe = onWaylodeEvent(WAYLODE_EVENTS.diagnostics, handler, null);
    expect(() => dispatchWaylodeEvent(WAYLODE_EVENTS.diagnostics, null)).not.toThrow();
    expect(() => unsubscribe()).not.toThrow();
    expect(handler).not.toHaveBeenCalled();
  });
});
