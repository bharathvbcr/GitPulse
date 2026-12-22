// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildFleetFixture,
  discoverFleetOssTools,
  main,
  parseArgs,
  renderFleetMarkdown,
  runPlainGitLanding,
  selectCompetitorTool,
  worktrunkBin,
} from "./bench-fleet-competitor.mjs";

const scriptPath = fileURLToPath(new URL("./bench-fleet-competitor.mjs", import.meta.url));

// Each fleet is 10 real worktrees, a git process apiece: over 6 s on a Windows
// runner, past the 5 s default.
describe("bench-fleet-competitor", { timeout: 60_000 }, () => {
  it("discovers free local OSS tools with zero paid accounts and marks jj non-plain-Git", () => {
    const tools = discoverFleetOssTools();
    expect(tools.some((t) => t.id === "git" && t.version !== null)).toBe(true);
    expect(tools.every((t) => t.license.includes("OSS"))).toBe(true);
    const jj = tools.find((t) => t.id === "jj");
    expect(jj?.plain_git_compatible).toBe(false);
    const gitTown = tools.find((t) => t.id === "git-town");
    expect(gitTown?.plain_git_compatible).toBe(true);
  });

  it("excludes jj from competitor execution and supports --tool <git-town|gtr|wt|auto>", () => {
    expect(parseArgs(["--tool", "git-town"]).tool).toBe("git-town");
    expect(parseArgs(["--tool", "wt"]).tool).toBe("wt");
    expect(parseArgs(["--tool", "gtr"]).tool).toBe("gtr");
    expect(parseArgs([]).tool).toBe("auto");

    const withJjOnly = [
      { id: "git", name: "Plain Git", bin: "git", license: "GPL-2.0 (OSS)", plain_git_compatible: true, version: "git version 2.45.0" },
      { id: "jj", name: "Jujutsu (jj)", bin: "jj", license: "Apache-2.0 (OSS)", plain_git_compatible: false, version: "jj 0.25.0" },
      { id: "git-town", name: "Git Town", bin: "git-town", license: "MIT (OSS)", plain_git_compatible: true, version: null },
      { id: "gtr", name: "git-worktree-runner (gtr)", bin: "gtr", license: "MIT (OSS)", plain_git_compatible: true, version: null },
      { id: "wt", name: "worktrunk (wt)", bin: "wt", license: "MIT (OSS)", plain_git_compatible: true, version: null },
    ];
    expect(() => selectCompetitorTool("jj", withJjOnly)).toThrow(/non-Git VCS/);
    const autoFallback = selectCompetitorTool("auto", withJjOnly);
    expect(autoFallback.tool).toBe("plain-git");
    expect(autoFallback.fallback).toBe(true);
    expect(autoFallback.missingTools).toEqual(["git-town", "wt", "gtr"]);
    expect(() => selectCompetitorTool("git-town", withJjOnly)).toThrow(/not installed on PATH/);

    const withGitTown = withJjOnly.map((t) =>
      t.id === "git-town" ? { ...t, version: "Git Town 24.3.0" } : t,
    );
    const autoPicked = selectCompetitorTool("auto", withGitTown);
    expect(autoPicked.tool).toBe("git-town");
    expect(autoPicked.fallback).toBe(false);
  });

  it("never takes Windows Terminal, which is what `wt` is on Windows, for worktrunk", () => {
    expect(worktrunkBin("win32")).toBe("git-wt");
    expect(worktrunkBin("darwin")).toBe("wt");
    expect(worktrunkBin("linux")).toBe("wt");
    expect(discoverFleetOssTools().find((t) => t.id === "wt")?.bin).toBe(worktrunkBin());
  });

  // The stand-in is a bash script found through its shebang, which Windows cannot spawn.
  it.skipIf(process.platform === "win32")("executes a selected plain-Git OSS worktree manager (wt) in both --adapter and standalone modes", () => {
    const tmpBin = mkdtempSync(path.join(os.tmpdir(), "fleet-wt-shim-"));
    const outDir = mkdtempSync(path.join(os.tmpdir(), "fleet-wt-out-"));
    const fixture = buildFleetFixture(10);
    try {
      // Minimal executable shim for `wt` that verifies --version, list, and merge <target> --branch <branch>
      const wtBin = path.join(tmpBin, "wt");
      writeFileSync(
        wtBin,
        `#!/usr/bin/env bash
set -euo pipefail
if [[ "$1" == "--version" ]]; then
  echo "wt 0.9.0-test"
  exit 0
fi
if [[ "$1" == "list" ]]; then
  git worktree list
  exit 0
fi
if [[ "$1" == "merge" ]]; then
  shift
  target="$1"; shift
  branch=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --branch) branch="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  git merge --no-ff --no-edit "$branch"
  exit $?
fi
exit 1
`,
      );
      chmodSync(wtBin, 0o755);

      const env = { ...process.env, PATH: `${tmpBin}:${process.env.PATH}` };
      const adapterRes = spawnSync(
        process.execPath,
        [scriptPath, "--tool", "wt", "--adapter", "--repo", fixture.main, "--branches", "10", "--target", "fleet/target"],
        { encoding: "utf8", env },
      );
      expect(adapterRes.status, adapterRes.stderr).toBe(0);
      const adapterJson = JSON.parse(adapterRes.stdout);
      expect(adapterJson.tool).toBe("wt");
      expect(adapterJson.landed_branches).toBe(8);
      expect(adapterJson.lost_or_conflicting_work).toBe(2);
      expect(adapterJson.cpu_ms).toBeGreaterThan(0);
      expect(adapterJson.rss_kib).toBeGreaterThan(0);
      expect(adapterJson.disk_bytes).toBeGreaterThan(0);

      const jsonOut = path.join(outDir, "fleet.json");
      const mdOut = path.join(outDir, "fleet.md");
      const standaloneRes = spawnSync(
        process.execPath,
        [scriptPath, "--tool", "wt", "--scales", "10", "--rounds", "2", "--smoke", "--json", jsonOut, "--markdown", mdOut],
        { encoding: "utf8", env },
      );
      expect(standaloneRes.status, standaloneRes.stderr).toBe(0);
      const standaloneJson = JSON.parse(readFileSync(jsonOut, "utf8"));
      expect(standaloneJson.methodology.selected_tool).toBe("wt");
      expect(standaloneJson.methodology.fallback_to_plain_git).toBe(false);
      expect(standaloneJson.rows.competitor_wt_10_branches).toBeDefined();
      expect(standaloneJson.rows.competitor_wt_10_branches.counters.landed_branches).toBe(8);
      const md = readFileSync(mdOut, "utf8");
      expect(md).toContain("Selected competitor tool**: `wt`");
      expect(md).toContain("competitor_wt_10_branches");
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
      rmSync(tmpBin, { recursive: true, force: true });
      rmSync(outDir, { recursive: true, force: true });
    }
  });

  it("materializes all worktrees with seeded conflicts and runs adapter mode", () => {
    const fixture = buildFleetFixture(10);
    try {
      expect(fixture.worktrees.length).toBe(10);
      expect(fixture.setupSteps).toBe(20);
      expect(fixture.diskBytes).toBeGreaterThan(0);

      const res = runPlainGitLanding(fixture.main, 10, "fleet/target");
      expect(res.landed_branches).toBe(8);
      expect(res.lost_or_conflicting_work).toBe(2);
      expect(res.landed_branches + res.lost_or_conflicting_work).toBe(10);
      expect(res.collisions_caught_before_landing).toBe(0);
      expect(res.cpu_ms).toBeGreaterThan(0);
      expect(res.rss_kib).toBeGreaterThan(0);
      expect(res.disk_bytes).toBeGreaterThan(0);
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  });

  it("renders a Markdown comparison report with full fleet metrics", () => {
    const md = renderFleetMarkdown({
      runner_class: "local-linux-x86_64",
      os: "linux",
      arch: "x86_64",
      cpu_count: 4,
      methodology: {
        scales: [10],
        paid_accounts_required: 0,
        tools_detected: [
          { id: "git", name: "Plain Git", version: "git version 2.43.0" },
          { id: "jj", name: "Jujutsu (jj)", version: null },
        ],
      },
      rows: {
        competitor_plain_git_10_branches: {
          n: 3,
          min_ns: 45_000_000,
          p95_ns: 52_000_000,
          counters: {
            setup_steps: 20,
            landed_branches: 8,
            lost_or_conflicting_work: 2,
            collisions_caught_before_landing: 0,
          },
          metrics: {
            cpu_ms: 12.5,
            rss_kib: 42000,
            disk_bytes: 512000,
            noise_floor_ns: 150_000,
          },
        },
      },
    });
    expect(md).toContain("Paid accounts required**: `0`");
    expect(md).toContain("not installed / not measured");
    expect(md).toContain("competitor_plain_git_10_branches");
    expect(md).toContain("45.00");
  });

  it("executes standalone smoke comparison on 10 branches and exits 0", () => {
    const code = main(["--scales", "10", "--rounds", "2", "--smoke"]);
    expect(code).toBe(0);
  });
});
