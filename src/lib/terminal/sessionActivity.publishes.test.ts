// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

  it("a structural subscriber is not re-run by output ticks, a plain one is", () => {
    let now = 10_000;
    const activity = createSessionActivity(() => now);
    activity.input("term-1", "a");
    let structural = 0;
    let plain = 0;
    const stopA = activity.subscribeStructural(() => { structural++; });
    const stopB = activity.subscribe(() => { plain++; });
    const structuralBase = structural;
    const plainBase = plain;
    for (let second = 0; second < 10; second++) {
      for (let i = 0; i < 20; i++) activity.output("term-1");
      now += ACTIVITY_PUBLISH_MS;
      vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    }
    expect(structural - structuralBase).toBe(0);
    expect(plain - plainBase).toBeGreaterThanOrEqual(9);
    stopA();
    stopB();
  });

  it("a structural subscriber still hears a title change, an ask and a new session", () => {
    let now = 10_000;
    const activity = createSessionActivity(() => now);
    activity.output("term-1");
    let structural = 0;
    const stop = activity.subscribeStructural(() => { structural++; });
    const base = structural;
    now += ACTIVITY_PUBLISH_MS;
    activity.title("term-1", "npm run dev");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(structural - base).toBe(1);
    now += ACTIVITY_PUBLISH_MS;
    activity.output("term-2");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(structural - base).toBe(2);
    stop();
  });
});
