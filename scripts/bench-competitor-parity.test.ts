// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildParityCases,
  discoverLocalOssTools,
  main,
  renderParityMarkdown,
} from "./bench-competitor-parity.mjs";

describe("bench-competitor-parity", () => {
  it("discovers free local OSS tools without requiring paid accounts", () => {
    const tools = discoverLocalOssTools("/nonexistent/waylode");
    expect(tools.some((t) => t.id === "git" && t.version !== null)).toBe(true);
    expect(tools.every((t) => t.license.includes("OSS"))).toBe(true);
  });

  it("fails loudly when --require-waylode is set and waylode binary is absent", () => {
    const tools = discoverLocalOssTools("/nonexistent/waylode");
    expect(() =>
      buildParityCases(tools, "/tmp/repo", { requireWaylode: true }),
    ).toThrow(/waylode binary not found/);

    const code = main(["--require-waylode", "--waylode-bin", "/nonexistent/waylode"]);
    expect(code).toBe(2);
  });

  it("includes mandatory Waylode status + commit-graph cases and runnable headless OSS competitors", () => {
    const tools = [
      { id: "git", binary: "git", version: "git version 2.50.0", headless_runnable: true },
      { id: "waylode", binary: "/tmp/waylode", version: "local build", headless_runnable: true },
      { id: "git-town", binary: "git-town", version: "24.3.0", headless_runnable: true },
      { id: "gix", binary: "gix", version: "0.42.0", headless_runnable: true },
      { id: "lazygit", binary: "lazygit", version: "0.44.0", headless_runnable: false },
    ];
    const cases = buildParityCases(tools, "/tmp/repo", { requireWaylode: true });
    const names = cases.map((c) => c.name);
    expect(names).toContain("git log --topo-order -n 2000");
    expect(names).toContain("git status --porcelain=v2");
    expect(names).toContain("waylode status --json");
    expect(names).toContain("waylode commit-graph --limit 2000 --json");
    expect(names).toContain("git-town status");
    expect(names).toContain("gix status");
    // TUI-only lazygit is not silently run as a headless CLI case.
    expect(names).not.toContain("lazygit");
  });

  it("renders a methodology Markdown table showing zero paid accounts", () => {
    const md = renderParityMarkdown({
      commit: "1234567890abcdef",
      runner_class: "linux-x86_64",
      os: "linux",
      arch: "x86_64",
      cpu_count: 4,
      methodology: {
        repo: "GitPulse",
        interleaved_ab: true,
        noise_floor_ns: 120_000,
      },
      rows: {
        "git log --topo-order -n 2000": {
          n: 3,
          min_ns: 12_000_000,
          p50_ns: 13_000_000,
          p95_ns: 14_000_000,
          spread_ns: 2_000_000,
          counters: { output_bytes: 123456 },
        },
      },
    });
    expect(md).toContain("Paid accounts required**: `0`");
    expect(md).toContain("git log --topo-order -n 2000");
    expect(md).toContain("12.00 ms");
  });
});
