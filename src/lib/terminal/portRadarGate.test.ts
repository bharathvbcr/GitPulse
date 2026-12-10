import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  createPortRadarGate,
  HINT_WINDOW_MS,
  PROBE_BASE_MS,
  PROBE_MAX_MS,
  UNINTEGRATED_MS,
} from "./portRadarGate";

/** Ticks the gate every 3 s for `seconds` and returns the times it probed. */
function run(gate: ReturnType<typeof createPortRadarGate>, from: number, seconds: number): number[] {
  const probes: number[] = [];
  for (let t = from; t < from + seconds * 1000; t += 3_000) {
    if (gate.due(t)) {
      gate.probed(t);
      probes.push(t);
    }
  }
  return probes;
}

describe("the port radar gate", () => {
  it("never probes a shell idle at its prompt", () => {
    const gate = createPortRadarGate();
    gate.mark("prompt_start", 0);
    gate.mark("command_start", 100);
    expect(run(gate, 3_000, 3_600)).toEqual([]);
  });

  it("probes while a command runs, backing off to the cap, and stops when it finishes", () => {
    const gate = createPortRadarGate();
    gate.mark("prompt_start", 0);
    gate.mark("command_executed", 1_000);
    const probes = run(gate, 3_000, 300);
    const gaps = probes.slice(1).map((t, i) => t - probes[i]);
    expect(probes.length).toBeGreaterThan(4);
    expect(probes.length).toBeLessThan(20); // the old 3 s poll would be 100
    expect(gaps[gaps.length - 1]).toBeLessThanOrEqual(PROBE_MAX_MS + 3_000);
    expect(gaps[0]).toBeLessThan(gaps[gaps.length - 1]);
    gate.mark("command_finished", 301_000);
    gate.mark("prompt_start", 301_100);
    expect(run(gate, 304_000, 3_000)).toEqual([]);
  });

  it("a new command starts again from the short interval", () => {
    const gate = createPortRadarGate();
    gate.mark("command_executed", 0);
    run(gate, 3_000, 200);
    gate.mark("prompt_start", 200_000);
    gate.mark("command_executed", 500_000);
    const probes = run(gate, 501_000, 30);
    expect(probes[0] - 500_000).toBeLessThanOrEqual(PROBE_BASE_MS + 3_000);
  });

  it("an output hint at an idle prompt opens a bounded window and no more", () => {
    const gate = createPortRadarGate();
    gate.mark("prompt_start", 0);
    gate.hint(10_000);
    const probes = run(gate, 10_000, 600);
    expect(probes.length).toBeGreaterThan(0);
    expect(probes[probes.length - 1]).toBeLessThan(10_000 + HINT_WINDOW_MS);
    expect(run(gate, 10_000 + HINT_WINDOW_MS + 3_000, 600)).toEqual([]);
  });

  it("a session that never sent a mark is probed on the slow heartbeat only", () => {
    const gate = createPortRadarGate();
    const probes = run(gate, 0, 600);
    expect(probes.length).toBeGreaterThan(5);
    expect(probes.length).toBeLessThanOrEqual(600 / (UNINTEGRATED_MS / 1000) + 1);
  });

  it("link-heavy output does not keep resetting a grown backoff", () => {
    const gate = createPortRadarGate();
    gate.mark("prompt_start", 0);
    const probes: number[] = [];
    for (let t = 0; t < 300_000; t += 1_000) {
      gate.hint(t);
      if (gate.due(t)) {
        gate.probed(t);
        probes.push(t);
      }
    }
    expect(probes.length).toBeLessThan(20);
  });

  it("reset forgets what the old shell said", () => {
    const gate = createPortRadarGate();
    gate.mark("command_executed", 0);
    gate.reset();
    gate.mark("prompt_start", 1);
    expect(run(gate, 3_000, 120)).toEqual([]);
  });
});

describe("the radar in TerminalSession.svelte", () => {
  const source = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalSession.svelte"),
    "utf8",
  );
  it("asks the gate before every coordinated probe and feeds it the shell's marks and loopback server URLs only", () => {
    expect(source).toContain("sharedPortRadarCoordinator.register(");
    expect(source).toContain("return portGate.due(now);");
    expect(source).toContain("portGate.probed(now);");
    expect(source).toContain("portGate.mark(mark.kind, Date.now())");
    expect(source).toMatch(/if \(readyUrl\) \{\s*portGate\.hint\(Date\.now\(\)\);\s*devServer\.hint\(readyUrl\);\s*askDevServerRadar\(\);/);
    expect(source).not.toContain("chunkMayHoldUrlScheme(bytes)\n            ) portGate.hint");
    expect(source).toContain("portGate.reset()");
  });
});
