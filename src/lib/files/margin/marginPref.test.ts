// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { createMarginPref, DEFAULT_MARGIN, MARGIN_STORAGE_KEY, parseMarginPref } from "./marginPref";

const storage = (saved: Record<string, string> = {}) => ({
  saved,
  getItem: (key: string) => saved[key] ?? null,
  setItem: (key: string, value: string) => void (saved[key] = value),
});

describe("margin preference", () => {
  it("starts with changes and the overview, and is remembered", () => {
    const disk = storage();
    const first = createMarginPref(disk);
    expect(get(first)).toEqual({ side: "changes", overview: true });
    first.change({ side: "blame-names" });
    first.change({ overview: false });
    expect(get(createMarginPref(disk))).toEqual({ side: "blame-names", overview: false });
  });

  it("falls back part by part for anything it can't read", () => {
    expect(parseMarginPref("{oops")).toEqual(DEFAULT_MARGIN);
    expect(parseMarginPref("null")).toEqual(DEFAULT_MARGIN);
    expect(parseMarginPref('{"side":"everything","overview":false}')).toEqual({ side: "changes", overview: false });
    const broken = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); } };
    const pref = createMarginPref(broken);
    pref.change({ side: "off" });
    expect(get(pref).side).toBe("off");
    expect(MARGIN_STORAGE_KEY).toMatch(/^waylode\.editor\./);
  });
});
