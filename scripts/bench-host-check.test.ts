import { describe, expect, it } from "vitest";
import {
  DEFAULT_MAX_LOAD_PER_CPU,
  evaluateHostQuietness,
  parseMacThermOutput,
} from "./bench-host-check.mjs";

describe("bench-host-check", () => {
  it("passes when load1 / cpu_count < 0.25 and thermal is nominal", () => {
    const verdict = evaluateHostQuietness({
      load1: 3.6,
      cpuCount: 18,
      thermalThrottled: false,
      thermalDetail: "CPU_Speed_Limit=100",
    });
    expect(verdict.quiet).toBe(true);
    expect(verdict.contaminated).toBe(false);
    expect(verdict.load1PerCpu).toBeCloseTo(0.2, 3);
    expect(verdict.reasons).toEqual([]);
  });

  it("marks host contaminated when load1 / cpu_count >= 0.25", () => {
    const verdict = evaluateHostQuietness({
      load1: 4.5,
      cpuCount: 18,
      thermalThrottled: false,
    });
    expect(verdict.quiet).toBe(false);
    expect(verdict.contaminated).toBe(true);
    expect(verdict.reasons.join(" ")).toContain(`>= ${DEFAULT_MAX_LOAD_PER_CPU.toFixed(2)}`);
  });

  it("marks host contaminated when thermal throttling is active", () => {
    const therm = parseMacThermOutput("CPU_Scheduler_Limit = 100\nCPU_Speed_Limit = 80\n");
    expect(therm.throttled).toBe(true);
    expect(therm.cpuSpeedLimit).toBe(80);

    const verdict = evaluateHostQuietness({
      load1: 1.0,
      cpuCount: 18,
      thermalThrottled: therm.throttled,
      thermalDetail: therm.detail,
    });
    expect(verdict.contaminated).toBe(true);
    expect(verdict.reasons.join(" ")).toContain("thermal throttling active");
  });

  it("recognizes nominal macOS thermal output", () => {
    const therm = parseMacThermOutput("CPU_Speed_Limit = 100\n");
    expect(therm.throttled).toBe(false);
    expect(therm.cpuSpeedLimit).toBe(100);
  });
});
