import { describe, expect, it } from "vitest";
import {
  filterEnvKeys,
  gitignoreLabel,
  gitignoreTone,
  parityStatusLabel,
  summarizeReport,
  worktreeDriftCount,
  type EnvKeyEntry,
  type EnvParityReport,
} from "./types";

const sampleKeys: EnvKeyEntry[] = [
  { key: "API_KEY", line_number: 1, status: "matched", in_template: true },
  { key: "DB_URL", line_number: null, status: "missing", in_template: true },
  { key: "DEBUG_FLAG", line_number: 4, status: "extra", in_template: false },
  { key: "REDIS_URL", line_number: 2, status: "empty", in_template: true },
];

describe("env parity helpers", () => {
  it("filters keys by status and case-insensitive search query", () => {
    expect(filterEnvKeys(sampleKeys, "all", "")).toHaveLength(4);
    expect(filterEnvKeys(sampleKeys, "missing", "").map((k) => k.key)).toEqual(["DB_URL"]);
    expect(filterEnvKeys(sampleKeys, "all", "url").map((k) => k.key)).toEqual([
      "DB_URL",
      "REDIS_URL",
    ]);
    expect(filterEnvKeys(sampleKeys, "empty", "redis").map((k) => k.key)).toEqual(["REDIS_URL"]);
  });

  it("summarizes totals across worktrees", () => {
    const report: EnvParityReport = {
      repo_path: "/repo",
      scanned_at_ms: 1_700_000_000_000,
      worktrees: [
        {
          worktree_path: "/repo",
          name: "repo",
          branch: "main",
          is_main: true,
          template_file: ".env.example",
          template_from_main: false,
          files: [
            {
              relative_path: ".env",
              is_template: false,
              gitignore_status: "ignored",
              keys: sampleKeys,
              matched_count: 1,
              missing_count: 1,
              extra_count: 1,
              empty_count: 1,
              malformed_lines: [],
              unverified: false,
            },
          ],
          missing_total: 1,
          extra_total: 1,
          empty_total: 1,
          unignored_count: 0,
          tracked_count: 0,
          unverified_count: 0,
        },
        {
          worktree_path: "/repo-wt",
          name: "repo-wt",
          branch: "feat/x",
          is_main: false,
          template_file: ".env.example",
          template_from_main: true,
          files: [],
          missing_total: 2,
          extra_total: 0,
          empty_total: 0,
          unignored_count: 1,
          tracked_count: 1,
          unverified_count: 1,
        },
      ],
    };

    expect(summarizeReport(report)).toEqual({
      worktrees: 2,
      files: 1,
      missing: 3,
      extra: 1,
      empty: 1,
      unignored: 1,
      tracked: 1,
      unverified: 1,
    });
    expect(worktreeDriftCount(report.worktrees[0])).toBe(3);
  });

  it("maps gitignore and parity labels and tones accurately", () => {
    expect(gitignoreLabel("ignored")).toBe("Ignored");
    expect(gitignoreLabel("unignored")).toBe("Unignored");
    expect(gitignoreLabel("tracked")).toBe("Tracked");
    expect(gitignoreLabel("unverified")).toBe("Unverified");

    expect(gitignoreTone("ignored", false)).toBe("success");
    expect(gitignoreTone("unignored", false)).toBe("warning");
    expect(gitignoreTone("tracked", false)).toBe("danger");
    expect(gitignoreTone("tracked", true)).toBe("neutral");

    expect(parityStatusLabel("matched")).toBe("Matched");
    expect(parityStatusLabel("missing")).toBe("Missing");
    expect(parityStatusLabel("extra")).toBe("Extra");
    expect(parityStatusLabel("empty")).toBe("Empty");
  });
});
