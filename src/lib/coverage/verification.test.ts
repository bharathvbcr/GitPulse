import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CoverageVerificationDrawer from "../components/CoverageVerificationDrawer.svelte";
import {
  formatSignedLineDelta,
  formatSignedPercentDelta,
  formatVerificationDeltaSummary,
  formatVerificationTrigger,
} from "./verification";
import type { CoverageVerificationHistory } from "./types";

const sampleHistory: CoverageVerificationHistory = {
  repo_path: "/repos/demo",
  active_session_id: null,
  runs: [
    {
      id: "cov-2",
      recorded_at_ms: 1_700_000_120_000,
      trigger: "session_exited",
      session_id: "term-7",
      session_launcher: "claude",
      session_status: "exited",
      overall: { lines_found: 100, lines_hit: 82, percentage: 82.0 },
      languages: [
        { language: "TypeScript", color_hex: "#3178c6", files: 2, lines_found: 100, lines_hit: 82, percentage: 82.0 },
      ],
      artifact_paths: ["coverage/lcov.info"],
      truncated: false,
      delta: {
        overall_percentage_delta: 12.0,
        overall_lines_hit_delta: 12,
        overall_lines_found_delta: 0,
        languages: [
          {
            language: "TypeScript",
            previous_percentage: 70.0,
            current_percentage: 82.0,
            percentage_delta: 12.0,
            lines_hit_delta: 12,
            lines_found_delta: 0,
          },
        ],
        files: [
          {
            path: "src/app.ts",
            language: "TypeScript",
            previous_percentage: 60.0,
            current_percentage: 84.0,
            percentage_delta: 24.0,
            lines_hit_delta: 12,
            lines_found_delta: 0,
            status: "improved",
          },
        ],
        total_changed_files: 1,
      },
    },
    {
      id: "cov-1",
      recorded_at_ms: 1_700_000_000_000,
      trigger: "session_started",
      session_id: "term-7",
      session_launcher: "claude",
      session_status: "running",
      overall: { lines_found: 100, lines_hit: 70, percentage: 70.0 },
      languages: [
        { language: "TypeScript", color_hex: "#3178c6", files: 2, lines_found: 100, lines_hit: 70, percentage: 70.0 },
      ],
      artifact_paths: ["coverage/lcov.info"],
      truncated: false,
      delta: null,
    },
  ],
};

describe("coverage verification formatting", () => {
  it("formats signed percentage and line deltas", () => {
    expect(formatSignedPercentDelta(4.5)).toBe("+4.5%");
    expect(formatSignedPercentDelta(-2.0)).toBe("-2.0%");
    expect(formatSignedPercentDelta(0)).toBe("0.0%");
    expect(formatSignedLineDelta(1)).toBe("+1 line");
    expect(formatSignedLineDelta(-3)).toBe("-3 lines");
    expect(formatSignedLineDelta(0)).toBe("0 lines");
  });

  it("formats trigger labels and delta summaries", () => {
    expect(formatVerificationTrigger("artifact_changed")).toBe("Artifact updated");
    expect(formatVerificationTrigger("session_exited")).toBe("Session exited");
    const summary = formatVerificationDeltaSummary(sampleHistory.runs[0]);
    expect(summary).toContain("82.0% (82/100 lines)");
    expect(summary).toContain("+12.0% (+12 lines)");
    expect(summary).toContain("src/app.ts (improved)");
  });
});

describe("CoverageVerificationDrawer", () => {
  it("renders collapsed summary and expanded run history with changed files and retry button", () => {
    const collapsed = render(CoverageVerificationDrawer, {
      props: {
        history: sampleHistory,
        open: false,
        onRetry: () => {},
        onSelectFile: () => {},
      },
    });
    expect(collapsed.body).toContain("Verification history");
    expect(collapsed.body).toContain("2 runs");
    expect(collapsed.body).toContain("+12.0%");
    expect(collapsed.body).toContain("Try again with agent");

    const expanded = render(CoverageVerificationDrawer, {
      props: {
        history: sampleHistory,
        open: true,
        onRetry: () => {},
        onSelectFile: () => {},
      },
    });
    expect(expanded.body).toContain("Session exited");
    expect(expanded.body).toContain("Session started");
    expect(expanded.body).toContain("src/app.ts");
    expect(expanded.body).toContain("TypeScript +12.0%");
  });
});
