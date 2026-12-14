import { describe, expect, it } from "vitest";
import { createTerminalFocusArbiter, terminalFocusArbiter } from "./terminalFocusArbiter";

describe("terminalFocusArbiter", () => {
  it("starts with terminal ownership and token 0, and increments tokens monotonically on every grant", () => {
    const arbiter = createTerminalFocusArbiter();
    expect(arbiter.getState()).toEqual({
      owner: "terminal",
      tabId: null,
      token: 0,
      reason: "init",
    });

    const first = arbiter.claim("terminal", "tab-1", "tab-select");
    expect(first).toEqual({
      granted: true,
      token: 1,
      owner: "terminal",
      tabId: "tab-1",
      reason: "tab-select",
    });
    expect(arbiter.isCurrent(1)).toBe(true);
    expect(arbiter.canApply(1, "terminal", "tab-1")).toBe(true);

    const second = arbiter.claim("explorer-rail", "tab-1", "explorer-open");
    expect(second.granted).toBe(true);
    expect(second.token).toBe(2);
    expect(arbiter.isCurrent(1)).toBe(false);
    expect(arbiter.canApply(1, "terminal", "tab-1")).toBe(false);
    expect(arbiter.canApply(2, "explorer-rail", "tab-1")).toBe(true);
    expect(arbiter.canApply(2, "terminal")).toBe(false);
    expect(arbiter.canApply(2, "explorer-rail", "tab-2")).toBe(false);
  });

  it("rejects passive focus requests when external, composer, find, explorer-rail, or tab-strip owns focus", () => {
    const protectedOwners = ["external", "composer", "find", "explorer-rail", "tab-strip"] as const;
    for (const owner of protectedOwners) {
      const arbiter = createTerminalFocusArbiter();
      const claimed = arbiter.claim(owner, "tab-1", `enter-${owner}`);
      const passiveTerminal = arbiter.request({
        owner: "terminal",
        tabId: "tab-1",
        mode: "passive",
        reason: "pty-start",
      });
      expect(passiveTerminal.granted, `${owner} blocks passive terminal`).toBe(false);
      expect(passiveTerminal.owner).toBe(owner);
      expect(passiveTerminal.token).toBe(claimed.token);

      const passiveBypass = arbiter.request({
        owner: "bypass-prompt",
        tabId: "tab-1",
        mode: "passive",
        reason: "bypass-prompt",
      });
      expect(passiveBypass.granted, `${owner} blocks passive bypass-prompt`).toBe(false);
      expect(arbiter.getState().owner).toBe(owner);
      expect(arbiter.isCurrent(claimed.token)).toBe(true);
    }
  });

  it("detects external focus from activeElement outside host and declines passive requests", () => {
    const arbiter = createTerminalFocusArbiter();
    const inside = { tagName: "TEXTAREA" };
    const host = { contains: (node: unknown) => node === inside };
    const outsideInput = { tagName: "INPUT" };

    const denied = arbiter.request({
      owner: "terminal",
      tabId: "tab-1",
      mode: "passive",
      reason: "pty-start",
      activeElement: outsideInput,
      host,
    });
    expect(denied.granted).toBe(false);
    expect(denied.owner).toBe("external");
    expect(arbiter.getState().owner).toBe("external");
    expect(arbiter.getState().token).toBe(1);

    // Subsequent passive request while still external does not bump token again.
    const deniedAgain = arbiter.request({
      owner: "bypass-prompt",
      tabId: "tab-1",
      mode: "passive",
      reason: "bypass-prompt",
      activeElement: outsideInput,
      host,
    });
    expect(deniedAgain.granted).toBe(false);
    expect(deniedAgain.token).toBe(1);

    // Explicit user action preempts external ownership.
    const explicit = arbiter.claim("terminal", "tab-1", "tab-click");
    expect(explicit.granted).toBe(true);
    expect(explicit.owner).toBe("terminal");
    expect(explicit.token).toBe(2);

    // Passive request succeeds when activeElement is inside host (or non-editable).
    const allowed = arbiter.request({
      owner: "bypass-prompt",
      tabId: "tab-1",
      mode: "passive",
      reason: "bypass-prompt",
      activeElement: inside,
      host,
    });
    expect(allowed.granted).toBe(true);
    expect(allowed.owner).toBe("bypass-prompt");
    expect(allowed.token).toBe(3);
  });

  it("tracks interactive pane descendants per tab and supports reset", () => {
    const arbiter = createTerminalFocusArbiter();
    expect(arbiter.isOwnedByDescendant("tab-2")).toBe(false);

    arbiter.claim("composer", "tab-2");
    expect(arbiter.isOwnedByDescendant("tab-2")).toBe(true);
    expect(arbiter.isOwnedByDescendant("tab-1")).toBe(false);

    arbiter.claim("find", "tab-2");
    expect(arbiter.isOwnedByDescendant("tab-2")).toBe(true);

    arbiter.claim("bypass-prompt", "tab-2");
    expect(arbiter.isOwnedByDescendant("tab-2")).toBe(true);

    arbiter.claim("terminal", "tab-2");
    expect(arbiter.isOwnedByDescendant("tab-2")).toBe(false);

    arbiter.reset();
    expect(arbiter.getState()).toEqual({
      owner: "terminal",
      tabId: null,
      token: 0,
      reason: "init",
    });
  });

  it("exports a shared singleton arbiter with default reason fallback", () => {
    terminalFocusArbiter.reset();
    const grant = terminalFocusArbiter.request({ owner: "composer" });
    expect(grant.granted).toBe(true);
    expect(grant.reason).toBe("composer");
    expect(grant.tabId).toBeNull();
    terminalFocusArbiter.reset();
  });
});
