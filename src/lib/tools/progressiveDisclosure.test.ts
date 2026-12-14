import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  createProgressiveDisclosure,
  DISCLOSURE_TIPS,
} from "./progressiveDisclosure";

describe("progressiveDisclosure scheduler", () => {
  it("starts with zero active tips on a clean launch", () => {
    const dismissed = new Set<string>();
    const scheduler = createProgressiveDisclosure({
      isDismissed: (key) => dismissed.has(key),
      markDismissed: (key) => dismissed.add(key),
    });
    expect(get(scheduler).activeTip).toBeNull();
  });

  it("shows at most one contextual tip at a time and never stacks simultaneous tips", () => {
    const dismissed = new Set<string>();
    const scheduler = createProgressiveDisclosure({
      isDismissed: (key) => dismissed.has(key),
      markDismissed: (key) => dismissed.add(key),
    });

    expect(scheduler.triggerMilestone("multi-repo-fleet")).toBe(true);
    expect(get(scheduler).activeTip?.id).toBe("multi-repo-fleet");

    // A second milestone while the first is still visible must not stack or replace it.
    expect(scheduler.triggerMilestone("terminal-agents")).toBe(false);
    expect(get(scheduler).activeTip?.id).toBe("multi-repo-fleet");

    // Once dismissed, the next milestone can show.
    scheduler.dismiss();
    expect(get(scheduler).activeTip).toBeNull();
    expect(scheduler.triggerMilestone("terminal-agents")).toBe(true);
    expect(get(scheduler).activeTip?.id).toBe("terminal-agents");
  });

  it("permanently respects dismissal state and never reappears after dismissal", () => {
    const dismissed = new Set<string>();
    const make = () =>
      createProgressiveDisclosure({
        isDismissed: (key) => dismissed.has(key),
        markDismissed: (key) => dismissed.add(key),
      });

    const session1 = make();
    expect(session1.triggerMilestone("tools-setup")).toBe(true);
    session1.dismiss();
    expect(dismissed.has(DISCLOSURE_TIPS["tools-setup"].storageKey)).toBe(true);
    expect(session1.triggerMilestone("tools-setup")).toBe(false);

    // Even in a brand new session, the dismissed tip stays permanently suppressed.
    const session2 = make();
    expect(session2.triggerMilestone("tools-setup")).toBe(false);
    expect(get(session2).activeTip).toBeNull();
  });

  it("suppresses tips while another modal or walkthrough is active", () => {
    let suppressed = true;
    const scheduler = createProgressiveDisclosure({
      isDismissed: () => false,
      markDismissed: () => {},
      isSuppressed: () => suppressed,
    });

    expect(scheduler.triggerMilestone("coach-palette")).toBe(false);
    expect(get(scheduler).activeTip).toBeNull();

    suppressed = false;
    expect(scheduler.triggerMilestone("coach-palette")).toBe(true);
    expect(get(scheduler).activeTip?.id).toBe("coach-palette");
  });

  it("shows each milestone at most once per session even if cleared without permanent dismissal", () => {
    const scheduler = createProgressiveDisclosure({
      isDismissed: () => false,
      markDismissed: () => {},
    });

    expect(scheduler.triggerMilestone("multi-repo-fleet")).toBe(true);
    scheduler.clearActive();
    expect(get(scheduler).activeTip).toBeNull();
    expect(scheduler.triggerMilestone("multi-repo-fleet")).toBe(false);
  });
});
