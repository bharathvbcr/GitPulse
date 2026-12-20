// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const WORKFLOW_PATH = path.join(REPO_ROOT, ".github", "workflows", "benches.yml");
const IDLE_TRIM_SOAK_PATH = path.join(REPO_ROOT, "src-tauri", "benches", "idle_trim_soak.rs");
const IDLE_TRIM_LIB_PATH = path.join(REPO_ROOT, "src-tauri", "src", "idle_trim.rs");

interface MatrixEntry {
  os: string;
  runner_class?: string;
  baseline?: string;
}

/** Parse `matrix.include` entries from `.github/workflows/benches.yml`. */
function parseMatrixInclude(yaml: string): MatrixEntry[] {
  const includeBlock = /include:\n((?:[ \t]+.*\n)+)/.exec(yaml);
  if (!includeBlock) return [];
  const entries: MatrixEntry[] = [];
  let current: Partial<MatrixEntry> | null = null;
  for (const rawLine of includeBlock[1].split("\n")) {
    const line = rawLine.replace(/#.*$/, "");
    if (!line.trim()) continue;
    const indent = line.search(/\S/);
    // Stop when dedenting back out of the `include:` list.
    if (indent <= 6) break;
    const itemMatch = /^\s*-\s+([a-z_]+):\s*(.+?)\s*$/.exec(line);
    if (itemMatch) {
      if (current?.os) entries.push(current as MatrixEntry);
      current = { [itemMatch[1]]: itemMatch[2] };
      continue;
    }
    const kvMatch = /^\s+([a-z_]+):\s*(.+?)\s*$/.exec(line);
    if (kvMatch && current) {
      (current as Record<string, string>)[kvMatch[1]] = kvMatch[2];
    }
  }
  if (current?.os) entries.push(current as MatrixEntry);
  return entries;
}

describe("nightly benchmark workflow contract (.github/workflows/benches.yml)", () => {
  const workflow = readFileSync(WORKFLOW_PATH, "utf8");

  it("triggers only on schedule and workflow_dispatch (never pull_request or push)", () => {
    const onBlock = workflow.slice(0, workflow.search(/^jobs:/m));
    expect(onBlock).toMatch(/^\s+schedule:/m);
    expect(onBlock).toMatch(/^\s+workflow_dispatch:/m);
    expect(onBlock).not.toMatch(/^\s+pull_request:/m);
    expect(onBlock).not.toMatch(/^\s+push:/m);
  });

  it("maps every matrix entry to an explicit runner_class and committed baseline without cross-comparing local macOS timings", () => {
    const entries = parseMatrixInclude(workflow);
    expect(entries.length, "benches.yml must define matrix.include entries").toBeGreaterThanOrEqual(2);

    const byOs = new Map(entries.map((entry) => [entry.os, entry]));
    expect(byOs.has("ubuntu-latest")).toBe(true);
    expect(byOs.has("macos-latest")).toBe(true);

    expect(byOs.get("ubuntu-latest")?.runner_class).toBe("linux-x86_64");
    expect(byOs.get("ubuntu-latest")?.baseline).toBe("src-tauri/benches/baselines/linux-x86_64.json");

    expect(byOs.get("macos-latest")?.runner_class).toBe("macos-latest");
    expect(byOs.get("macos-latest")?.baseline).toBe("src-tauri/benches/baselines/macos-latest.json");

    for (const entry of entries) {
      expect(entry.runner_class, `${entry.os} missing runner_class`).toBeTruthy();
      expect(entry.baseline, `${entry.os} missing baseline`).toBeTruthy();
      expect(entry.runner_class).not.toBe("local-macos-aarch64");

      const fullPath = path.join(REPO_ROOT, entry.baseline!);
      expect(existsSync(fullPath), `committed baseline ${entry.baseline} is missing`).toBe(true);
      const parsed = JSON.parse(readFileSync(fullPath, "utf8"));
      expect(parsed.runner_class).toBe(entry.runner_class);
    }

    expect(workflow).toMatch(/GITPULSE_BENCH_RUNNER_CLASS:\s*\$\{\{\s*matrix\.runner_class\s*\}\}/);
  });

  it("fails on missing baselines unless workflow_dispatch bootstrap_baseline is explicitly enabled", () => {
    expect(workflow).toMatch(/bootstrap_baseline:/);
    const compareStep = workflow.slice(workflow.indexOf("Compare against the committed baseline"));
    expect(compareStep).toMatch(/baseline="\$\{\{\s*matrix\.baseline\s*\}\}"/);
    expect(compareStep).toMatch(/BOOTSTRAP_BASELINE/);
    expect(compareStep).toMatch(/exit 1/);
  });

  it("does not swallow extended benchmark failures with || true and uploads bench-results/**/*.json", () => {
    const extendedStepStart = workflow.indexOf("Run extended real-repo and idle-soak benchmarks");
    const uploadStepStart = workflow.indexOf("Upload bench reports");
    const compareStepStart = workflow.indexOf("Compare against the committed baseline");
    expect(extendedStepStart).toBeGreaterThan(-1);
    expect(uploadStepStart).toBeGreaterThan(extendedStepStart);
    expect(compareStepStart).toBeGreaterThan(uploadStepStart);

    const extendedStep = workflow.slice(extendedStepStart, uploadStepStart);
    expect(extendedStep).toContain("--bench idle_trim_soak");
    expect(extendedStep).toContain("--bench real_repo_commit_graph");
    expect(extendedStep).not.toMatch(/\|\|\s*true\b/);
    expect(extendedStep).toMatch(/failed=1/);
    expect(extendedStep).toMatch(/exit "\$failed"/);

    const uploadStep = workflow.slice(uploadStepStart, compareStepStart);
    expect(uploadStep).toMatch(/path:\s*bench-results\/\*\*\/\*\.json/);
  });

  it("uses live macOS physical footprint (proc_pid_rusage) instead of monotonic ru_maxrss in idle_trim_soak", () => {
    const soakSrc = readFileSync(IDLE_TRIM_SOAK_PATH, "utf8");
    const libSrc = readFileSync(IDLE_TRIM_LIB_PATH, "utf8");
    expect(soakSrc).not.toMatch(/ru_maxrss/);
    expect(soakSrc).toMatch(/current_rss_bytes/);
    expect(libSrc).toMatch(/pub fn current_rss_bytes/);
    expect(libSrc).toMatch(/proc_pid_rusage/);
    expect(libSrc).toMatch(/ri_phys_footprint/);
  });
});
