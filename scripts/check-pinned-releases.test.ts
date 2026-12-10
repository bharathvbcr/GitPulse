import { describe, expect, it } from "vitest";
import {
  parsePinnedReleases,
  parseWorkflowRevs,
  validatePinnedReleases,
} from "./check-pinned-releases.mjs";

const GOOD_REV_A = "50c59247868fa3ffa0a9958ffefe97ce8e29e918";
const GOOD_REV_B = "1b32e25ad3fdc3a9ceb7100a345b0fa885d6526f";
const GOOD_SHA = "a".repeat(64);

describe("check-pinned-releases", () => {
  it("parses empty PINNED_RELEASES cleanly", () => {
    const pins = parsePinnedReleases("pub const PINNED_RELEASES: &[PinnedRelease] = &[];");
    expect(pins).toEqual([]);
  });

  it("parses populated PINNED_RELEASES entries", () => {
    const src = `
pub const PINNED_RELEASES: &[PinnedRelease] = &[
    PinnedRelease {
        tool: "devmap",
        version: "v0.3.0",
        target: "aarch64-apple-darwin",
        asset_name: "devcouncil-analysis-v0.3.0-aarch64-apple-darwin.tar.xz",
        format: AssetFormat::TarXz,
        sha256: "${GOOD_SHA}",
    },
];`;
    const pins = parsePinnedReleases(src);
    expect(pins).toHaveLength(1);
    expect(pins[0]).toEqual({
      tool: "devmap",
      version: "v0.3.0",
      target: "aarch64-apple-darwin",
      asset_name: "devcouncil-analysis-v0.3.0-aarch64-apple-darwin.tar.xz",
      format: "TarXz",
      sha256: GOOD_SHA,
    });
  });

  it("validates DEVMAP_REV and MANVI_REV lockstep between release.yml and ci.yml", () => {
    const revs = { devmap: GOOD_REV_A, manvi: GOOD_REV_B };
    expect(validatePinnedReleases([], revs, revs).ok).toBe(true);
    const drifted = validatePinnedReleases([], revs, {
      devmap: "0".repeat(40),
      manvi: GOOD_REV_B,
    });
    expect(drifted.ok).toBe(false);
    expect(drifted.errors[0]).toContain("DEVMAP_REV mismatch");
  });

  it("rejects malformed SHA-256, duplicate targets, and manvi Windows pins", () => {
    const revs = { devmap: GOOD_REV_A, manvi: GOOD_REV_B };
    const bad = validatePinnedReleases(
      [
        {
          tool: "manvi",
          version: "v0.1.0",
          target: "x86_64-pc-windows-msvc",
          asset_name: "manvi-v0.1.0-windows-amd64.exe",
          format: "Raw",
          sha256: "NOT-A-SHA",
        },
        {
          tool: "devmap",
          version: "v0.3.0",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "devmap-v0.3.0-linux.tar.xz",
          format: "TarXz",
          sha256: GOOD_SHA,
        },
        {
          tool: "devmap",
          version: "v0.3.0",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "devmap-v0.3.0-linux.tar.xz",
          format: "TarXz",
          sha256: GOOD_SHA,
        },
      ],
      revs,
      revs,
    );
    expect(bad.ok).toBe(false);
    expect(bad.errors.some((e) => e.includes("Windows"))).toBe(true);
    expect(bad.errors.some((e) => e.includes("64 lowercase hex"))).toBe(true);
    expect(bad.errors.some((e) => e.includes("duplicate"))).toBe(true);
  });

  it("parses workflow revisions from YAML", () => {
    const parsed = parseWorkflowRevs(`
env:
  DEVMAP_REV: ${GOOD_REV_A}
  MANVI_REV: ${GOOD_REV_B}
`);
    expect(parsed).toEqual({ devmap: GOOD_REV_A, manvi: GOOD_REV_B });
  });
});
