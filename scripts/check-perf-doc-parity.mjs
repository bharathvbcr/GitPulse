#!/usr/bin/env node
/**
 * Verify that Waylode performance claims in README.md, docs/WHY_WAYLODE.md,
 * and docs/RELEASE_NOTES_v0.2.0.md match docs/benchmarks/perf-receipts.json
 * and do not regress to stale or unshipped claims.
 *
 * Exit codes: 0 parity OK · 1 drift detected · 2 missing files / invalid manifest
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { validatePerfReceipts } from "./bench-compare.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_RECEIPTS_PATH = path.join(REPO_ROOT, "docs", "benchmarks", "perf-receipts.json");

const FORBIDDEN_DOC_PATTERNS = [
  { pattern: /~41\s*ms|about\s+41\s*ms/i, reason: "stale ~41 ms 100k-commit lane solve claim" },
  { pattern: /~58\s*ms|about\s+58\s*ms/i, reason: "stale ~58 ms 100k-commit window assembly claim" },
  { pattern: /cow-benchmarks\.yml/i, reason: "reference to non-existent .github/workflows/cow-benchmarks.yml" },
  { pattern: /perf-release-gate\.yml/i, reason: "reference to non-existent perf-release-gate.yml" },
  { pattern: /stress-soak\.yml/i, reason: "reference to non-existent stress-soak.yml" },
  { pattern: /--bench\s+(?:merge_train|governor_load)\b/i, reason: "reference to non-existent bench target" },
];

/**
 * Verify doc parity against `perf-receipts.json`.
 * @param {{ repoRoot?: string, receiptsPath?: string }} [options]
 * @returns {{ ok: boolean, errors: string[] }}
 */
export function checkPerfDocParity(options = {}) {
  const repoRoot = options.repoRoot ?? REPO_ROOT;
  const receiptsPath = options.receiptsPath ?? path.join(repoRoot, "docs", "benchmarks", "perf-receipts.json");
  /** @type {string[]} */
  const errors = [];

  if (!existsSync(receiptsPath)) {
    return { ok: false, errors: [`Missing receipt manifest: ${receiptsPath}`] };
  }
  const receipts = JSON.parse(readFileSync(receiptsPath, "utf8"));
  const schemaErrors = validatePerfReceipts(receipts, { repoRoot, verifyPaths: true });
  for (const err of schemaErrors) errors.push(`perf-receipts.json: ${err}`);

  const cg = receipts.commit_graph ?? {};
  const laneMs = `${cg.syntheticLaneSolveLinearMs} ms`;
  const assemblyMs = `${cg.assemblyMs} ms`;
  const e2eWarmMs = `${cg.totalEndToEndWarmMs} ms`;

  const targets = [
    { rel: "README.md", requireTimings: true, requireAwakeTick: true },
    { rel: "docs/WHY_WAYLODE.md", requireTimings: true },
    { rel: "docs/RELEASE_NOTES_v0.2.0.md", requireSeedDevmapQual: true, requireWebglCaveat: true },
  ];

  for (const target of targets) {
    const abs = path.join(repoRoot, target.rel);
    if (!existsSync(abs)) {
      errors.push(`Missing doc file: ${target.rel}`);
      continue;
    }
    const text = readFileSync(abs, "utf8");

    for (const { pattern, reason } of FORBIDDEN_DOC_PATTERNS) {
      if (pattern.test(text)) {
        errors.push(`${target.rel}: contains ${reason}`);
      }
    }

    if (target.requireTimings) {
      if (!text.includes(laneMs)) {
        errors.push(`${target.rel}: missing manifest 100k lane-solve timing (${laneMs})`);
      }
      if (!text.includes(assemblyMs)) {
        errors.push(`${target.rel}: missing manifest 100k assembly timing (${assemblyMs})`);
      }
      if (!text.includes(e2eWarmMs)) {
        errors.push(`${target.rel}: missing manifest 100k warm E2E timing (${e2eWarmMs})`);
      }
    }

    if (target.requireAwakeTick) {
      if (!text.includes("IDLE_AUTO_AGENTS_TICK") || !/5\s*s/.test(text)) {
        errors.push(`${target.rel}: must qualify the 5 s IDLE_AUTO_AGENTS_TICK loop for background/idle polling`);
      }
    }

    if (target.requireSeedDevmapQual) {
      if (!/1\.2\s*s/.test(text) || !/debug/i.test(text)) {
        errors.push(`${target.rel}: seedDevmap must be qualified as a ~1.2 s debug run`);
      }
      if (!/2\.5\s*s/.test(text) || !/stale/i.test(text)) {
        errors.push(`${target.rel}: seedDevmap must note the ~2.5 s stale window`);
      }
      if (!/284\s*MB/.test(text) || !/VACUUM INTO/.test(text) || !/unmeasured/i.test(text)) {
        errors.push(`${target.rel}: seedDevmap must note unmeasured 284 MB VACUUM INTO live-WAL path`);
      }
    }

    if (target.requireWebglCaveat) {
      if (!/WebGL/i.test(text) || !/A\/B benchmark/i.test(text)) {
        errors.push(`${target.rel}: must retain the WebGL A/B benchmark pending caveat`);
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  try {
    const result = checkPerfDocParity();
    if (!result.ok) {
      for (const err of result.errors) console.error(`FAIL: ${err}`);
      process.exitCode = 1;
    } else {
      console.log("OK: README.md, docs/WHY_WAYLODE.md, and docs/RELEASE_NOTES_v0.2.0.md match docs/benchmarks/perf-receipts.json");
    }
  } catch (error) {
    console.error(`check-perf-doc-parity: ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 2;
  }
}
