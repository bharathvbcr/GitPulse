import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// ADVERSARY (W5a, ft-67f95e2d item 5): `bench-compare` fails a run on a changed
// work counter or a time over the ratio on a gated row. Both new benches have
// every time row `.ungated()`, so the counters are the whole gate. A counter
// that is a constant of the bench's own input (`NOTICES`, `SESSIONS`, `CALLS`,
// the payload length) cannot move when the code under test gets slower or stops
// delivering, so a bench whose counters are all inputs gates nothing.
//
// Measured, 2026-10-27 (docs/PERFORMANCE.md is not edited by this test):
// `alerts::try_offer` slowed by a 200 us sleep (119 ms -> 15.3 s at min) and
// `gitpulse-hook` by a 100 ms sleep (7.5 ms -> 119 ms at min) both compared
// "OK: 2 benches, 8 rows within 1.5x" against a baseline of the clean run.

const benches = join(dirname(fileURLToPath(import.meta.url)), "..", "src-tauri", "benches");

/** What a counter's value may be and still be a property of the bench's input. */
const INPUT_ONLY = /^(?:[A-Z][A-Z0-9_]*|stdin_bytes|\w+\.len\(\))(?: as u64)?$/;

function counters(source: string): { name: string; value: string }[] {
  return [...source.matchAll(/\.counter\(\s*"([^"]+)"\s*,\s*([^)]*?)\)(?=\s*[.;])/g)].map((m) => ({ name: m[1], value: m[2].trim() }));
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const perf = readFileSync(join(root, "docs", "PERFORMANCE.md"), "utf8");
const workflow = readFileSync(join(root, ".github", "workflows", "benches.yml"), "utf8");

describe("docs/PERFORMANCE.md says what benches.yml does", () => {
  it("compares dynamically against prior green artifacts on main without an exit 0 bypass", () => {
    // No static-baseline exit 0 bypass remains in the workflow.
    expect(workflow).not.toMatch(/Bench baseline not committed/);
    expect(workflow).not.toMatch(/exit 0/);

    // Read-only permissions: contents: read + actions: read, never contents: write.
    expect(workflow).toMatch(/^permissions:\n(?:  [a-z-]+: read\n)+/m);
    expect(workflow).toMatch(/^  contents: read$/m);
    expect(workflow).toMatch(/^  actions: read$/m);
    expect(workflow).not.toMatch(/^\s*contents:\s*write\b/m);

    // Triggers stay on schedule + workflow_dispatch (with bootstrap_baseline), never pull_request.
    const onBlock = /^on:\n([\s\S]*?)\nconcurrency:/m.exec(workflow)?.[1] ?? "";
    expect(onBlock).toMatch(/^  schedule:/m);
    expect(onBlock).toMatch(/^  workflow_dispatch:/m);
    expect(onBlock).toMatch(/bootstrap_baseline:/);
    expect(onBlock).not.toMatch(/^  pull_request/m);

    // Fetches prior green artifact from main, builds /tmp/prior-baseline.json,
    // fails closed with exit 2 when absent, and compares strictly unless
    // workflow_dispatch explicitly sets bootstrap_baseline == true.
    expect(workflow).toMatch(/workflows\/benches\.yml\/runs\?branch=main&status=success/);
    expect(workflow).toMatch(/--write-baseline \/tmp\/prior-baseline\.json/);
    expect(workflow).toMatch(/--results bench-results --baseline \/tmp\/prior-baseline\.json/);
    expect(workflow).toMatch(/exit 2/);
    expect(workflow).toMatch(
      /!\(github\.event_name == 'workflow_dispatch' && inputs\.bootstrap_baseline == true\)/,
    );

    // docs/PERFORMANCE.md matches the dynamic-artifact and bootstrap_baseline contract.
    expect(perf).toMatch(/bootstrap_baseline=true/);
    expect(perf).toMatch(/prior-baseline\.json/);
    expect(perf).toMatch(/--write-baseline\b/);
    expect(perf).toMatch(/--baseline\b/);
    expect(perf).not.toMatch(/prints a notice that no baseline is committed, and compares\s+nothing/);
    expect(perf).not.toMatch(/does not name\s+`graph_spawns` or `churn_spawns`/);
  });

  it("runs every shared-harness benchmark in benches.yml", () => {
    const sharedHarnessBenches = readdirSync(benches)
      .filter((name) => name.endsWith(".rs"))
      .filter((name) => /\bmod common;/.test(readFileSync(join(benches, name), "utf8")))
      .map((name) => name.replace(/\.rs$/, ""))
      .sort();

    const workflowBenches = (/^\s*BENCHES:\s*(.+)$/m.exec(workflow)?.[1] ?? "")
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .sort();

    expect(sharedHarnessBenches).toHaveLength(21);
    expect(workflowBenches).toEqual(sharedHarnessBenches);
  });

  it("gives the notify bench the card its own section is filed under", () => {
    const heading = /### `gitpulse-hook notify` by stdin size \((S1-\d+)\)/.exec(perf)?.[1];
    const row = /^\| `notify_stdin_bench` \|.*\((S1-\d+)\) \|$/m.exec(perf)?.[1];
    expect(heading, "the notify section lost its card tag").toBeDefined();
    expect(row, "the notify bench row carries no card tag").toBeDefined();
    expect(row).toBe(heading);
  });
});

describe("a registered bench that is entirely ungated must gate something that can move", () => {
  for (const bench of ["alerts_worker_throughput", "notify_stdin_bench"]) {
    it(`${bench} has a gated counter that is measured, not an input of the bench`, () => {
      const source = readFileSync(join(benches, `${bench}.rs`), "utf8");
      const all = counters(source);
      expect(all.length, `${bench} declares no counters`).toBeGreaterThan(0);
      const ungated = source.includes(".ungated()");
      const measured = all.filter((counter) => !INPUT_ONLY.test(counter.value));
      expect(
        measured,
        `${bench}: every gated counter is a constant of the bench's input (${all.map((c) => `${c.name}=${c.value}`).join(", ")}), ` +
          `and its time rows are ${ungated ? "ungated" : "gated"}, so bench-compare cannot fail it`,
      ).not.toHaveLength(0);
    });
  }
});
