import { execFile } from "node:child_process";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import {
  DEFAULT_ALPHA,
  DEFAULT_FLOOR_US,
  DEFAULT_METRIC_FLOOR,
  DEFAULT_RATIO,
  DEFAULT_WINDOW_K,
  SCHEMA,
  appendHistory,
  buildBaseline,
  compare,
  evaluateConfirmation,
  evaluateDistribution,
  hodgesLehmann,
  loadResults,
  mannWhitneyU,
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
  gated_metrics?: string[];
  min_ns: number;
  p50_ns?: number;
  samples_ns?: number[];
  counters: Record<string, number>;
  metrics?: Record<string, number>;
  metric_samples?: Record<string, number[]>;
};

/** Build a realistic 9-sample ascending distribution around `center` (+/- ~2%). */
function spread9(center: number, jitterFrac = 0.02): number[] {
  const offsets = [-1.0, -0.75, -0.5, -0.25, 0, 0.25, 0.5, 0.75, 1.0];
  return offsets.map((o) => Math.max(1, Math.round(center * (1 + o * jitterFrac))));
}

function spreadMetric9(center: number, jitterFrac = 0.03): number[] {
  const offsets = [-1.0, -0.75, -0.5, -0.25, 0, 0.25, 0.5, 0.75, 1.0];
  return offsets.map((o) => Number(Math.max(0, center * (1 + o * jitterFrac)).toFixed(4)));
}

