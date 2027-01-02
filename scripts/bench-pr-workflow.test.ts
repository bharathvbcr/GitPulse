// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  DEFAULT_ARMS,
  REQUIRED_STAGES,
  parseArgs,
  renderMarkdownReport,
  schedule,
  summarize,
  validatePrWorkflowReport,
} from "./bench-pr-workflow.mjs";
import { loadMatrix, main as parityMatrixMain, validateMatrix } from "./parity-matrix.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const BASELINE_JSON = path.join(REPO_ROOT, "docs/parity/runs/2026-12-29-linux-pr-workflow.json");
const BASELINE_MD = path.join(REPO_ROOT, "docs/parity/runs/2026-12-29-linux-pr-workflow.md");

describe("bench-pr-workflow helpers", () => {
  it("rotates the starting arm across interleaved rounds", () => {
    const rounds = schedule(["waylode", "github-web"], 5);
    expect(rounds).toHaveLength(5);
    for (const round of rounds) expect([...round].sort()).toEqual(["github-web", "waylode"]);
    expect(rounds.map((r) => r[0])).toEqual(["waylode", "github-web", "waylode", "github-web", "waylode"]);
  });

  it("summarizes min, median, max, and spread", () => {
    expect(summarize([10, 30, 20, 50, 40])).toEqual({
      n: 5,
      min: 10,
      median: 30,
      max: 50,
      spread: 40,
    });
    expect(summarize([])).toBeNull();
  });

  it("parses CLI arguments and rejects invalid flags", () => {
    expect(parseArgs(["--json", "out.json"])).toMatchObject({ json: "out.json", rounds: 5 });
    expect(parseArgs(["--json", "out.json", "--rounds", "7", "--md", "out.md"])).toMatchObject({
      json: "out.json",
      md: "out.md",
      rounds: 7,
    });
    expect(() => parseArgs([])).toThrow("--json is required");
    expect(() => parseArgs(["--json", "out.json", "--rounds", "0"])).toThrow("above 0");
    expect(() => parseArgs(["--json", "out.json", "--bogus", "1"])).toThrow("unknown argument");
  });

  it("includes both Waylode and GitHub web UI in default arms", () => {
    expect(DEFAULT_ARMS.map((a) => a.id)).toEqual(["waylode", "github-web"]);
  });
});

describe("PR workflow baseline and parity matrix contract", () => {
  it("commits a valid 5-round baseline JSON and companion Markdown report", () => {
    expect(existsSync(BASELINE_JSON), `Missing ${BASELINE_JSON}`).toBe(true);
    expect(existsSync(BASELINE_MD), `Missing ${BASELINE_MD}`).toBe(true);

    const report = JSON.parse(readFileSync(BASELINE_JSON, "utf8"));
    expect(validatePrWorkflowReport(report)).toEqual([]);
    expect(report.rounds).toBeGreaterThanOrEqual(5);

    const md = readFileSync(BASELINE_MD, "utf8");
    expect(md).toContain("2026-12-29-linux-pr-workflow.json");
    expect(md).toContain("Open pull request");
    expect(md).toContain("Inspect diff & submit review");
    expect(md).toContain("Post & resolve inline comment");
    expect(md).toContain("Triage failing CI check");
    expect(md).toContain("Merge pull request");
    expect(md).toContain("Read this before quoting a number");
    expect(renderMarkdownReport(report, "2026-12-29-linux-pr-workflow.json")).toContain("Total discrete steps");
  });

  it("fails validation when required baseline fields or workflow stages are missing", () => {
    const valid = JSON.parse(readFileSync(BASELINE_JSON, "utf8"));

    const missingHost = structuredClone(valid);
    delete missingHost.host;
    expect(validatePrWorkflowReport(missingHost).join("\n")).toContain("host metadata");

    const tooFewRounds = structuredClone(valid);
    tooFewRounds.rounds = 3;
    expect(validatePrWorkflowReport(tooFewRounds).join("\n")).toContain("rounds must be an integer >= 5");

    const missingStage = structuredClone(valid);
    missingStage.stages = REQUIRED_STAGES.filter((s) => s !== "triage_failing_ci");
    delete missingStage.results[0].stages.triage_failing_ci;
    const stageProblems = validatePrWorkflowReport(missingStage).join("\n");
    expect(stageProblems).toContain("triage_failing_ci");

    const missingSpread = structuredClone(valid);
    delete missingSpread.results[0].total_ms.spread;
    expect(validatePrWorkflowReport(missingSpread).join("\n")).toContain("total_ms.spread");

    const missingArm = structuredClone(valid);
    missingArm.results = missingArm.results.filter((r: { app: string }) => r.app !== "github-web");
    expect(validatePrWorkflowReport(missingArm).join("\n")).toContain("github-web");
  });

  it("defines perf.pr_steps and perf.pr_open_to_merge with evidence='run' and passes parity-matrix --check", async () => {
    const matrix = loadMatrix(REPO_ROOT);
    const perfArea = matrix.criteria.areas.find((a: { id: string }) => a.id === "perf");
    expect(perfArea).toBeDefined();

    for (const id of ["perf.pr_steps", "perf.pr_open_to_merge"]) {
      const criterion = perfArea.criteria.find((c: { id: string }) => c.id === id);
      expect(criterion, `criteria.json missing ${id}`).toBeDefined();
      expect(criterion.evidence).toBe("run");

      const cell = matrix.products.waylode.cells[id];
      expect(cell, `waylode.json missing ${id}`).toBeDefined();
      expect(cell.status).not.toBe("unverified");
      expect(cell.sources).toContain("run-pr-workflow");
    }

    expect(matrix.products.waylode.sources["run-pr-workflow"]).toMatchObject({
      kind: "run",
      path: "docs/parity/runs/2026-12-29-linux-pr-workflow.json",
    });

    expect(validateMatrix(matrix)).toEqual([]);
    expect(await parityMatrixMain(["--check"], REPO_ROOT)).toBe(0);
  });
});
