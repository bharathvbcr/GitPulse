// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFile } from "node:child_process";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import {
  DEFAULT_FLOOR_US,
  DEFAULT_RATIO,
  buildBaseline,
  checkBaselineSchemaCompleteness,
  compare,
  loadResults,
  validateReport,
} from "./bench-compare.mjs";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./bench-compare.mjs", import.meta.url));
const baselinesDir = fileURLToPath(new URL("../src-tauri/benches/baselines", import.meta.url));
const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

type Row = { n: number; time_gated?: boolean; min_ns: number; counters: Record<string, number> };

/** A schema-1 report as `benches/common/mod.rs` writes it. */
function report(
  bench: string,
  rows: Record<string, Partial<Row>>,
  overrides: Record<string, unknown> = {},
) {
  const filled: Record<string, Row> = {};
  for (const [name, row] of Object.entries(rows)) {
    filled[name] = { n: 7, time_gated: true, min_ns: 1_000_000, counters: { rows: 100 }, ...row };
  }
  return {
    schema: 1,
    bench,
    commit: "abc123",
    os: "macos",
    arch: "aarch64",
    cpu_count: 8,
    runner_class: "macos-latest",
    smoke: false,
    host: { start: { load: { status: "value", value: [1.5, 1.2, 1.1] } } },
    rows: filled,
    ...overrides,
  };
}

const baselineOf = (...reports: ReturnType<typeof report>[]) =>
  buildBaseline(Object.fromEntries(reports.map((r) => [r.bench, r])));
const runOf = (...reports: ReturnType<typeof report>[]) =>
  Object.fromEntries(reports.map((r) => [r.bench, r]));

