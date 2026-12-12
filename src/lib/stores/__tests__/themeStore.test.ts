import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  createThemeStore,
  msUntilNextScheduleBoundary,
  parseScheduleMinutes,
  resolveScheduledTheme,
  sanitizeThemeSchedule,
  themeStore,
} from "../themeStore";

describe("themeStore", () => {
  afterEach(() => {
    vi.useRealTimers();
    themeStore.setPreference("system");
  });

  it("publishes preference changes even when the resolved color is unchanged", () => {
    themeStore.setPreference("system");
    const resolved = get(themeStore);
    const seen: string[] = [];
    const stop = themeStore.preferenceState.subscribe((value) => seen.push(value));
    themeStore.setPreference(resolved);
    expect(get(themeStore)).toBe(resolved);
    expect(seen).toEqual(["system", resolved]);
    stop();
  });
  it("toggles theme between dark and light", () => {
    themeStore.setTheme("dark");
    expect(get(themeStore)).toBe("dark");

    themeStore.toggle();
    expect(get(themeStore)).toBe("light");

    themeStore.toggle();
    expect(get(themeStore)).toBe("dark");
  });

  it("sets specific theme", () => {
    themeStore.setTheme("light");
    expect(get(themeStore)).toBe("light");
    themeStore.setTheme("dark");
    expect(get(themeStore)).toBe("dark");
  });

  it("follows an explicit system preference", () => {
    themeStore.setPreference("system");
    expect(["dark", "light"]).toContain(get(themeStore));
    expect(themeStore.preference()).toBe("system");
  });

  it("parses and sanitizes HH:MM schedule boundaries", () => {
    expect(parseScheduleMinutes("07:00")).toBe(420);
    expect(parseScheduleMinutes("19:30")).toBe(1170);
    expect(parseScheduleMinutes("24:00")).toBeNull();
    expect(parseScheduleMinutes("invalid")).toBeNull();
    expect(sanitizeThemeSchedule({ dayStart: "06:30", nightStart: "20:15" })).toEqual({
      dayStart: "06:30",
      nightStart: "20:15",
    });
    expect(sanitizeThemeSchedule({ dayStart: "99:99", nightStart: null })).toEqual({
      dayStart: "07:00",
      nightStart: "19:00",
    });
  });

  it("resolves light during day hours and dark during night hours", () => {
    const schedule = { dayStart: "07:00", nightStart: "19:00" };
    expect(resolveScheduledTheme(schedule, new Date(2026, 5, 1, 6, 59))).toBe("dark");
    expect(resolveScheduledTheme(schedule, new Date(2026, 5, 1, 7, 0))).toBe("light");
    expect(resolveScheduledTheme(schedule, new Date(2026, 5, 1, 18, 59))).toBe("light");
    expect(resolveScheduledTheme(schedule, new Date(2026, 5, 1, 19, 0))).toBe("dark");

    // Overnight schedule where dayStart > nightStart
    const inverted = { dayStart: "20:00", nightStart: "06:00" };
    expect(resolveScheduledTheme(inverted, new Date(2026, 5, 1, 21, 0))).toBe("light");
    expect(resolveScheduledTheme(inverted, new Date(2026, 5, 1, 12, 0))).toBe("dark");
  });

  it("computes ms until the next schedule boundary", () => {
    const schedule = { dayStart: "07:00", nightStart: "19:00" };
    expect(msUntilNextScheduleBoundary(schedule, new Date(2026, 5, 1, 6, 59, 0, 0))).toBe(60_000);
    expect(msUntilNextScheduleBoundary(schedule, new Date(2026, 5, 1, 18, 59, 30, 0))).toBe(30_000);
  });

  it("flips automatically at dayStart and nightStart boundaries via a single timer", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 5, 1, 6, 59, 50, 0));

    const store = createThemeStore();
    try {
      store.setSchedule({ dayStart: "07:00", nightStart: "19:00" });
      store.setPreference("schedule");
      expect(get(store)).toBe("dark");

      // Advance 10s to 07:00 -> flips to light.
      vi.advanceTimersByTime(10_000);
      expect(get(store)).toBe("light");

      // Advance 12h to 19:00 -> flips back to dark.
      vi.advanceTimersByTime(12 * 60 * 60 * 1000);
      expect(get(store)).toBe("dark");
    } finally {
      store.dispose();
    }
  });
});
