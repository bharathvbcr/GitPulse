import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  chunkHasServerHint,
  createPortRadarGate,
  HINT_WINDOW_MS,
  PROBE_BASE_MS,
  PROBE_MAX_MS,
  UNINTEGRATED_MAX_MS,
  UNINTEGRATED_MS,
} from "./portRadarGate";
import { SERVER_URL_SCAN_MAX_BYTES } from "./commandBlocks";

const enc = new TextEncoder();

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

  it("silent unintegrated sessions double their polling interval up to UNINTEGRATED_MAX_MS and reset on new output", () => {
    const gate = createPortRadarGate();
    const silentProbes = run(gate, 0, 600);
    const silentGaps = silentProbes.slice(1).map((t, i) => t - silentProbes[i]);
    // 30s -> 60s -> 120s -> 120s ...
    expect(silentGaps[0]).toBe(UNINTEGRATED_MS);
    expect(silentGaps[1]).toBe(UNINTEGRATED_MS * 2);
    expect(silentGaps[silentGaps.length - 1]).toBe(UNINTEGRATED_MAX_MS);

    // New PTY output arrives while the gate is backed off to 120s:
    // the next probe is brought forward to UNINTEGRATED_MS and stays at UNINTEGRATED_MS while output continues.
    const lastSilent = silentProbes[silentProbes.length - 1];
    const wakeAt = lastSilent + 10_000;
    gate.output(wakeAt);
    const afterWake = run(gate, lastSilent + 12_000, 120);
    expect(afterWake[0] - wakeAt).toBeLessThanOrEqual(UNINTEGRATED_MS + 3_000);

    // Continuous output keeps the unintegrated cadence at UNINTEGRATED_MS rather than backing off.
    const activeGate = createPortRadarGate();
    const activeProbes: number[] = [];
    for (let t = 0; t < 300_000; t += 3_000) {
      activeGate.output(t);
      if (activeGate.due(t)) {
        activeGate.probed(t);
        activeProbes.push(t);
      }
    }
    const activeGaps = activeProbes.slice(1).map((t, i) => t - activeProbes[i]);
    expect(activeGaps.every((g) => g === UNINTEGRATED_MS)).toBe(true);
  });

  it("non-loopback URLs do not pass chunkHasServerHint and do not open a 60-second fast window", () => {
    const gate = createPortRadarGate();
    gate.mark("prompt_start", 0);

    for (const url of [
      "See https://docs.rs/tokio/latest/tokio/",
      "Fetched https://api.github.com:443/repos/bharathvbcr/GitPulse",
      "Connected wss://relay.example.com/ws",
      "Opened file:///Users/dev/project/src/main.rs",
      "git://github.com/org/repo.git",
      "plain agent log output without URLs",
    ]) {
      const bytes = enc.encode(url);
      expect(chunkHasServerHint(bytes), `expected no server hint for: ${url}`).toBe(false);
      if (chunkHasServerHint(bytes)) gate.hint(10_000);
    }
    expect(run(gate, 10_000, 120)).toEqual([]);

    for (const banner of [
      "\x1b[32m  ➜  Local:   \x1b[36mhttp://localhost:\x1b[1m5173\x1b[22m/\x1b[0m\r\n",
      "Running on http://127.0.0.1:8080/app",
      "Server ready at http://0.0.0.0:3000",
      "Bound http://[::1]:4000",
      "Ready on localhost:5173",
      "Server listening on :8080",
      "HTTP://LOCALHOST/health",
    ]) {
      expect(chunkHasServerHint(enc.encode(banner)), `expected server hint for: ${banner}`).toBe(true);
    }

    // Empty and oversized chunks are skipped.
    expect(chunkHasServerHint(new Uint8Array(0))).toBe(false);
    expect(chunkHasServerHint(enc.encode("http://localhost:5173/ " + "x".repeat(SERVER_URL_SCAN_MAX_BYTES)))).toBe(false);
  });
});

describe("the radar in TerminalSession.svelte", () => {
  const source = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalSession.svelte"),
    "utf8",
  );
  it("asks the gate before every probe and feeds it the shell's marks, server-looking output, and live output activity", () => {
    expect(source).toMatch(/if \(!portGate\.due\(Date\.now\(\)\)\) return;\s*inFlight = true;/);
    expect(source).toContain("portGate.mark(mark.kind, Date.now())");
    expect(source).toContain("portGate.hint(Date.now())");
    expect(source).toContain("portGate.output(Date.now())");
    expect(source).toContain("chunkHasServerHint(bytes)");
    expect(source).not.toContain("chunkMayHoldUrlScheme(bytes)");
    expect(source).toContain("portGate.reset()");
  });
});
