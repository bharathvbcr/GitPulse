// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { rmSync } from "node:fs";
import {
  buildFleetFixture,
  discoverFleetOssTools,
  main,
  renderFleetMarkdown,
  runPlainGitLanding,
} from "./bench-fleet-competitor.mjs";

describe("bench-fleet-competitor", () => {
  it("discovers free local OSS tools with zero paid accounts", () => {
    const tools = discoverFleetOssTools();
    expect(tools.some((t) => t.id === "git" && t.version !== null)).toBe(true);
    expect(tools.every((t) => t.license.includes("OSS"))).toBe(true);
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
