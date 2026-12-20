import { describe, expect, it } from "vitest";
import { discoverLocalOssTools, renderParityMarkdown } from "./bench-competitor-parity.mjs";

describe("bench-competitor-parity", () => {
  it("discovers free local OSS tools without requiring paid accounts", () => {
    const tools = discoverLocalOssTools("/nonexistent/waylode");
    expect(tools.some((t) => t.id === "git" && t.version !== null)).toBe(true);
    expect(tools.every((t) => t.license.includes("OSS"))).toBe(true);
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