describe("compare: the regression gate", () => {
  const base = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 } });

  it("fails a synthetic 2x regression in min-of-N", () => {
    const slow = report("graph_diff", { "solve 10k": { min_ns: 20_000_000 } });
    const verdict = compare(baselineOf(base), runOf(slow));
    expect(verdict.code).toBe(1);
    expect(verdict.failures.join("\n")).toMatch(/solve 10k.*2\.00x/);
  });

  it("passes a noise-level change in either direction", () => {
    for (const min_ns of [10_800_000, 9_000_000, 10_000_000]) {
      const verdict = compare(baselineOf(base), runOf(report("graph_diff", { "solve 10k": { min_ns } })));
      expect(verdict.code, `min_ns ${min_ns}`).toBe(0);
      expect(verdict.failures).toEqual([]);
    }
  });

  it("passes an improvement", () => {
    const fast = report("graph_diff", { "solve 10k": { min_ns: 2_000_000 } });
    expect(compare(baselineOf(base), runOf(fast)).code).toBe(0);
  });

  it("fails exactly past the documented ratio", () => {
    const at = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 * DEFAULT_RATIO } });
    const past = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 * DEFAULT_RATIO + 1_000 } });
    expect(compare(baselineOf(base), runOf(at)).code).toBe(0);
    expect(compare(baselineOf(base), runOf(past)).code).toBe(1);
  });

  it("does not fail a tiny row on an absolute change under the floor", () => {
    const tiny = report("graph_diff", { "validate": { min_ns: 2_000 } });
    const jitter = report("graph_diff", {
      "validate": { min_ns: 2_000 + (DEFAULT_FLOOR_US * 1000) / 2 }, // 26x, but 25 us
    });
    expect(compare(baselineOf(tiny), runOf(jitter)).code).toBe(0);
    const real = report("graph_diff", { "validate": { min_ns: 2_000 + DEFAULT_FLOOR_US * 1000 + 1 } });
    expect(compare(baselineOf(tiny), runOf(real)).code).toBe(1);
  });

  it("fails when a work counter changes, even if the time improved", () => {
    const fewer = report("graph_diff", { "solve 10k": { min_ns: 1_000_000, counters: { rows: 99 } } });
    const verdict = compare(baselineOf(base), runOf(fewer));
    expect(verdict.code).toBe(1);
    expect(verdict.failures.join("\n")).toMatch(/work counter rows changed 100 -> 99/);
  });

  it("fails when a counter appears or disappears", () => {
    const extra = report("graph_diff", { "solve 10k": { min_ns: 10_000_000, counters: { rows: 100, spawns: 3 } } });
    expect(compare(baselineOf(base), runOf(extra)).failures.join("\n")).toMatch(/spawns changed \(absent\) -> 3/);
    const gone = report("graph_diff", { "solve 10k": { min_ns: 10_000_000, counters: {} } });
    expect(compare(baselineOf(base), runOf(gone)).failures.join("\n")).toMatch(/rows changed 100 -> \(absent\)/);
  });

  it("does not gate the wall clock of a row that opted out, but still gates its counters", () => {
    const flaky = report("pty", { flood: { time_gated: false, min_ns: 1_000_000 } });
    const slower = report("pty", { flood: { time_gated: false, min_ns: 9_000_000 } });
    expect(compare(baselineOf(flaky), runOf(slower)).code).toBe(0);
    const changed = report("pty", { flood: { time_gated: false, min_ns: 1_000_000, counters: { rows: 1 } } });
    expect(compare(baselineOf(flaky), runOf(changed)).code).toBe(1);
  });

  it("fails when a baselined row or bench disappears", () => {
    const two = report("graph_diff", { a: {}, b: {} });
    const one = report("graph_diff", { a: {} });
    expect(compare(baselineOf(two), runOf(one)).failures.join("\n")).toMatch(/graph_diff \/ b: baselined row is missing/);
    const other = report("watcher", { a: {} });
    expect(compare(baselineOf(two), runOf(other)).failures.join("\n")).toMatch(/graph_diff: baselined but produced no report/);
  });

  it("notes, rather than fails, a row with no baseline, unless strict", () => {
    const added = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 }, fresh: {} });
    const lax = compare(baselineOf(base), runOf(added));
    expect(lax.code).toBe(0);
    expect(lax.notes.join("\n")).toMatch(/fresh: no baseline for this row/);
    expect(compare(baselineOf(base), runOf(added), { strictNew: true }).code).toBe(1);
  });

  it("refuses a run from another runner class instead of comparing across them", () => {
    const ubuntu = report("graph_diff", { "solve 10k": {} }, { runner_class: "ubuntu-latest" });
    const verdict = compare(baselineOf(base), runOf(ubuntu));
    expect(verdict.code).toBe(2);
    expect(verdict.failures.join("\n")).toMatch(/runner class mismatch/);
  });

  it("enforces strict runner-class separation between macos-latest and dedicated-macos-aarch64", () => {
    const sharedMac = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 } }, { runner_class: "macos-latest" });
    const dedicatedMac = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 } }, { runner_class: "dedicated-macos-aarch64" });
    const localMac = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 } }, { runner_class: "local-macos-aarch64" });

    expect(compare(baselineOf(sharedMac), runOf(dedicatedMac)).code).toBe(2);
    expect(compare(baselineOf(dedicatedMac), runOf(sharedMac)).code).toBe(2);
    expect(compare(baselineOf(dedicatedMac), runOf(localMac)).code).toBe(2);
  });

  it("reports p95_ns, spread_ns, and noise_floor_ns in summaries and regression failures", () => {
    const baseWithTelemetry = report("graph_diff", {
      "solve 10k": { min_ns: 10_000_000 },
    });
    const slowWithTelemetry = {
      ...report("graph_diff", {
        "solve 10k": {
          min_ns: 20_000_000,
          // @ts-expect-error schema-1 telemetry fields from benches/common/mod.rs
          p95_ns: 22_500_000,
          spread_ns: 2_500_000,
          metrics: { noise_floor_ns: 120_000 },
        },
      }),
    };
    const verdict = compare(baselineOf(baseWithTelemetry), runOf(slowWithTelemetry));
    expect(verdict.code).toBe(1);
    expect(verdict.summary.max_p95_ns).toBe(22_500_000);
    expect(verdict.summary.max_spread_ns).toBe(2_500_000);
    expect(verdict.summary.max_noise_floor_ns).toBe(120_000);
    expect(verdict.failures[0]).toContain("p95_ns=22500000");
    expect(verdict.failures[0]).toContain("spread_ns=2500000");
    expect(verdict.failures[0]).toContain("noise_floor_ns=120000");
  });

  it("supports counter-only baselines that gate counters while ignoring wall-clock timing", () => {
    const baseReport = report("graph_diff", { "solve 10k": { min_ns: 10_000_000, counters: { rows: 100 } } });
    const counterBaseline = buildBaseline(runOf(baseReport), { counterOnly: true });
    expect(counterBaseline.counter_only).toBe(true);
    expect(counterBaseline.benches.graph_diff.rows["solve 10k"].time_gated).toBe(false);

    const muchSlower = report("graph_diff", { "solve 10k": { min_ns: 900_000_000, counters: { rows: 100 } } });
    expect(compare(counterBaseline, runOf(muchSlower)).code).toBe(0);

    const counterShift = report("graph_diff", { "solve 10k": { min_ns: 10_000_000, counters: { rows: 101 } } });
    expect(compare(counterBaseline, runOf(counterShift)).code).toBe(1);
  });

  it("says when the host was loaded, so a slow wall clock is read for what it is", () => {
    const loaded = report("graph_diff", { "solve 10k": { min_ns: 10_000_000 } }, {
      host: { start: { load: { status: "value", value: [40, 30, 20] } } },
    });
    const verdict = compare(baselineOf(base), runOf(loaded));
    expect(verdict.notes.join("\n")).toMatch(/host load 40\.0 on 8 cpus/);
  });

  it("persists cpu_ms, rss_kib, disk_bytes, and noise_floor_ns in baselines (including counter-only) and reports resource deltas", () => {
    const baseMetrics = {
      cpu_ms: 100,
      rss_kib: 50_000,
      disk_bytes: 1_000_000,
      noise_floor_ns: 200_000,
    };
    const baseFleet = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics from fleet_coordination.rs
        metrics: { ...baseMetrics, setup_ms: 42.5 },
      },
    });
    const fullBaseline = buildBaseline(runOf(baseFleet));
    expect(fullBaseline.benches.fleet_coordination.rows.waylode_10_branches.metrics).toEqual(baseMetrics);

    const counterOnlyBaseline = buildBaseline(runOf(baseFleet), { counterOnly: true });
    expect(counterOnlyBaseline.counter_only).toBe(true);
    expect(counterOnlyBaseline.benches.fleet_coordination.rows.waylode_10_branches.metrics).toEqual(baseMetrics);

    const regressed = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics from fleet_coordination.rs
        metrics: {
          cpu_ms: 180,
          rss_kib: 55_000,
          disk_bytes: 1_600_000,
          noise_floor_ns: 500_000,
        },
      },
    });

    // Without --resource-ratio: reports deltas in notes and summary without failing.
    const reportOnly = compare(fullBaseline, runOf(regressed));
    expect(reportOnly.code).toBe(0);
    expect(reportOnly.notes.join("\n")).toMatch(/resource deltas.*cpu_ms.*1\.80x/);
    expect(reportOnly.summary.resource_deltas.length).toBe(4);

    // With --resource-ratio 1.5: gates cpu_ms, rss_kib, disk_bytes (not noise_floor_ns).
    const gated = compare(fullBaseline, runOf(regressed), { resourceRatio: 1.5 });
    expect(gated.code).toBe(1);
    const joined = gated.failures.join("\n");
    expect(joined).toMatch(/resource cpu_ms.*1\.80x/);
    expect(joined).toMatch(/resource disk_bytes.*1\.60x/);
    expect(joined).not.toMatch(/resource rss_kib/);
    expect(joined).not.toMatch(/noise_floor_ns/);

    // Schema-1 backward compatibility: baselines without `metrics` still compare cleanly.
    const legacyBaseline = JSON.parse(JSON.stringify(fullBaseline));
    delete legacyBaseline.benches.fleet_coordination.rows.waylode_10_branches.metrics;
    const legacyVerdict = compare(legacyBaseline, runOf(regressed), { resourceRatio: 1.5 });
    expect(legacyVerdict.code).toBe(0);
    expect(legacyVerdict.summary.resource_deltas).toEqual([]);
  });

  it("does not let a limit pass on a resource that was not measured", () => {
    const fleet = (metrics: Record<string, number | null>) =>
      report("fleet_coordination", {
        // @ts-expect-error schema-1 resource metrics
        waylode_10_branches: { min_ns: 10_000_000, metrics },
      });
    const measured = { cpu_ms: 100, rss_kib: 50_000, disk_bytes: 1_000_000, noise_floor_ns: 100_000 };
    const baseline = buildBaseline(runOf(fleet(measured)));

    for (const cpu of [null, undefined]) {
      const { cpu_ms: _cpu, ...rest } = measured;
      const run = runOf(fleet(cpu === undefined ? rest : { ...rest, cpu_ms: cpu }));
      const verdict = compare(baseline, run, { cpuRatio: 1.4, rssRatio: 1.5, diskRatio: 1.25 });
      expect(verdict.code).toBe(1);
      expect(verdict.failures).toEqual([
        `fleet_coordination / waylode_10_branches: resource cpu_ms was not measured (${cpu ?? "absent"}), limit 1.4x`,
      ]);
      // No reading, no delta: it must not read as "down to nothing".
      expect(verdict.summary.resource_deltas.map((delta) => delta.metric)).not.toContain("cpu_ms");
      // Without a limit on it nothing is claimed, so nothing fails.
      expect(compare(baseline, run, { diskRatio: 1.25 }).code).toBe(0);
    }

    // Down to nothing is a reading, and an improvement: it is held against the limit and passes.
    for (const key of ["cpu_ms", "rss_kib", "disk_bytes"]) {
      const verdict = compare(baseline, runOf(fleet({ ...measured, [key]: 0 })), { resourceRatio: 1.5 });
      expect(verdict.failures).toEqual([]);
      expect(verdict.code).toBe(0);
      expect(verdict.summary.resource_deltas.find((delta) => delta.metric === key)).toMatchObject({
        current: 0,
        ratio: 0,
      });
    }

    // A baseline from the same platform has no figure either; the limit still was not checked.
    const blind = runOf(fleet({ ...measured, cpu_ms: null }));
    expect(compare(buildBaseline(blind), blind, { cpuRatio: 1.4 }).failures.join()).toMatch(/cpu_ms was not measured/);

    // A row that lost its metrics altogether, and a bench that never had any.
    const bare = runOf(report("fleet_coordination", { waylode_10_branches: { min_ns: 10_000_000 } }));
    expect(compare(baseline, bare, { resourceRatio: 1.5 }).failures).toHaveLength(3);
    expect(compare(buildBaseline(bare), bare, { resourceRatio: 1.5 }).code).toBe(0);
  });

  it("enforces independent per-metric thresholds (cpuRatio, rssRatio, diskRatio) and overrides resourceRatio", () => {
    const baseFleet = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 100, rss_kib: 50_000, disk_bytes: 1_000_000, noise_floor_ns: 100_000 },
      },
    });
    const baseline = buildBaseline(runOf(baseFleet));

    // CPU +30% (1.30x), RSS +60% (1.60x), Disk +25% (1.25x)
    const run = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 130, rss_kib: 80_000, disk_bytes: 1_250_000, noise_floor_ns: 150_000 },
      },
    });

    // Tight disk gate (1.2x) fails disk_bytes while loose RSS gate (2.0x) and CPU gate (1.4x) pass.
    const diskFail = compare(baseline, runOf(run), { cpuRatio: 1.4, rssRatio: 2.0, diskRatio: 1.2 });
    expect(diskFail.code).toBe(1);
    expect(diskFail.failures.length).toBe(1);
    expect(diskFail.failures[0]).toMatch(/resource disk_bytes.*1\.25x, limit 1\.2x/);

    // Per-metric flag overrides --resource-ratio: resourceRatio=1.5 would fail RSS (1.6x),
    // but rssRatio=1.8 overrides it while cpuRatio=1.2 tightens CPU (1.3x).
    const overrideVerdict = compare(baseline, runOf(run), {
      resourceRatio: 1.5,
      cpuRatio: 1.2,
      rssRatio: 1.8,
    });
    expect(overrideVerdict.code).toBe(1);
    expect(overrideVerdict.failures.length).toBe(1);
    expect(overrideVerdict.failures[0]).toMatch(/resource cpu_ms.*1\.30x, limit 1\.2x/);

    // All within per-metric limits -> passes.
    const passAll = compare(baseline, runOf(run), { cpuRatio: 1.4, rssRatio: 1.8, diskRatio: 1.3 });
    expect(passAll.code).toBe(0);
    expect(passAll.failures).toEqual([]);
  });

  it("validates that competitor_rows include positive cpu_ms, rss_kib, disk_bytes, and noise_floor_ns when present", () => {
    const baseFleet = report("fleet_coordination", {
      waylode_10_branches: { min_ns: 10_000_000 },
    });
    const baseline = buildBaseline(runOf(baseFleet));

    const completeComp = report(
      "fleet_coordination",
      { waylode_10_branches: { min_ns: 10_000_000 } },
      {
        competitor_rows: {
          competitor_git_town_10_branches: {
            n: 3,
            min_ns: 50_000_000,
            metrics: { cpu_ms: 42.5, rss_kib: 18_000, disk_bytes: 512_000, noise_floor_ns: 95_000 },
          },
        },
      },
    );
    expect(compare(baseline, runOf(completeComp)).code).toBe(0);

    const zeroCpuAndMissingDisk = report(
      "fleet_coordination",
      { waylode_10_branches: { min_ns: 10_000_000 } },
      {
        competitor_rows: {
          competitor_git_town_10_branches: {
            n: 3,
            min_ns: 50_000_000,
            metrics: { cpu_ms: 0, rss_kib: 18_000, noise_floor_ns: 0 },
          },
        },
      },
    );
    const bad = compare(baseline, runOf(zeroCpuAndMissingDisk));
    expect(bad.code).toBe(1);
    const joined = bad.failures.join("\n");
    expect(joined).toMatch(/competitor_rows \/ competitor_git_town_10_branches: missing or non-positive metric cpu_ms/);
    expect(joined).toMatch(/competitor_rows \/ competitor_git_town_10_branches: missing or non-positive metric disk_bytes/);
    expect(joined).toMatch(/competitor_rows \/ competitor_git_town_10_branches: missing or non-positive metric noise_floor_ns/);
    expect(joined).not.toMatch(/metric rss_kib/);
  });
});

