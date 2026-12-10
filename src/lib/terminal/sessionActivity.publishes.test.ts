import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ACTIVITY_PUBLISH_MS, createSessionActivity } from "./sessionActivity";

describe("what a keystroke and a second of output cost subscribers", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("publishes the first keystroke (dirtyPrompt flips) and no later one", () => {
    let now = 1_000;
    const activity = createSessionActivity(() => now);
    let publishes = 0;
    const stop = activity.subscribe(() => { publishes++; });
    const base = publishes; // the subscribe call itself
    for (let i = 0; i < 50; i++) {
      now += 30;
      activity.input("term-1", "a");
    }
    expect(publishes - base).toBe(1);
    stop();
  });

  it("still publishes when a keystroke answers a standing ask", () => {
    let now = 1_000;
    const activity = createSessionActivity(() => now);
    activity.input("term-1", "a");
    activity.announce({ session: "term-1", channel: "hook", event: "permission_prompt", detail: null, age_ms: 0 });
    let publishes = 0;
    const stop = activity.subscribe(() => { publishes++; });
    const base = publishes;
    now += 50;
    expect(activity.input("term-1", "y")).toBe(true);
    expect(publishes - base).toBe(1);
    stop();
  });

  it("keeps lastInputAt current in the entry even when it publishes nothing", () => {
    let now = 1_000;
    const activity = createSessionActivity(() => now);
    activity.input("term-1", "a");
    now = 5_000;
    activity.input("term-1", "b");
    now = 9_000;
    activity.output("term-1");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS * 2);
    let seen: number | null | undefined;
    const stop = activity.subscribe((map) => { seen = map.get("term-1")?.lastInputAt; });
    stop();
    expect(seen).toBe(5_000);
  });

  it("neither subscribe nor subscribeStructural is re-run by output ticks, while subscribeOutput and getLastOutputAt report them", () => {
    let now = 10_000;
    const activity = createSessionActivity(() => now);
    activity.input("term-1", "a");
    let structural = 0;
    let plain = 0;
    const outputSeen: Array<number | null> = [];
    const otherSeen: Array<number | null> = [];
    const stopA = activity.subscribeStructural(() => { structural++; });
    const stopB = activity.subscribe(() => { plain++; });
    const stopC = activity.subscribeOutput("term-1", (ts) => { outputSeen.push(ts); });
    const stopD = activity.subscribeOutput("term-other", (ts) => { otherSeen.push(ts); });
    const structuralBase = structural;
    const plainBase = plain;
    expect(outputSeen).toEqual([null]);
    expect(otherSeen).toEqual([null]);
    for (let second = 0; second < 10; second++) {
      for (let i = 0; i < 20; i++) {
        now += 10;
        activity.output("term-1");
        expect(activity.getLastOutputAt("term-1")).toBe(now);
      }
      now += ACTIVITY_PUBLISH_MS - 200;
      vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    }
    expect(structural - structuralBase).toBe(0);
    expect(plain - plainBase).toBe(0);
    expect(outputSeen.length - 1).toBeGreaterThanOrEqual(9);
    expect(outputSeen[outputSeen.length - 1]).toBe(activity.getLastOutputAt("term-1"));
    expect(otherSeen).toEqual([null]);
    stopA();
    stopB();
    stopC();
    stopD();
  });

  it("subscribeOutput stops notifying after unsubscribe and emits null when a session is forgotten", () => {
    let now = 20_000;
    const activity = createSessionActivity(() => now);
    const seen: Array<number | null> = [];
    const stop = activity.subscribeOutput("term-1", (ts) => { seen.push(ts); });
    expect(seen).toEqual([null]);

    now += 100;
    activity.output("term-1");
    expect(seen).toEqual([null, 20_100]);

    activity.forget("term-1");
    expect(activity.getLastOutputAt("term-1")).toBeNull();
    expect(seen).toEqual([null, 20_100, null]);

    stop();
    now += ACTIVITY_PUBLISH_MS;
    activity.output("term-1");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(seen).toEqual([null, 20_100, null]);
  });

  it("subscribe and subscribeStructural still hear a title change, an ask and a new session", () => {
    let now = 10_000;
    const activity = createSessionActivity(() => now);
    activity.output("term-1");
    let structural = 0;
    let plain = 0;
    const stopA = activity.subscribeStructural(() => { structural++; });
    const stopB = activity.subscribe(() => { plain++; });
    const structuralBase = structural;
    const plainBase = plain;
    now += ACTIVITY_PUBLISH_MS;
    activity.title("term-1", "npm run dev");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(structural - structuralBase).toBe(1);
    expect(plain - plainBase).toBe(1);
    now += ACTIVITY_PUBLISH_MS;
    activity.output("term-2");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(structural - structuralBase).toBe(2);
    expect(plain - plainBase).toBe(2);
    stopA();
    stopB();
  });
});
