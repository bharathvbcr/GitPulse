import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import type { HostLoadPulse } from "../../stores/hostLoadStore";
import {
  BUSY_LOAD,
  HOST_HEADROOM_IDLE,
  createHostHeadroomStore,
  evaluatePulsePressure,
  hostPressureSummary,
} from "./hostHeadroom";

const quietPulse: HostLoadPulse = {
  state: "fresh",
  pressure: "normal",
  level: "normal",
  age_ms: 500,
  enabled: true,
  compressor_thrash: false,
  role: "writer",
  governor: {
    admit: true,
    shed_background: false,
    shed_reactive: false,
    binding: null,
    refusing_for_s: null,
    notice: false,
    overridden: false,
    largest_foreign: null,
  },
  power: "ac",
  thermal: "nominal",
  load_per_core: 0.25,
};

describe("evaluatePulsePressure", () => {
  it("reports no pressure for a quiet, plugged-in, nominal host", () => {
    expect(evaluatePulsePressure(quietPulse)).toEqual({
      constrained: false,
      reason: null,
      load: 0.25,
    });
  });

  it("treats load right at BUSY_LOAD as within headroom", () => {
    expect(evaluatePulsePressure({ ...quietPulse, load_per_core: BUSY_LOAD })).toEqual({
      constrained: false,
      reason: null,
      load: BUSY_LOAD,
    });
  });

  it.each([
    ["battery power", { power: "battery" as const }, "battery"],
    ["serious thermal state", { thermal: "serious" as const }, "thermal"],
    ["critical thermal state", { thermal: "critical" as const }, "thermal"],
    ["memory pressure warn", { pressure: "warn" as const }, "pressure"],
    ["memory pressure critical", { pressure: "critical" as const }, "pressure"],
    ["compressor thrash", { compressor_thrash: true }, "pressure"],
    ["CPU load above BUSY_LOAD", { load_per_core: BUSY_LOAD + 0.01 }, "busy"],
  ] as const)("flags %s as constrained (%s)", (_label, patch, reason) => {
    const result = evaluatePulsePressure({ ...quietPulse, ...patch });
    expect(result.constrained).toBe(true);
    expect(result.reason).toBe(reason);
  });

  it("stays unconstrained when pulse is absent, stale, or host sensing is disabled", () => {
    expect(evaluatePulsePressure(null)).toEqual({ constrained: false, reason: null, load: null });
    expect(evaluatePulsePressure({ ...quietPulse, enabled: false, power: "battery" })).toEqual({
      constrained: false,
      reason: null,
      load: 0.25,
    });
    expect(evaluatePulsePressure({ ...quietPulse, state: "stale_old", thermal: "critical" })).toEqual({
      constrained: false,
      reason: null,
      load: 0.25,
    });
    expect(evaluatePulsePressure({ ...quietPulse, state: "dead", pressure: "critical" })).toEqual({
      constrained: false,
      reason: null,
      load: 0.25,
    });
  });
});

describe("createHostHeadroomStore", () => {
  it("tracks pressure transitions, suppresses steady-state ticks, and restores when headroom returns", () => {
    const pulse = writable<HostLoadPulse | null>(null);
    const headroom = createHostHeadroomStore(pulse);
    const seen: boolean[] = [];
    const stop = headroom.subscribe((state) => seen.push(state.constrained));

    expect(get(headroom)).toEqual(HOST_HEADROOM_IDLE);
    expect(seen).toEqual([false]);

    // Steady-state quiet ticks do not re-emit.
    pulse.set(quietPulse);
    pulse.set({ ...quietPulse, load_per_core: 0.35 });
    expect(seen).toEqual([false]);

    // Pressure triggers an emission.
    pulse.set({ ...quietPulse, power: "battery" });
    expect(get(headroom).constrained).toBe(true);
    expect(get(headroom).pressureReason).toBe("battery");
    expect(seen).toEqual([false, true]);

    // Headroom returns and restores.
    pulse.set(quietPulse);
    expect(get(headroom).constrained).toBe(false);
    expect(get(headroom).pressureReason).toBeNull();
    expect(seen).toEqual([false, true, false]);

    stop();
  });
});

describe("hostPressureSummary", () => {
  it("describes every pressure reason clearly", () => {
    expect(hostPressureSummary("battery")).toContain("battery");
    expect(hostPressureSummary("thermal")).toContain("hot");
    expect(hostPressureSummary("pressure")).toContain("memory");
    expect(hostPressureSummary("busy", 1.12)).toContain("1.12 per core");
    expect(hostPressureSummary("busy", null)).toContain(String(BUSY_LOAD));
  });
});