describe("report validation and baseline building", () => {
  it("rejects a report with no rows, no min or the wrong schema", () => {
    expect(() => validateReport({ ...report("x", { a: {} }), rows: {} }, "f")).toThrow(/no rows/);
    expect(() => validateReport({ ...report("x", { a: {} }), schema: 2 }, "f")).toThrow(/schema/);
    const noMin = report("x", { a: {} });
    delete (noMin.rows.a as Partial<Row>).min_ns;
    expect(() => validateReport(noMin, "f")).toThrow(/no min_ns/);
  });

  it("refuses to fold two runner classes into one baseline", () => {
    const mac = report("a", { r: {} });
    const linux = report("b", { r: {} }, { runner_class: "ubuntu-latest" });
    expect(() => buildBaseline(runOf(mac, linux))).toThrow(/span runner classes/);
  });

  it("round-trips: a run compared with the baseline written from it passes", () => {
    const run = runOf(report("a", { r: { min_ns: 5_000_000 } }), report("b", { s: { counters: { ops: 3 } } }));
    expect(compare(buildBaseline(run), run).code).toBe(0);
  });
});

describe("the CLI", () => {
  async function workspace(reports: ReturnType<typeof report>[]) {
    const dir = await mkdtemp(path.join(tmpdir(), "bench-compare-"));
    tempDirs.push(dir);
    const results = path.join(dir, "results");
    await mkdir(results);
    for (const r of reports) await writeFile(path.join(results, `${r.bench}.json`), JSON.stringify(r));
    return { dir, results };
  }

  async function run(args: string[]) {
    try {
      const { stdout, stderr } = await execFileAsync(process.execPath, [scriptPath, ...args]);
      return { code: 0, stdout, stderr };
    } catch (error) {
      const e = error as { code: number; stdout: string; stderr: string };
      return { code: e.code, stdout: e.stdout, stderr: e.stderr };
    }
  }

  it("exits 2, never 0, when there is no baseline for the class", async () => {
    const { dir, results } = await workspace([report("graph_diff", { a: {} })]);
    const out = await run(["--results", results, "--baseline", path.join(dir, "missing.json")]);
    expect(out.code).toBe(2);
    expect(out.stderr).toMatch(/NO BASELINE for runner class macos-latest/);
  });

  it("writes a baseline, then passes a clean run and fails a 2x one (exit 0 then 1)", async () => {
    const { dir, results } = await workspace([report("graph_diff", { a: { min_ns: 8_000_000 } })]);
    const baseline = path.join(dir, "baseline.json");
    expect((await run(["--results", results, "--write-baseline", baseline])).code).toBe(0);
    expect((await run(["--results", results, "--baseline", baseline])).code).toBe(0);

    const slow = await workspace([report("graph_diff", { a: { min_ns: 16_000_000 } })]);
    const failed = await run(["--results", slow.results, "--baseline", baseline]);
    expect(failed.code).toBe(1);
    expect(failed.stderr).toMatch(/FAIL: graph_diff \/ a: min-of-7/);
  });

  it("exits 2 on an empty results directory and on malformed JSON", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "bench-compare-"));
    tempDirs.push(dir);
    const empty = path.join(dir, "empty");
    await mkdir(empty);
    expect((await run(["--results", empty, "--baseline", path.join(dir, "b.json")])).code).toBe(2);
    await writeFile(path.join(empty, "bad.json"), "{not json");
    expect((await run(["--results", empty, "--baseline", path.join(dir, "b.json")])).code).toBe(2);
    expect(() => loadResults(empty)).toThrow(/not valid JSON/);
  });

  it("loads reports from nested extended/ subdirectories alongside top-level reports", async () => {
    const { results } = await workspace([report("graph_diff", { a: {} })]);
    const extendedDir = path.join(results, "extended");
    await mkdir(extendedDir);
    await writeFile(
      path.join(extendedDir, "idle_trim_soak.json"),
      JSON.stringify(report("idle_trim_soak", { post_hibernation: { counters: { tabs: 6 } } })),
    );
    const loaded = loadResults(results);
    expect(Object.keys(loaded).sort()).toEqual(["graph_diff", "idle_trim_soak"]);
  });

  it("exits 2 on a bad command line", async () => {
    expect((await run([])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--write-baseline", "b"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--ratio", "-1"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--resource-ratio", "-1"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--cpu-ratio", "0"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--rss-ratio", "-2"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--disk-ratio", "abc"])).code).toBe(2);
  });

  it("gates per-metric CLI flags (--cpu-ratio, --rss-ratio, --disk-ratio) and competitor_rows completeness", async () => {
    const baseReport = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 50, rss_kib: 40_000, disk_bytes: 500_000, noise_floor_ns: 100_000 },
      },
    });
    const { dir, results } = await workspace([baseReport]);
    const baseline = path.join(dir, "baseline.json");
    expect((await run(["--results", results, "--write-baseline", baseline])).code).toBe(0);

    // Disk regressed 1.3x, RSS spiked 1.6x, CPU steady.
    const diskRegressed = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 52, rss_kib: 64_000, disk_bytes: 650_000, noise_floor_ns: 100_000 },
      },
    });
    const runDir = await workspace([diskRegressed]);
    const failDisk = await run([
      "--results",
      runDir.results,
      "--baseline",
      baseline,
      "--cpu-ratio",
      "1.4",
      "--rss-ratio",
      "1.8",
      "--disk-ratio",
      "1.2",
    ]);
    expect(failDisk.code).toBe(1);
    expect(failDisk.stderr).toMatch(/resource disk_bytes/);
    expect(failDisk.stderr).not.toMatch(/resource rss_kib/);

    const badComp = report(
      "fleet_coordination",
      {
        waylode_10_branches: {
          min_ns: 10_000_000,
          // @ts-expect-error schema-1 resource metrics
          metrics: { cpu_ms: 50, rss_kib: 40_000, disk_bytes: 500_000, noise_floor_ns: 100_000 },
        },
      },
      {
        competitor_rows: {
          competitor_wt_10_branches: {
            n: 3,
            min_ns: 20_000_000,
            metrics: { cpu_ms: 0, rss_kib: 10_000, disk_bytes: 100_000, noise_floor_ns: 50_000 },
          },
        },
      },
    );
    const badCompDir = await workspace([badComp]);
    const failComp = await run(["--results", badCompDir.results, "--baseline", baseline]);
    expect(failComp.code).toBe(1);
    expect(failComp.stderr).toMatch(/competitor_rows \/ competitor_wt_10_branches: missing or non-positive metric cpu_ms/);
  });

  it("writes metrics into baseline and gates resource regressions via --resource-ratio", async () => {
    const baseReport = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 50, rss_kib: 40_000, disk_bytes: 500_000, noise_floor_ns: 100_000 },
      },
    });
    const { dir, results } = await workspace([baseReport]);
    const baseline = path.join(dir, "baseline.json");
    expect((await run(["--results", results, "--write-baseline", baseline])).code).toBe(0);

    const regressedReport = report("fleet_coordination", {
      waylode_10_branches: {
        min_ns: 10_000_000,
        // @ts-expect-error schema-1 resource metrics
        metrics: { cpu_ms: 120, rss_kib: 40_000, disk_bytes: 500_000, noise_floor_ns: 100_000 },
      },
    });
    const slow = await workspace([regressedReport]);
    const passNoGate = await run(["--results", slow.results, "--baseline", baseline]);
    expect(passNoGate.code).toBe(0);
    expect(passNoGate.stdout).toMatch(/resource deltas/);

    const failGated = await run(["--results", slow.results, "--baseline", baseline, "--resource-ratio", "1.5"]);
    expect(failGated.code).toBe(1);
    expect(failGated.stderr).toMatch(/FAIL: fleet_coordination \/ waylode_10_branches: resource cpu_ms/);
  });
  it("flags stale baselines missing cpu_ms, rss_kib, disk_bytes, or noise_floor_ns and rejects dedicated-macos-aarch64 until re-seeded", async () => {
    const dedicatedPath = path.join(baselinesDir, "dedicated-macos-aarch64.json");
    const linuxPath = path.join(baselinesDir, "linux-x86_64.json");
    const macosPath = path.join(baselinesDir, "macos-latest.json");

    const dedicated = JSON.parse(readFileSync(dedicatedPath, "utf8"));
    const dedicatedCheck = checkBaselineSchemaCompleteness(dedicated);
    expect(dedicatedCheck.complete).toBe(false);
    expect(dedicatedCheck.reseedRequired).toBe(true);
    expect(dedicatedCheck.missing.length).toBeGreaterThanOrEqual(6);
    expect(dedicatedCheck.issues.join("\n")).toMatch(/fleet_coordination \/ waylode_10_branches: stale baseline row missing required metrics/);
    expect(dedicatedCheck.issues.join("\n")).toMatch(/cpu_ms, rss_kib, disk_bytes, noise_floor_ns/);

    const dedicatedCli = await run(["--check-baseline", dedicatedPath]);
    expect(dedicatedCli.code).toBe(1);
    expect(dedicatedCli.stderr).toMatch(/FAIL: baseline dedicated-macos-aarch64 is marked reseed_required=true/);
    expect(dedicatedCli.stderr).toMatch(/stale baseline row missing required metrics/);

    // Complete Tier 1 baselines pass --check-baseline.
    expect((await run(["--check-baseline", linuxPath])).code).toBe(0);
    expect((await run(["--check-baseline", macosPath])).code).toBe(0);

    // compare(..., { requireCompleteMetrics: true }) fails closed with code 2 on incomplete fleet_coordination rows.
    const incompleteBaseline = buildBaseline(
      runOf(report("fleet_coordination", { waylode_10_branches: { min_ns: 10_000_000 } })),
    );
    const runResult = runOf(report("fleet_coordination", { waylode_10_branches: { min_ns: 10_000_000 } }));
    const strictVerdict = compare(incompleteBaseline, runResult, { requireCompleteMetrics: true });
    expect(strictVerdict.code).toBe(2);
    expect(strictVerdict.failures.join("\n")).toMatch(/stale baseline row missing required metrics/);
  });
});

describe("committed baselines", () => {
  const files = existsSync(baselinesDir)
    ? readdirSync(baselinesDir).filter((name) => name.endsWith(".json"))
    : [];

  it("exist for at least one runner class", () => {
    expect(files.length).toBeGreaterThan(0);
  });

  it.each(files)("%s is a well-formed schema-1 baseline named for its class", (file) => {
    const baseline = JSON.parse(readFileSync(path.join(baselinesDir, file), "utf8"));
    expect(baseline.schema).toBe(1);
    expect(`${baseline.runner_class}.json`).toBe(file);
    expect(Object.keys(baseline.benches).length).toBeGreaterThan(0);
    for (const [bench, entry] of Object.entries<any>(baseline.benches)) {
      expect(Object.keys(entry.rows).length, bench).toBeGreaterThan(0);
      for (const [name, row] of Object.entries<any>(entry.rows)) {
        expect(row.min_ns, `${bench}/${name}`).toBeGreaterThan(0);
        expect(row.counters, `${bench}/${name}`).toBeTypeOf("object");
      }
    }
  });
});
