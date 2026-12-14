import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  MIN_ROUNDS,
  POST_BUILD_RATIO_GATE,
  VALID_FS_IDS,
  formatBytes,
  median,
  mergeFragments,
  renderMarkdownTable,
  validateManifest,
} from "./cow-cache-benchmark.mjs";

describe("cow-cache-benchmark harness", () => {
  it("validates the committed docs/benchmarks/cow-cache-benchmark.json manifest", () => {
    const manifestPath = fileURLToPath(
      new URL("../docs/benchmarks/cow-cache-benchmark.json", import.meta.url),
    );
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    expect(validateManifest(manifest, { strict: true })).toEqual([]);
    expect(manifest.filesystems.map((f) => f.id)).toEqual(VALID_FS_IDS);
  });

  it("merges per-OS fragments and enforces the 50% post-build CoW gate", () => {
    const merged = mergeFragments(
      [
        {
          id: "apfs",
          status: "verified",
          measured_at: "2026-12-14",
          commit_sha: "abc1234",
          rounds: MIN_ROUNDS,
          high_load: false,
          pre_build_private_bytes: 1_800_000,
          post_build_private_bytes: 900_000_000,
          cold_build_bytes: 3_000_000_000,
          logical_target_bytes: 66_000_000_000,
          post_build_ratio: 0.3,
          clone_fallback_byte_copy: false,
        },
        {
          id: "ext4",
          status: "verified",
          measured_at: "2026-12-14",
          commit_sha: "abc1234",
          rounds: MIN_ROUNDS,
          high_load: false,
          pre_build_private_bytes: 0,
          post_build_private_bytes: 3_000_000_000,
          cold_build_bytes: 3_000_000_000,
          logical_target_bytes: 3_000_000_000,
          post_build_ratio: 1.0,
          clone_fallback_byte_copy: false,
        },
      ],
      { commitSha: "abc1234", generatedAt: "2026-12-14T00:00:00Z" },
    );

    expect(validateManifest(merged, { strict: true })).toEqual([]);

    // Regressing post-build private bytes past 50% of cold build on a CoW volume fails validation.
    merged.filesystems[0].post_build_private_bytes = 1_800_000_000;
    merged.filesystems[0].post_build_ratio = 0.6;
    const errors = validateManifest(merged, { strict: true });
    expect(errors.some((e) => e.includes("exceeds 50% gate"))).toBe(true);
  });

  it("rejects high-load runners, require_clone violations, and <5 verified rounds", () => {
    const merged = mergeFragments(
      [
        {
          id: "btrfs",
          status: "verified",
          measured_at: "2026-12-14",
          commit_sha: "abc1234",
          rounds: 3,
          high_load: true,
          pre_build_private_bytes: 1_000_000,
          post_build_private_bytes: 500_000_000,
          cold_build_bytes: 3_000_000_000,
          logical_target_bytes: 3_000_000_000,
          post_build_ratio: 0.1667,
          clone_fallback_byte_copy: true,
        },
      ],
      { commitSha: "abc1234", generatedAt: "2026-12-14T00:00:00Z" },
    );

    const errors = validateManifest(merged, { strict: true });
    expect(errors.some((e) => e.includes("rounds >= 5"))).toBe(true);
    expect(errors.some((e) => e.includes("high_load"))).toBe(true);
    expect(errors.some((e) => e.includes("require_clone"))).toBe(true);
  });

  it("renders a deterministic Markdown benchmark table linked to the manifest", () => {
    const manifestPath = fileURLToPath(
      new URL("../docs/benchmarks/cow-cache-benchmark.json", import.meta.url),
    );
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    const md = renderMarkdownTable(manifest);
    expect(md).toContain("| macOS | APFS |");
    expect(md).toContain("| Linux | Btrfs |");
    expect(md).toContain("| Windows | ReFS |");
    expect(md).toContain("docs/benchmarks/cow-cache-benchmark.json");
    expect(POST_BUILD_RATIO_GATE).toBe(0.5);
    expect(median([10, 30, 20])).toBe(20);
    expect(formatBytes(1_800_000)).toBe("1.8 MB");
    expect(formatBytes(26_700_000_000)).toBe("26.7 GB");
  });
});
