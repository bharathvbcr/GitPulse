// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { AdaptiveHost } from "./adaptiveTimer";
import { createSurfaceActivity } from "./surfaceActivity";

function createFakeHost(initialHidden = false) {
  let hidden = initialHidden;
  let nextId = 1;
  const timers = new Map<number, { handler: () => void; ms: number }>();
  const listeners = new Map<string, Set<() => void>>();

  const host: AdaptiveHost = {
    setTimeout(handler, ms) {
      const id = nextId++;
      timers.set(id, { handler, ms });
      return id;
    },
    clearTimeout(handle) {
      timers.delete(handle as number);
    },
    addEventListener(type, listener) {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
    isHidden: () => hidden,
  };

  return {
    host,
    timers,
    listeners,
    setHidden(value: boolean) {
      hidden = value;
      for (const listener of listeners.get("visibilitychange") ?? []) listener();
    },
    fireNext() {
      const first = timers.entries().next();
      if (first.done) return false;
      const [id, entry] = first.value;
      timers.delete(id);
      entry.handler();
      return true;
    },
    listenerCount() {
      let total = 0;
      for (const set of listeners.values()) total += set.size;
      return total;
    },
  };
}

describe("createSurfaceActivity", () => {
  it("reports the bound active state through isActive()", () => {
    let active = false;
    const surface = createSurfaceActivity(() => active);
    expect(surface.isActive()).toBe(false);
    active = true;
    expect(surface.isActive()).toBe(true);
  });

  it("gates derivations so inactive reads return the held value without touching dependencies", () => {
    let active = false;
    let source = 10;
    const touched: string[] = [];
    const surface = createSurfaceActivity(() => (touched.push("active"), active));
    const read = surface.derive(() => {
      touched.push("source");
      return source * 2;
    });

    // First read always computes even when mounted hidden.
    expect(read()).toBe(20);
    touched.length = 0;

    // Updates while hidden do not recompute or touch source.
    source = 25;
    expect(read()).toBe(20);
    expect(touched).toEqual(["active"]);

    // Returning to active recomputes immediately from latest state.
    active = true;
    touched.length = 0;
    expect(read()).toBe(50);
    expect(touched).toEqual(["active", "source"]);
  });

  it("does not arm a timer or tick while the surface is inactive", () => {
    const fake = createFakeHost();
    let ticks = 0;
    const surface = createSurfaceActivity(() => false);

    const stop = surface.createAdaptiveTimer(
      () => {
        ticks += 1;
      },
      30_000,
      { host: fake.host, immediate: true, readLag: () => 0 },
    );

    expect(ticks).toBe(0);
    expect(fake.timers.size).toBe(0);
    expect(fake.listenerCount()).toBe(0);
    stop();
  });

  it("ticks immediately when immediate is true, runs on cadence while active, and stops cleanly", () => {
    const fake = createFakeHost();
    let active = false;
    let now = 100;
    let clock = 100;
    const surface = createSurfaceActivity(() => active);

    // Hidden: no tick, no timer.
    let stop = surface.createAdaptiveTimer(
      () => {
        now = clock;
      },
      30_000,
      { host: fake.host, immediate: true, readLag: () => 0 },
    );
    expect(now).toBe(100);
    expect(fake.timers.size).toBe(0);
    stop();

    // Time passes while hidden, then surface becomes active.
    clock = 250;
    active = true;
    stop = surface.createAdaptiveTimer(
      () => {
        now = clock;
      },
      30_000,
      { host: fake.host, immediate: true, readLag: () => 0 },
    );
    expect(now).toBe(250);
    expect(fake.timers.size).toBe(1);
    expect(fake.listenerCount()).toBe(3);

    // Periodic tick while active.
    clock = 280;
    expect(fake.fireNext()).toBe(true);
    expect(now).toBe(280);
    expect(fake.timers.size).toBe(1);

    // Hiding stops the timer and removes foreground listeners.
    stop();
    expect(fake.timers.size).toBe(0);
    expect(fake.listenerCount()).toBe(0);
  });

  it("handles a null host without throwing and still runs immediate catch-up when active", () => {
    let ticks = 0;
    const surface = createSurfaceActivity(() => true);

    const stopWithoutImmediate = surface.createAdaptiveTimer(() => {
      ticks += 1;
    }, 30_000, { host: null });
    expect(ticks).toBe(0);
    stopWithoutImmediate();

    const stopWithImmediate = surface.createAdaptiveTimer(() => {
      ticks += 1;
    }, 30_000, { host: null, immediate: true });
    expect(ticks).toBe(1);
    stopWithImmediate();
  });

  it("defaults to browserAdaptiveHost() when host is omitted", () => {
    let ticks = 0;
    const surface = createSurfaceActivity(() => true);
    // In Node (no window/document), browserAdaptiveHost() returns null and no-ops safely.
    const stop = surface.createAdaptiveTimer(() => {
      ticks += 1;
    }, 1000);
    expect(ticks).toBe(0);
    stop();
  });
});