/** A schema-2 report as `benches/common/mod.rs` writes it. */
function report(
  bench: string,
  rows: Record<string, Partial<Row>>,
  overrides: Record<string, unknown> = {},
) {
  const filled: Record<string, Row> = {};
  for (const [name, row] of Object.entries(rows)) {
    const samples_ns = row.samples_ns
      ? [...row.samples_ns].sort((a, b) => a - b)
      : spread9(row.min_ns ?? 1_000_000);
    filled[name] = {
      n: samples_ns.length,
      time_gated: row.time_gated ?? true,
      gated_metrics: row.gated_metrics ?? [],
      min_ns: row.min_ns ?? samples_ns[0],
      p50_ns: row.p50_ns ?? samples_ns[Math.floor(samples_ns.length / 2)],
      samples_ns,
      counters: row.counters ?? { rows: 100 },
      metrics: row.metrics ?? {},
      metric_samples: row.metric_samples ?? {},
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
    smoke: true,
    host: { start: { load: { status: "value", value: [1.5, 1.2, 1.1] } } },
    rows: filled,
    ...overrides,
  };
}

const baselineOf = (...reports: ReturnType<typeof report>[]) =>
  buildBaseline(Object.fromEntries(reports.map((r) => [r.bench, r])));
const runOf = (...reports: ReturnType<typeof report>[]) =>
  Object.fromEntries(reports.map((r) => [r.bench, r]));

describe("statistical primitives: Mann-Whitney U and Hodges-Lehmann", () => {
  it("detects a separated +15% shift with Mann-Whitney U p < 0.01", () => {
    const base = [
      ...spread9(10_000_000, 0.02),
      ...spread9(10_050_000, 0.02),
      ...spread9(9_950_000, 0.02),
      ...spread9(10_020_000, 0.02),
      ...spread9(9_980_000, 0.02),
    ];
    const regressed = spread9(11_600_000, 0.02); // +16%
    const mw = mannWhitneyU(base, regressed);
    const hl = hodgesLehmann(base, regressed);
    expect(mw.pValue).toBeLessThan(DEFAULT_ALPHA);
    expect(hl.ratio).toBeGreaterThan(DEFAULT_RATIO);
    expect(hl.shift).toBeGreaterThan(1_400_000);
    expect(hl.ciLow).toBeLessThanOrEqual(hl.shift);
    expect(hl.ciHigh).toBeGreaterThanOrEqual(hl.shift);
    expect(hl.ciLow).toBeGreaterThan(1_000_000);
    expect(hl.ratioCiLow).toBeGreaterThan(1.1);
  });

  it("handles ties cleanly and returns p = 1 for identical distributions", () => {
    const flat = [100, 100, 100, 100, 100, 100, 100, 100, 100];
    const mw = mannWhitneyU(flat, flat);
    expect(mw.pValue).toBe(1);
    expect(mw.sd).toBe(0);
    const hl = hodgesLehmann(flat, flat);
    expect(hl.shift).toBe(0);
    expect(hl.ratio).toBe(1);
    expect(hl.ciLow).toBe(0);
    expect(hl.ciHigh).toBe(0);
  });

  it("does not flag an improvement (candidate faster than baseline)", () => {
    const base = spread9(10_000_000, 0.02);
    const faster = spread9(7_000_000, 0.02);
    const res = evaluateDistribution(base, faster, { ratio: DEFAULT_RATIO, floor: 50_000, alpha: DEFAULT_ALPHA });
    expect(res.regressed).toBe(false);
    expect(res.mannWhitney.pValue).toBeGreaterThan(0.5);
    expect(res.hodgesLehmann.shift).toBeLessThan(0);
    expect(res.hodgesLehmann.ratio).toBeLessThan(1);
  });

  it("filters a synthetic single-sample outlier spike", () => {
    const base = [
      ...spread9(10_000_000, 0.02),
      ...spread9(10_000_000, 0.02),
      ...spread9(10_000_000, 0.02),
      ...spread9(10_000_000, 0.02),
      ...spread9(10_000_000, 0.02),
    ];
    // 8 normal samples + 1 huge 5x runner spike
    const spiked = [...spread9(10_000_000, 0.02).slice(0, 8), 50_000_000];
    const res = evaluateDistribution(base, spiked, { ratio: DEFAULT_RATIO, floor: 50_000, alpha: DEFAULT_ALPHA });
    expect(res.regressed).toBe(false);
    expect(res.hodgesLehmann.ratio).toBeLessThan(DEFAULT_RATIO);
  });

  it("computes valid ratio and shift even when baseline has zero values (idle wakeups)", () => {
    const zeroBase = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    const noisy = [3.0, 3.2, 3.4, 3.5, 3.6, 3.7, 3.8, 4.0, 4.1];
    const res = evaluateDistribution(zeroBase, noisy, {
      ratio: DEFAULT_RATIO,
      floor: DEFAULT_METRIC_FLOOR,
      alpha: DEFAULT_ALPHA,
    });
    expect(res.regressed).toBe(true);
    expect(res.hodgesLehmann.shift).toBeGreaterThan(DEFAULT_METRIC_FLOOR);
    expect(res.hodgesLehmann.ratio).toBe(Number.POSITIVE_INFINITY);
  });
});

describe("compare: the statistical regression gate", () => {
  const base = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000) } });

  it("fails a synthetic 16% latency regression and marks the bench suspect", () => {
    const slow = report("graph_diff", { "solve 10k": { samples_ns: spread9(11_600_000) } });
    const verdict = compare(baselineOf(base), runOf(slow));
    expect(verdict.code).toBe(1);
    expect(verdict.suspect_benches).toEqual(["graph_diff"]);
    expect(verdict.stat_failures).toHaveLength(1);
    expect(verdict.failures.join("\n")).toMatch(/solve 10k.*HL shift.*1\.16x.*MWU p=/);
  });

  it("passes a noise-level change in either direction and passes a single-sample outlier", () => {
    for (const center of [10_500_000, 9_000_000, 10_000_000]) {
      const verdict = compare(baselineOf(base), runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(center) } })));
      expect(verdict.code, `center ${center}`).toBe(0);
      expect(verdict.failures).toEqual([]);
      expect(verdict.suspect_benches).toEqual([]);
    }
    const spiked = report("graph_diff", {
      "solve 10k": { samples_ns: [...spread9(10_000_000).slice(0, 8), 80_000_000] },
    });
    expect(compare(baselineOf(base), runOf(spiked)).code).toBe(0);
  });

  it("passes an improvement", () => {
    const fast = report("graph_diff", { "solve 10k": { samples_ns: spread9(2_000_000) } });
    expect(compare(baselineOf(base), runOf(fast)).code).toBe(0);
  });

  it("respects the 1.15x ratio boundary", () => {
    const at = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000 * 1.14) } });
    const past = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000 * 1.18) } });
    expect(compare(baselineOf(base), runOf(at)).code).toBe(0);
    expect(compare(baselineOf(base), runOf(past)).code).toBe(1);
  });

  it("does not fail a tiny row on an absolute shift under the 50 us floor", () => {
    const tiny = report("graph_diff", { validate: { samples_ns: spread9(2_000) } });
    const jitter = report("graph_diff", {
      validate: { samples_ns: spread9(2_000 + (DEFAULT_FLOOR_US * 1000) / 2) }, // 13x, but 25 us
    });
    expect(compare(baselineOf(tiny), runOf(jitter)).code).toBe(0);
    const real = report("graph_diff", {
      validate: { samples_ns: spread9(2_000 + DEFAULT_FLOOR_US * 1000 + 10_000) },
    });
    expect(compare(baselineOf(tiny), runOf(real)).code).toBe(1);
  });

  it("gates wakeup metrics (interrupt_wkups_per_s / ctx_switches_per_s) with 1.15x and 2.0/s floor", () => {
    const wakeupBase = report("idle_wakeups", {
      "idle 32 sessions": {
        time_gated: false,
        gated_metrics: ["interrupt_wkups_per_s"],
        samples_ns: spread9(1_500_000_000),
        counters: { sessions: 32 },
        metrics: { interrupt_wkups_per_s: 20.0 },
        metric_samples: { interrupt_wkups_per_s: spreadMetric9(20.0) },
      },
    });
    // Small absolute jump (+1.5/s < 2.0/s floor) on a low-wakeup row passes
    const smallBase = report("idle_wakeups", {
      "idle 0 sessions": {
        time_gated: false,
        gated_metrics: ["interrupt_wkups_per_s"],
        samples_ns: spread9(1_500_000_000),
        counters: { sessions: 0 },
        metrics: { interrupt_wkups_per_s: 2.0 },
        metric_samples: { interrupt_wkups_per_s: spreadMetric9(2.0) },
      },
    });
    const smallBump = report("idle_wakeups", {
      "idle 0 sessions": {
        time_gated: false,
        gated_metrics: ["interrupt_wkups_per_s"],
        samples_ns: spread9(1_500_000_000),
        counters: { sessions: 0 },
        metrics: { interrupt_wkups_per_s: 3.5 },
        metric_samples: { interrupt_wkups_per_s: spreadMetric9(3.5) },
      },
    });
    expect(compare(baselineOf(smallBase), runOf(smallBump)).code).toBe(0);

    // 16% wakeup regression (+3.2/s > 2.0/s floor) fails even though time_gated is false
    const regressed = report("idle_wakeups", {
      "idle 32 sessions": {
        time_gated: false,
        gated_metrics: ["interrupt_wkups_per_s"],
        samples_ns: spread9(1_500_000_000),
        counters: { sessions: 32 },
        metrics: { interrupt_wkups_per_s: 23.4 },
        metric_samples: { interrupt_wkups_per_s: spreadMetric9(23.4) },
      },
    });
    const verdict = compare(baselineOf(wakeupBase), runOf(regressed));
    expect(verdict.code).toBe(1);
    expect(verdict.suspect_benches).toEqual(["idle_wakeups"]);
    expect(verdict.failures.join("\n")).toMatch(/interrupt_wkups_per_s.*HL shift/);
  });

  it("pools a rolling K=5 history window while still gating work counters against the committed anchor", () => {
    const anchor = baselineOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000), counters: { rows: 100 } } }));
    // Build 6 history runs (should trim to last 5) where runner image drifted slightly to ~11.0ms
    let history: ReturnType<typeof appendHistory> | null = null;
    for (let i = 0; i < 6; i += 1) {
      const center = i === 0 ? 9_000_000 : 11_000_000;
      history = appendHistory(
        history,
        runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(center), counters: { rows: 100 } } })),
        { windowK: DEFAULT_WINDOW_K },
      );
    }
    expect(history!.runs).toHaveLength(DEFAULT_WINDOW_K);

    // Candidate at 11.2ms passes against the rolling 5-run history (~11.0ms)
    const okRun = runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(11_200_000), counters: { rows: 100 } } }));
    expect(compare(anchor, okRun, { history }).code).toBe(0);

    // Candidate at 12.9ms (+17% over rolling 11.0ms) fails
    const slowRun = runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(12_900_000), counters: { rows: 100 } } }));
    const slowVerdict = compare(anchor, slowRun, { history });
    expect(slowVerdict.code).toBe(1);
    expect(slowVerdict.failures.join("\n")).toMatch(/5-run history/);

    // Work counter change ALWAYS fails against the committed anchor baseline
    const counterRun = runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(11_000_000), counters: { rows: 99 } } }));
    const counterVerdict = compare(anchor, counterRun, { history });
    expect(counterVerdict.code).toBe(1);
    expect(counterVerdict.counter_failures).toHaveLength(1);
    expect(counterVerdict.failures.join("\n")).toMatch(/work counter rows changed 100 -> 99/);
  });

  it("fails when a work counter changes, even if the time improved", () => {
    const fewer = report("graph_diff", { "solve 10k": { samples_ns: spread9(1_000_000), counters: { rows: 99 } } });
    const verdict = compare(baselineOf(base), runOf(fewer));
    expect(verdict.code).toBe(1);
    expect(verdict.counter_failures).toHaveLength(1);
    expect(verdict.failures.join("\n")).toMatch(/work counter rows changed 100 -> 99/);
  });

  it("fails when a counter appears or disappears", () => {
    const extra = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000), counters: { rows: 100, spawns: 3 } } });
    expect(compare(baselineOf(base), runOf(extra)).failures.join("\n")).toMatch(/spawns changed \(absent\) -> 3/);
    const gone = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000), counters: {} } });
    expect(compare(baselineOf(base), runOf(gone)).failures.join("\n")).toMatch(/rows changed 100 -> \(absent\)/);
  });

  it("does not gate the wall clock of a row that opted out, but still gates its counters", () => {
    const flaky = report("pty", { flood: { time_gated: false, samples_ns: spread9(1_000_000) } });
    const slower = report("pty", { flood: { time_gated: false, samples_ns: spread9(9_000_000) } });
    expect(compare(baselineOf(flaky), runOf(slower)).code).toBe(0);
    const changed = report("pty", { flood: { time_gated: false, samples_ns: spread9(1_000_000), counters: { rows: 1 } } });
    expect(compare(baselineOf(flaky), runOf(changed)).code).toBe(1);
  });

  it("fails when a baselined row or bench disappears unless --only-present is set for shards", () => {
    const two = report("graph_diff", { a: {}, b: {} });
    const one = report("graph_diff", { a: {} });
    expect(compare(baselineOf(two), runOf(one)).failures.join("\n")).toMatch(/graph_diff \/ b: baselined row is missing/);
    const other = report("watcher", { a: {} });
    expect(compare(baselineOf(two), runOf(other)).failures.join("\n")).toMatch(/graph_diff: baselined but produced no report/);
    // Sharded mode skips absent benches (they are verified in the merged finalize job)
    const shardBaseline = baselineOf(two, other);
    expect(compare(shardBaseline, runOf(two), { onlyPresent: true }).code).toBe(0);
  });

  it("notes, rather than fails, a row with no baseline, unless strict", () => {
    const added = report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000) }, fresh: {} });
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
      { "solve 10k": { samples_ns: spread9(10_000_000) } },
      { host: { start: { load: { status: "value", value: [40, 30, 20] } } } },
    );
    const verdict = compare(baselineOf(base), runOf(loaded));
    expect(verdict.notes.join("\n")).toMatch(/host load 40\.0 on 8 cpus/);
  });
});

