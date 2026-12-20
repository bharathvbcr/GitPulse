// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const KEY = "gitpulse_interface_prefs";

/** A fresh store module reading `stored` from a stand-in localStorage. */
async function storeWith(stored: unknown) {
  const data = new Map<string, string>();
  if (stored !== undefined) data.set(KEY, JSON.stringify(stored));
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
    removeItem: (key: string) => void data.delete(key),
  };
  vi.stubGlobal("window", { localStorage: storage, addEventListener: () => undefined });
  vi.resetModules();
  const { interfaceStore } = await import("./interfaceStore");
  return { interfaceStore, data };
}

afterEach(() => vi.unstubAllGlobals());

describe("the crash report offer setting", () => {
  it("is on for a fresh install and for settings saved before it existed", async () => {
    expect(get((await storeWith(undefined)).interfaceStore).offerCrashReports).toBe(true);
    expect(get((await storeWith({ zenMode: false })).interfaceStore).offerCrashReports).toBe(true);
  });

  it("is turned off only by an explicit false, never by a malformed value", async () => {
    expect(get((await storeWith({ offerCrashReports: false })).interfaceStore).offerCrashReports).toBe(false);
    for (const junk of ["false", 0, null, "no"]) {
      expect(get((await storeWith({ offerCrashReports: junk })).interfaceStore).offerCrashReports).toBe(true);
    }
  });

  it("is saved when it is switched off and saved for the next load", async () => {
    const { interfaceStore, data } = await storeWith(undefined);
    vi.useFakeTimers();
    try {
      interfaceStore.setOfferCrashReports(false);
      expect(get(interfaceStore).offerCrashReports).toBe(false);
      vi.advanceTimersByTime(1000);
    } finally {
      vi.useRealTimers();
    }
    expect(JSON.parse(data.get(KEY) ?? "{}").offerCrashReports).toBe(false);
  });
});
