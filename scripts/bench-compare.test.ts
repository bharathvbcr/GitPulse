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
  DEFAULT_MAD_K,
  DEFAULT_MAX_LOAD_RATIO,
  DEFAULT_RATIO,
  SCHEMA,
  buildBaseline,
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

type Row = {
  n: number;
  time_gated?: boolean;
  min_ns: number;
  p50_ns: number;
  mad_ns: number;
  counters: Record<string, number>;
  metrics?: Record<string, number>;
  metric_mad?: Record<string, number>;
  gated_metrics?: Record<string, number>;
};

type Schema1Row = { n: number; time_gated?: boolean; min_ns: number; counters: Record<string, number> };

/** A schema-2 report as `benches/common/mod.rs` writes it. */
function report(
  bench: string,
  rows: Record<string, Partial<Row>>,
  overrides: Record<string, unknown> = {},
) {
  const filled: Record<string, Row> = {};
  for (const [name, row] of Object.entries(rows)) {
    const min_ns = row.min_ns ?? 1_000_000;
    const p50_ns = row.p50_ns ?? min_ns;
    filled[name] = {
      n: 7,
      time_gated: true,
      min_ns,
      p50_ns,
      mad_ns: 0,
      counters: { rows: 100 },
      metrics: {},
      metric_mad: {},
      gated_metrics: {},
      ...row,
    };
  }
  return {
    schema: SCHEMA,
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

/** A legacy schema-1 report for backward-compatibility tests. */
function reportV1(
  bench: string,
  rows: Record<string, Partial<Schema1Row>>,
  overrides: Record<string, unknown> = {},
) {
  const filled: Record<string, Schema1Row> = {};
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

const baselineOf = (...reports: Array<ReturnType<typeof report> | ReturnType<typeof reportV1>>) =>
  buildBaseline(Object.fromEntries(reports.map((r) => [r.bench, r])));
const runOf = (...reports: Array<ReturnType<typeof report> | ReturnType<typeof reportV1>>) =>
  Object.fromEntries(reports.map((r) => [r.bench, r]));

describe("compare: the schema-2 statistical regression gate", () => {
  const base = report("graph_diff", {
    "solve 10k": { min_ns: 9_800_000, p50_ns: 10_000_000, mad_ns: 200_000 },
  });

  it("fails a synthetic 25% latency regression in p50 when it exceeds 3x combined MAD", () => {
    const slow = report("graph_diff", {
      "solve 10k": { min_ns: 12_000_000, p50_ns: 12_500_000, mad_ns: 200_000 },
    });
    const verdict = compare(baselineOf(base), runOf(slow));
    expect(verdict.code).toBe(1);
    expect(verdict.failures.join("\n")).toMatch(/solve 10k.*p50-of-7.*1\.25x/);
  });

  it("passes jitter within 3x combined MAD even when it exceeds the 1.20x ratio", () => {
    const noisyBase = report("graph_diff", {
      "solve 10k": { min_ns: 9_000_000, p50_ns: 10_000_000, mad_ns: 1_000_000 },
    });
    // +25% (2.5 ms) exceeds 1.20x and 50 us floor, but is <= 3 * hypot(1ms, 1ms) (~4.24 ms)
    const jitter = report("graph_diff", {
      "solve 10k": { min_ns: 11_000_000, p50_ns: 12_500_000, mad_ns: 1_000_000 },
    });
    const verdict = compare(baselineOf(noisyBase), runOf(jitter));
    expect(verdict.code).toBe(0);
    expect(verdict.failures).toEqual([]);

    // Beyond 3 * hypot(1ms, 0) = 3.0 ms with 0 run MAD fails
    const real = report("graph_diff", {
      "solve 10k": { min_ns: 12_900_000, p50_ns: 13_100_000, mad_ns: 0 },
    });
    expect(compare(baselineOf(noisyBase), runOf(real)).code).toBe(1);
  });

  it("passes a noise-level change in either direction", () => {
    for (const p50_ns of [10_800_000, 9_000_000, 10_000_000]) {
      const verdict = compare(
        baselineOf(base),
        runOf(report("graph_diff", { "solve 10k": { p50_ns, mad_ns: 200_000 } })),
      );
      expect(verdict.code, `p50_ns ${p50_ns}`).toBe(0);
      expect(verdict.failures).toEqual([]);
    }
  });

  it("passes an improvement", () => {
    const fast = report("graph_diff", { "solve 10k": { p50_ns: 2_000_000, mad_ns: 50_000 } });
    expect(compare(baselineOf(base), runOf(fast)).code).toBe(0);
  });

  it("fails exactly past the documented ratio when MAD is zero", () => {
    const zeroMad = report("graph_diff", { "solve 10k": { p50_ns: 10_000_000, mad_ns: 0 } });
    const at = report("graph_diff", { "solve 10k": { p50_ns: 10_000_000 * DEFAULT_RATIO, mad_ns: 0 } });
    const past = report("graph_diff", {
      "solve 10k": { p50_ns: 10_000_000 * DEFAULT_RATIO + 1_000, mad_ns: 0 },
    });
    expect(compare(baselineOf(zeroMad), runOf(at)).code).toBe(0);
    expect(compare(baselineOf(zeroMad), runOf(past)).code).toBe(1);
  });

  it("does not fail a tiny row on an absolute change under the floor", () => {
    const tiny = report("graph_diff", { validate: { min_ns: 2_000, p50_ns: 2_000, mad_ns: 0 } });
    const jitter = report("graph_diff", {
      validate: { p50_ns: 2_000 + (DEFAULT_FLOOR_US * 1000) / 2, mad_ns: 0 }, // 13.5x, but 25 us
    });
    expect(compare(baselineOf(tiny), runOf(jitter)).code).toBe(0);
    const real = report("graph_diff", {
      validate: { p50_ns: 2_000 + DEFAULT_FLOOR_US * 1000 + 1, mad_ns: 0 },
    });
    expect(compare(baselineOf(tiny), runOf(real)).code).toBe(1);
  });

  it("fails when a work counter changes, even if the time improved", () => {
    const fewer = report("graph_diff", {
      "solve 10k": { p50_ns: 1_000_000, counters: { rows: 99 } },
    });
    const verdict = compare(baselineOf(base), runOf(fewer));
    expect(verdict.code).toBe(1);
    expect(verdict.failures.join("\n")).toMatch(/work counter rows changed 100 -> 99/);
  });

  it("fails when a counter appears or disappears", () => {
    const extra = report("graph_diff", {
      "solve 10k": { p50_ns: 10_000_000, counters: { rows: 100, spawns: 3 } },
    });
    expect(compare(baselineOf(base), runOf(extra)).failures.join("\n")).toMatch(
      /spawns changed \(absent\) -> 3/,
    );
    const gone = report("graph_diff", { "solve 10k": { p50_ns: 10_000_000, counters: {} } });
    expect(compare(baselineOf(base), runOf(gone)).failures.join("\n")).toMatch(
      /rows changed 100 -> \(absent\)/,
    );
  });

  it("does not gate the wall clock of a row that opted out, but still gates its counters", () => {
    const flaky = report("pty", { flood: { time_gated: false, p50_ns: 1_000_000 } });
    const slower = report("pty", { flood: { time_gated: false, p50_ns: 9_000_000 } });
    expect(compare(baselineOf(flaky), runOf(slower)).code).toBe(0);
    const changed = report("pty", {
      flood: { time_gated: false, p50_ns: 1_000_000, counters: { rows: 1 } },
    });
    expect(compare(baselineOf(flaky), runOf(changed)).code).toBe(1);
  });

  it("gates idle-wakeup metrics with ratio, MAD noise floor, and 2.0/s absolute floor", () => {
    const wakeBase = report("idle_wakeups", {
      "idle 8 sessions": {
        time_gated: false,
        p50_ns: 1_500_000_000,
        counters: { sessions: 8 },
        metrics: { interrupt_wkups_per_s: 20.0 },
        metric_mad: { interrupt_wkups_per_s: 0.5 },
        gated_metrics: { interrupt_wkups_per_s: 2.0 },
      },
    });
    // 25% regression (+5.0/s > 2.0/s floor and > 3 * hypot(0.5, 0.5) = 2.12/s) -> FAIL
    const regressed = report("idle_wakeups", {
      "idle 8 sessions": {
        time_gated: false,
        p50_ns: 1_500_000_000,
        counters: { sessions: 8 },
        metrics: { interrupt_wkups_per_s: 25.0 },
        metric_mad: { interrupt_wkups_per_s: 0.5 },
        gated_metrics: { interrupt_wkups_per_s: 2.0 },
      },
    });
    const failVerdict = compare(baselineOf(wakeBase), runOf(regressed));
    expect(failVerdict.code).toBe(1);
    expect(failVerdict.failures.join("\n")).toMatch(
      /idle 8 sessions: gated metric interrupt_wkups_per_s 25\.00 vs baseline 20\.00 \(1\.25x/,
    );

    // Within 3 * MAD when noisy -> PASS
    const noisy = report("idle_wakeups", {
      "idle 8 sessions": {
        time_gated: false,
        p50_ns: 1_500_000_000,
        counters: { sessions: 8 },
        metrics: { interrupt_wkups_per_s: 25.0 },
        metric_mad: { interrupt_wkups_per_s: 2.0 },
        gated_metrics: { interrupt_wkups_per_s: 2.0 },
      },
    });
    expect(compare(baselineOf(wakeBase), runOf(noisy)).code).toBe(0);

    // Small baseline where +1.5/s is 2.5x but under the 2.0/s domain floor -> PASS
    const quietBase = report("idle_wakeups", {
      "idle 0 sessions": {
        time_gated: false,
        counters: { sessions: 0 },
        metrics: { ctx_switches_per_s: 1.0 },
        metric_mad: { ctx_switches_per_s: 0.1 },
        gated_metrics: { ctx_switches_per_s: 2.0 },
      },
    });
    const underFloor = report("idle_wakeups", {
      "idle 0 sessions": {
        time_gated: false,
        counters: { sessions: 0 },
        metrics: { ctx_switches_per_s: 2.5 },
        metric_mad: { ctx_switches_per_s: 0.1 },
        gated_metrics: { ctx_switches_per_s: 2.0 },
      },
    });
    expect(compare(baselineOf(quietBase), runOf(underFloor)).code).toBe(0);

    // Missing gated metric fails
    const missing = report("idle_wakeups", {
      "idle 8 sessions": {
        time_gated: false,
        counters: { sessions: 8 },
        metrics: {},
        metric_mad: {},
        gated_metrics: {},
      },
    });
    expect(compare(baselineOf(wakeBase), runOf(missing)).failures.join("\n")).toMatch(
      /gated metric interrupt_wkups_per_s is missing/,
    );
  });

  it("fails when a baselined row or bench disappears", () => {
    const two = report("graph_diff", { a: {}, b: {} });
    const one = report("graph_diff", { a: {} });
    expect(compare(baselineOf(two), runOf(one)).failures.join("\n")).toMatch(
      /graph_diff \/ b: baselined row is missing/,
    );
    const other = report("watcher", { a: {} });
    expect(compare(baselineOf(two), runOf(other)).failures.join("\n")).toMatch(
      /graph_diff: baselined but produced no report/,
    );
  });

  it("notes, rather than fails, a row with no baseline, unless strict", () => {
    const added = report("graph_diff", { "solve 10k": { p50_ns: 10_000_000 }, fresh: {} });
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

  it("says when the host was loaded, so a slow wall clock is read for what it is", () => {
    const loaded = report(
      "graph_diff",
      { "solve 10k": { p50_ns: 10_000_000 } },
      { host: { start: { load: { status: "value", value: [40, 30, 20] } } } },
    );
    const verdict = compare(baselineOf(base), runOf(loaded));
    expect(verdict.notes.join("\n")).toMatch(/host load 40\.0 on 8 cpus/);
  });

  it("maintains schema-1 backward compatibility by falling back to min_ns", () => {
    const v1Base = reportV1("graph_diff", { "solve 10k": { min_ns: 10_000_000 } });
    const v1Slow = reportV1("graph_diff", { "solve 10k": { min_ns: 12_500_000 } });
    const v1Ok = reportV1("graph_diff", { "solve 10k": { min_ns: 11_000_000 } });

    const okVerdict = compare(baselineOf(v1Base), runOf(v1Ok));
    expect(okVerdict.code).toBe(0);
    expect(okVerdict.notes.join("\n")).toMatch(/schema-1 compatibility mode/);

    const failVerdict = compare(baselineOf(v1Base), runOf(v1Slow));
    expect(failVerdict.code).toBe(1);
    expect(failVerdict.failures.join("\n")).toMatch(/min-of-7.*1\.25x/);

    // Schema-2 run against a schema-1 baseline also works cleanly
    const v2Run = report("graph_diff", { "solve 10k": { min_ns: 10_500_000, p50_ns: 11_000_000 } });
    expect(compare(baselineOf(v1Base), runOf(v2Run)).code).toBe(0);
  });
});

describe("report validation and baseline building", () => {
  it("rejects a report with no rows, missing required fields, or an unsupported schema", () => {
    expect(() => validateReport({ ...report("x", { a: {} }), rows: {} }, "f")).toThrow(/no rows/);
    expect(() => validateReport({ ...report("x", { a: {} }), schema: 99 }, "f")).toThrow(/schema/);
    const noMin = report("x", { a: {} });
    delete (noMin.rows.a as Partial<Row>).min_ns;
    expect(() => validateReport(noMin, "f")).toThrow(/no min_ns/);
    const noP50 = report("x", { a: {} });
    delete (noP50.rows.a as Partial<Row>).p50_ns;
    expect(() => validateReport(noP50, "f")).toThrow(/no p50_ns/);
    const noMad = report("x", { a: {} });
    delete (noMad.rows.a as Partial<Row>).mad_ns;
    expect(() => validateReport(noMad, "f")).toThrow(/no mad_ns/);
    const missingGated = report("x", { a: { gated_metrics: { wakeups: 2.0 }, metrics: {} } });
    expect(() => validateReport(missingGated, "f")).toThrow(/absent from metrics/);
  });

  it("refuses to fold two runner classes into one baseline", () => {
    const mac = report("a", { r: {} });
    const linux = report("b", { r: {} }, { runner_class: "ubuntu-latest" });
    expect(() => buildBaseline(runOf(mac, linux))).toThrow(/span runner classes/);
  });

  it("rejects loaded-host captures by default and allows explicit --max-load-ratio override", () => {
    const loaded = report(
      "graph_diff",
      { a: { p50_ns: 5_000_000 } },
      { cpu_count: 8, host: { start: { load: { status: "value", value: [12.0, 10.0, 9.0] } } } },
    );
    expect(() => buildBaseline(runOf(loaded))).toThrow(/exceeds --max-load-ratio 1/);
    const allowed = buildBaseline(runOf(loaded), { maxLoadRatio: 2.0 });
    expect(allowed.schema).toBe(SCHEMA);
    expect(allowed.benches.graph_diff.load1).toBe(12.0);
  });

  it("round-trips: a run compared with the baseline written from it passes", () => {
    const run = runOf(
      report("a", { r: { min_ns: 4_800_000, p50_ns: 5_000_000, mad_ns: 100_000 } }),
      report("b", {
        s: {
          counters: { ops: 3 },
          metrics: { interrupt_wkups_per_s: 1.5 },
          metric_mad: { interrupt_wkups_per_s: 0.2 },
          gated_metrics: { interrupt_wkups_per_s: 2.0 },
        },
      }),
    );
    const baseline = buildBaseline(run);
    expect(baseline.schema).toBe(SCHEMA);
    expect(baseline.benches.a.rows.r.p50_ns).toBe(5_000_000);
    expect(baseline.benches.a.rows.r.mad_ns).toBe(100_000);
    expect(baseline.benches.b.rows.s.gated_metrics.interrupt_wkups_per_s).toEqual({
      p50: 1.5,
      mad: 0.2,
      floor: 2.0,
    });
    expect(compare(baseline, run).code).toBe(0);
  });
});

describe("the CLI", () => {
  async function workspace(reports: Array<ReturnType<typeof report> | ReturnType<typeof reportV1>>) {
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

  it("writes a baseline, passes a clean run, and fails a 25% latency and 25% wakeup regression (exit 0 then 1)", async () => {
    const { dir, results } = await workspace([
      report("graph_diff", { a: { min_ns: 7_800_000, p50_ns: 8_000_000, mad_ns: 100_000 } }),
      report("idle_wakeups", {
        "idle 8 sessions": {
          time_gated: false,
          p50_ns: 1_500_000_000,
          mad_ns: 5_000_000,
          metrics: { interrupt_wkups_per_s: 20.0 },
          metric_mad: { interrupt_wkups_per_s: 0.4 },
          gated_metrics: { interrupt_wkups_per_s: 2.0 },
        },
      }),
    ]);
    const baseline = path.join(dir, "baseline.json");
    expect((await run(["--results", results, "--write-baseline", baseline])).code).toBe(0);
    expect((await run(["--results", results, "--baseline", baseline])).code).toBe(0);

    const slow = await workspace([
      report("graph_diff", { a: { min_ns: 9_800_000, p50_ns: 10_000_000, mad_ns: 100_000 } }),
      report("idle_wakeups", {
        "idle 8 sessions": {
          time_gated: false,
          p50_ns: 1_500_000_000,
          mad_ns: 5_000_000,
          metrics: { interrupt_wkups_per_s: 25.0 },
          metric_mad: { interrupt_wkups_per_s: 0.4 },
          gated_metrics: { interrupt_wkups_per_s: 2.0 },
        },
      }),
    ]);
    const failed = await run(["--results", slow.results, "--baseline", baseline]);
    expect(failed.code).toBe(1);
    expect(failed.stderr).toMatch(/FAIL: graph_diff \/ a: p50-of-7/);
    expect(failed.stderr).toMatch(/FAIL: idle_wakeups \/ idle 8 sessions: gated metric interrupt_wkups_per_s/);
  });

  it("exits 2 on --write-baseline when host load exceeds --max-load-ratio, and succeeds with override", async () => {
    const { dir, results } = await workspace([
      report(
        "graph_diff",
        { a: { p50_ns: 8_000_000 } },
        { cpu_count: 4, host: { start: { load: { status: "value", value: [6.0, 5.0, 4.0] } } } },
      ),
    ]);
    const baseline = path.join(dir, "baseline.json");
    const rejected = await run(["--results", results, "--write-baseline", baseline]);
    expect(rejected.code).toBe(2);
    expect(rejected.stderr).toMatch(/exceeds --max-load-ratio/);

    const overridden = await run([
      "--results",
      results,
      "--write-baseline",
      baseline,
      "--max-load-ratio",
      "2.0",
    ]);
    expect(overridden.code).toBe(0);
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

  it("exits 2 on a bad command line", async () => {
    expect(DEFAULT_MAD_K).toBe(3.0);
    expect(DEFAULT_MAX_LOAD_RATIO).toBe(1.0);
    expect((await run([])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--write-baseline", "b"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--ratio", "-1"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--mad-k", "-1"])).code).toBe(2);
    expect((await run(["--results", "x", "--write-baseline", "b", "--max-load-ratio", "0"])).code).toBe(2);
  });
});

describe("committed baselines", () => {
  const files = existsSync(baselinesDir)
    ? readdirSync(baselinesDir).filter((name) => name.endsWith(".json"))
    : [];

  it("exist for at least one runner class", () => {
    expect(files.length).toBeGreaterThan(0);
  });

  it.each(files)("%s is a well-formed baseline named for its class", (file) => {
    const baseline = JSON.parse(readFileSync(path.join(baselinesDir, file), "utf8"));
    expect([1, SCHEMA]).toContain(baseline.schema);
    expect(`${baseline.runner_class}.json`).toBe(file);
    expect(Object.keys(baseline.benches).length).toBeGreaterThan(0);
    for (const [bench, entry] of Object.entries<any>(baseline.benches)) {
      expect(Object.keys(entry.rows).length, bench).toBeGreaterThan(0);
      for (const [name, row] of Object.entries<any>(entry.rows)) {
        expect(row.min_ns, `${bench}/${name}`).toBeGreaterThan(0);
        expect(row.counters, `${bench}/${name}`).toBeTypeOf("object");
        if (baseline.schema === SCHEMA) {
          expect(row.p50_ns, `${bench}/${name}`).toBeGreaterThan(0);
          expect(row.mad_ns, `${bench}/${name}`).toBeGreaterThanOrEqual(0);
        }
      }
    }
  });
});