describe("confirmation re-run verdict logic", () => {
  const base = baselineOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000) } }));

  it("clears a transient runner spike when the confirmation pass succeeds", () => {
    const pass1 = compare(base, runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(12_000_000) } })));
    const pass2 = compare(base, runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(10_100_000) } })));
    const combined = evaluateConfirmation(pass1, pass2);
    expect(combined.code).toBe(0);
    expect(combined.status).toBe("cleared_on_rerun");
    expect(combined.cleared_benches).toEqual(["graph_diff"]);
  });

  it("confirms a reproducible 15%+ regression when both passes fail", () => {
    const pass1 = compare(base, runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(11_800_000) } })));
    const pass2 = compare(base, runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(11_700_000) } })));
    const combined = evaluateConfirmation(pass1, pass2);
    expect(combined.code).toBe(1);
    expect(combined.status).toBe("confirmed_regression");
    expect(combined.confirmed_benches).toEqual(["graph_diff"]);
  });

  it("fails immediately on deterministic work-counter changes without clearing on re-run", () => {
    const pass1 = compare(
      base,
      runOf(report("graph_diff", { "solve 10k": { samples_ns: spread9(10_000_000), counters: { rows: 99 } } })),
    );
    const combined = evaluateConfirmation(pass1, null);
    expect(combined.code).toBe(1);
    expect(combined.status).toBe("deterministic_failure");
  });
});

