import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_DIURNAL_SCHEDULE,
  createThemeStore,
  diurnalPhaseToTheme,
  msUntilNextDiurnalBoundary,
  normalizeDiurnalSchedule,
  parseClockMinutes,
  resolveDiurnalPhase,
} from "../themeStore";

function installDiurnalGlobals(storage: Record<string, string>) {
  let visibilityState: DocumentVisibilityState = "visible";
  const docListeners = new Map<string, Set<() => void>>();
  let transitions = 0;

  const fakeWindow = {
    matchMedia: (query: string) => ({
      matches: query.includes("dark"),
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
    }),
  };

  const fakeDocument = {
    get visibilityState() {
      return visibilityState;
    },
    documentElement: {
      classList: {
        toggle: () => {},
      },
    },
    startViewTransition: (cb: () => void) => {
      transitions += 1;
      cb();
      return { ready: Promise.resolve(), finished: Promise.resolve(), updateCallbackDone: Promise.resolve() };
    },
    addEventListener: (type: string, cb: () => void) => {
      let set = docListeners.get(type);
      if (!set) {
        set = new Set();
        docListeners.set(type, set);
      }
      set.add(cb);
    },
    removeEventListener: (type: string, cb: () => void) => {
      docListeners.get(type)?.delete(cb);
    },
  };

  const originals = {
    window: globalThis.window,
    document: globalThis.document,
    localStorage: globalThis.localStorage,
  };

  Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, "document", { value: fakeDocument, configurable: true });
  Object.defineProperty(globalThis, "localStorage", {
    value: {
      getItem: (key: string) => (key in storage ? storage[key] : null),
      setItem: (key: string, value: string) => {
        storage[key] = value;
      },
      removeItem: (key: string) => {
        delete storage[key];
      },
    },
    configurable: true,
  });

  return {
    get transitions() {
      return transitions;
    },
    triggerVisible: () => {
      visibilityState = "visible";
      for (const cb of docListeners.get("visibilitychange") ?? []) cb();
    },
    setHidden: () => {
      visibilityState = "hidden";
      for (const cb of docListeners.get("visibilitychange") ?? []) cb();
    },
    restore: () => {
      for (const [key, value] of Object.entries(originals)) {
        if (value === undefined) {
          delete (globalThis as Record<string, unknown>)[key];
        } else {
          Object.defineProperty(globalThis, key, { value, configurable: true });
        }
      }
    },
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("diurnal clock helpers", () => {
  it("parses valid HH:MM strings and rejects invalid values", () => {
    expect(parseClockMinutes("00:00")).toBe(0);
    expect(parseClockMinutes("06:30")).toBe(390);
    expect(parseClockMinutes("23:59")).toBe(1439);
    expect(parseClockMinutes("24:00")).toBeNull();
    expect(parseClockMinutes("9:00")).toBeNull();
    expect(parseClockMinutes("bad")).toBeNull();
  });

  it("enforces monotonic Dawn < Day < Dusk < Night ordering", () => {
    expect(
      normalizeDiurnalSchedule({ dawn: "05:30", day: "08:30", dusk: "17:45", night: "20:30" }),
    ).toEqual({ dawn: "05:30", day: "08:30", dusk: "17:45", night: "20:30" });

    // Out-of-order schedule falls back safely.
    expect(
      normalizeDiurnalSchedule({ dawn: "10:00", day: "09:00", dusk: "18:00", night: "21:00" }),
    ).toEqual(DEFAULT_DIURNAL_SCHEDULE);
  });

  it("resolves all four diurnal phases and maps them to light/dark themes", () => {
    const at = (h: number, m: number) => new Date(2026, 5, 15, h, m, 0, 0);
    expect(resolveDiurnalPhase(at(5, 59), DEFAULT_DIURNAL_SCHEDULE)).toBe("night");
    expect(resolveDiurnalPhase(at(6, 0), DEFAULT_DIURNAL_SCHEDULE)).toBe("dawn");
    expect(resolveDiurnalPhase(at(8, 59), DEFAULT_DIURNAL_SCHEDULE)).toBe("dawn");
    expect(resolveDiurnalPhase(at(9, 0), DEFAULT_DIURNAL_SCHEDULE)).toBe("day");
    expect(resolveDiurnalPhase(at(17, 59), DEFAULT_DIURNAL_SCHEDULE)).toBe("day");
    expect(resolveDiurnalPhase(at(18, 0), DEFAULT_DIURNAL_SCHEDULE)).toBe("dusk");
    expect(resolveDiurnalPhase(at(20, 59), DEFAULT_DIURNAL_SCHEDULE)).toBe("dusk");
    expect(resolveDiurnalPhase(at(21, 0), DEFAULT_DIURNAL_SCHEDULE)).toBe("night");

    expect(diurnalPhaseToTheme("dawn")).toBe("light");
    expect(diurnalPhaseToTheme("day")).toBe("light");
    expect(diurnalPhaseToTheme("dusk")).toBe("dark");
    expect(diurnalPhaseToTheme("night")).toBe("dark");
  });

  it("computes exact ms until the next boundary, rolling over to tomorrow dawn after night", () => {
    const beforeDusk = new Date(2026, 5, 15, 17, 55, 0, 0);
    expect(msUntilNextDiurnalBoundary(beforeDusk, DEFAULT_DIURNAL_SCHEDULE)).toBe(5 * 60_000);

    const afterNight = new Date(2026, 5, 15, 22, 0, 0, 0);
    expect(msUntilNextDiurnalBoundary(afterNight, DEFAULT_DIURNAL_SCHEDULE)).toBe(8 * 60 * 60_000);
  });
});

describe("themeStore diurnal boundary scheduler", () => {
  it("switches across Dawn, Day, Dusk, and Night with a single timer and no intervals", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 5, 15, 5, 55, 0, 0));
    const storage: Record<string, string> = {};
    const env = installDiurnalGlobals(storage);
    const store = createThemeStore();
    try {
      store.setPreference("diurnal");
      expect(store.preference()).toBe("diurnal");
      expect(get(store)).toBe("dark");
      expect(get(store.diurnalPhase)).toBe("night");
      // Exactly one pending timeout (no polling intervals).
      expect(vi.getTimerCount()).toBe(1);

      // Advance 5 minutes to 06:00 (Dawn -> light).
      vi.advanceTimersByTime(5 * 60_000);
      expect(get(store.diurnalPhase)).toBe("dawn");
      expect(get(store)).toBe("light");
      expect(vi.getTimerCount()).toBe(1);

      // Advance 3 hours to 09:00 (Day -> light).
      vi.advanceTimersByTime(3 * 60 * 60_000);
      expect(get(store.diurnalPhase)).toBe("day");
      expect(get(store)).toBe("light");
      expect(vi.getTimerCount()).toBe(1);

      // Advance 9 hours to 18:00 (Dusk -> dark).
      vi.advanceTimersByTime(9 * 60 * 60_000);
      expect(get(store.diurnalPhase)).toBe("dusk");
      expect(get(store)).toBe("dark");
      expect(vi.getTimerCount()).toBe(1);
      expect(env.transitions).toBeGreaterThanOrEqual(2);

      // Advance 3 hours to 21:00 (Night -> dark).
      vi.advanceTimersByTime(3 * 60 * 60_000);
      expect(get(store.diurnalPhase)).toBe("night");
      expect(get(store)).toBe("dark");
      expect(vi.getTimerCount()).toBe(1);

      // Leaving diurnal mode clears the scheduled timer.
      store.setPreference("dark");
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      store.dispose();
      env.restore();
    }
  });

  it("re-evaluates immediately on visibilitychange after simulated sleep across a boundary", () => {
    vi.useFakeTimers();
    let clock = new Date(2026, 5, 15, 12, 0, 0, 0);
    const storage: Record<string, string> = {};
    const env = installDiurnalGlobals(storage);
    const store = createThemeStore({ now: () => clock });
    try {
      store.setPreference("diurnal");
      expect(get(store)).toBe("light");
      expect(get(store.diurnalPhase)).toBe("day");

      // Simulate laptop sleep past 18:00 without timer ticks firing.
      env.setHidden();
      clock = new Date(2026, 5, 15, 19, 30, 0, 0);
      env.triggerVisible();

      expect(get(store.diurnalPhase)).toBe("dusk");
      expect(get(store)).toBe("dark");
    } finally {
      store.dispose();
      env.restore();
    }
  });
});
