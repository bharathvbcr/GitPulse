import { afterEach, describe, expect, it, vi } from "vitest";
import {
  CITY_LATITUDE_PRESETS,
  computeSolarPhaseHours,
  formatPhaseHour,
  msUntilNextPhaseBoundary,
  resolveDiurnalHours,
  resolveDiurnalPhase,
  sanitizeDiurnalHours,
  themeStore,
  type DiurnalScheduleConfig,
} from "./themeStore";

describe("4-phase diurnal state machine (themeStore)", () => {
  afterEach(() => {
    themeStore.setPreviewPhase(null);
    vi.useRealTimers();
  });

  it("computes realistic seasonal sunrise/sunset phase hours from manual city latitudes without GPS or IP", () => {
    // Summer solstice in Oslo (high northern latitude -> early dawn, late night)
    const summerOslo = computeSolarPhaseHours(new Date(2026, 5, 21), 59.91);
    // Winter solstice in Oslo (late dawn, early night)
    const winterOslo = computeSolarPhaseHours(new Date(2026, 11, 21), 59.91);
    expect(summerOslo.dawn).toBeLessThan(winterOslo.dawn);
    expect(summerOslo.night).toBeGreaterThan(winterOslo.night);

    // Southern hemisphere (Sydney) has inverted seasons relative to northern hemisphere
    const decSydney = computeSolarPhaseHours(new Date(2026, 11, 21), -33.87);
    const junSydney = computeSolarPhaseHours(new Date(2026, 5, 21), -33.87);
    expect(decSydney.dawn).toBeLessThan(junSydney.dawn);
    expect(decSydney.night).toBeGreaterThan(junSydney.night);

    // Every preset latitude produces strictly increasing dawn < day < dusk < night
    for (const preset of CITY_LATITUDE_PRESETS) {
      for (const month of [0, 3, 6, 9]) {
        const hours = computeSolarPhaseHours(new Date(2026, month, 15), preset.latitude);
        expect(hours.dawn).toBeLessThan(hours.day);
        expect(hours.day).toBeLessThan(hours.dusk);
        expect(hours.dusk).toBeLessThan(hours.night);
      }
    }
  });

  it("resolves all four diurnal phases accurately from local clock hours", () => {
    const hours = { dawn: 6, day: 8, dusk: 18, night: 20 };
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 5, 30), hours)).toBe("night");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 6, 0), hours)).toBe("dawn");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 7, 59), hours)).toBe("dawn");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 8, 0), hours)).toBe("day");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 17, 59), hours)).toBe("day");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 18, 0), hours)).toBe("dusk");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 19, 59), hours)).toBe("dusk");
    expect(resolveDiurnalPhase(new Date(2026, 5, 1, 20, 0), hours)).toBe("night");
  });

  it("computes exact milliseconds until the next phase boundary (boundary timers only, no polling)", () => {
    const hours = { dawn: 6, day: 8, dusk: 18, night: 20 };
    // At 07:30:00, next boundary is 08:00:00 -> 30 minutes = 1,800,000 ms
    const msMorning = msUntilNextPhaseBoundary(new Date(2026, 5, 1, 7, 30, 0, 0), hours);
    expect(msMorning).toBe(30 * 60 * 1000);

    // At 23:00:00, next boundary is tomorrow's dawn 06:00:00 -> 7 hours
    const msLateNight = msUntilNextPhaseBoundary(new Date(2026, 5, 1, 23, 0, 0, 0), hours);
    expect(msLateNight).toBe(7 * 60 * 60 * 1000);
  });

  it("sanitizes invalid or inverted manual hours back to safe monotonic bounds", () => {
    const cleaned = sanitizeDiurnalHours({ dawn: 10, day: 7, dusk: 4, night: 99 });
    expect(cleaned.dawn).toBeLessThan(cleaned.day);
    expect(cleaned.day).toBeLessThan(cleaned.dusk);
    expect(cleaned.dusk).toBeLessThan(cleaned.night);

    expect(formatPhaseHour(6.5)).toBe("06:30");
    expect(formatPhaseHour(19.25)).toBe("19:15");
  });

  it("supports manual hours schedule and scrubber preview override without mutating persisted schedule", () => {
    const manualConfig: DiurnalScheduleConfig = {
      mode: "manual",
      cityId: null,
      latitude: null,
      hours: { dawn: 5, day: 9, dusk: 17, night: 21 },
    };
    expect(resolveDiurnalHours(new Date(2026, 5, 1), manualConfig)).toEqual({
      dawn: 5,
      day: 9,
      dusk: 17,
      night: 21,
    });

    let currentEffective: string | null = null;
    const unsub = themeStore.effectiveDiurnalPhase.subscribe((p) => {
      currentEffective = p;
    });
    themeStore.setPreviewPhase("dusk");
    expect(currentEffective).toBe("dusk");
    themeStore.setPreviewPhase("night");
    expect(currentEffective).toBe("night");
    themeStore.setPreviewPhase(null);
    unsub();
  });
});