describe("report validation and baseline building", () => {
  it("rejects a report with no rows, no min, no samples_ns, or the wrong schema", () => {
    expect(() => validateReport({ ...report("x", { a: {} }), rows: {} }, "f")).toThrow(/no rows/);
    expect(() => validateReport({ ...report("x", { a: {} }), schema: 1 }, "f")).toThrow(/schema/);
    const noMin = report("x", { a: {} });
    delete (noMin.rows.a as Partial<Row>).min_ns;
    expect(() => validateReport(noMin, "f")).toThrow(/no min_ns/);
    const noSamples = report("x", { a: {} });
    delete (noSamples.rows.a as Partial<Row>).samples_ns;
    expect(() => validateReport(noSamples, "f")).toThrow(/samples_ns/);
  });

  it("refuses to fold two runner classes into one baseline", () => {
    const mac = report("a", { r: {} });
    const linux = report("b", { r: {} }, { runner_class: "ubuntu-latest" });
    expect(() => buildBaseline(runOf(mac, linux))).toThrow(/span runner classes/);
  });

  it("round-trips: a run compared with the baseline written from it passes", () => {
    const run = runOf(
      report("a", { r: { samples_ns: spread9(5_000_000) } }),
      report("b", { s: { counters: { ops: 3 } } }),
    );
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

  it("writes a baseline, appends history, passes a clean run, and fails a 16% regression with verdict JSON", async () => {
    const { dir, results } = await workspace([report("graph_diff", { a: { samples_ns: spread9(8_000_000) } })]);
    const baseline = path.join(dir, "baseline.json");
    const history = path.join(dir, "history.json");
    const verdictPath = path.join(dir, "verdict.json");

    expect((await run(["--results", results, "--write-baseline", baseline])).code).toBe(0);
    expect((await run(["--results", results, "--append-history", history])).code).toBe(0);
    expect((await run(["--results", results, "--baseline", baseline, "--history", history])).code).toBe(0);

    const slow = await workspace([report("graph_diff", { a: { samples_ns: spread9(9_400_000) } })]);
    const failed = await run([
      "--results",
      slow.results,
      "--baseline",
      baseline,
      "--history",
      history,
      "--verdict-json",
      verdictPath,
    ]);
    expect(failed.code).toBe(1);
    expect(failed.stderr).toMatch(/FAIL: graph_diff \/ a: HL shift/);
    const verdict = JSON.parse(await readFile(verdictPath, "utf8"));
    expect(verdict.suspect_benches).toEqual(["graph_diff"]);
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
    expect((await run([])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--write-baseline", "b"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--ratio", "-1"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--alpha", "2"])).code).toBe(2);
    expect((await run(["--results", "x", "--baseline", "a", "--window-k", "0"])).code).toBe(2);
  });
});

describe("committed baselines", () => {
  const files = existsSync(baselinesDir)
    ? readdirSync(baselinesDir).filter((name) => name.endsWith(".json")).sort()
    : [];

  it("exist for ubuntu-latest, macos-latest, and local-macos-aarch64", () => {
    expect(files).toContain("ubuntu-latest.json");
    expect(files).toContain("macos-latest.json");
    expect(files).toContain("local-macos-aarch64.json");
  });

  it.each(files)("%s is a well-formed schema-2 baseline covering all 24 benches", (file) => {
    const baseline = JSON.parse(readFileSync(path.join(baselinesDir, file), "utf8"));
    expect(baseline.schema).toBe(SCHEMA);
    expect(`${baseline.runner_class}.json`).toBe(file);
    expect(Object.keys(baseline.benches)).toHaveLength(24);
    for (const [bench, entry] of Object.entries<any>(baseline.benches)) {
      expect(Object.keys(entry.rows).length, bench).toBeGreaterThan(0);
      for (const [name, row] of Object.entries<any>(entry.rows)) {
        expect(row.min_ns, `${bench}/${name}`).toBeGreaterThan(0);
        expect(Array.isArray(row.samples_ns), `${bench}/${name}`).toBe(true);
        expect(row.samples_ns.length, `${bench}/${name}`).toBeGreaterThanOrEqual(1);
        expect(row.counters, `${bench}/${name}`).toBeTypeOf("object");
      }
    }
  });
});
