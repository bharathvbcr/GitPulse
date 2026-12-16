import { describe, expect, it } from "vitest";
import {
  parseLfsPointer,
  extractLfsPointerDiff,
  formatLfsSize,
  shortOid,
  describeLfsSummary,
  type LfsStatus,
} from "./lfs";

describe("Git LFS pointer parser and diff detector", () => {
  const VALID_OID = "a".repeat(64);
  const VALID_OID_2 = "b".repeat(64);

  it("parses a canonical Git LFS v1 pointer", () => {
    const raw = [
      "version https://git-lfs.github.com/spec/v1",
      `oid sha256:${VALID_OID}`,
      "size 123456",
      "",
    ].join("\n");

    const pointer = parseLfsPointer(raw);
    expect(pointer).toEqual({
      version: "https://git-lfs.github.com/spec/v1",
      oid: VALID_OID,
      size: 123456,
    });

    const legacyRaw = [
      "version https://hawser.github.com/spec/v1",
      `oid sha256:${VALID_OID}`,
      "size 512",
      "",
    ].join("\n");
    expect(parseLfsPointer(legacyRaw)).toEqual({
      version: "https://hawser.github.com/spec/v1",
      oid: VALID_OID,
      size: 512,
    });
  });

  it("rejects malformed pointers and non-pointer text", () => {
    expect(parseLfsPointer("hello world")).toBeNull();
    expect(
      parseLfsPointer(
        "version https://git-lfs.github.com/spec/v1\noid sha256:nothex\nsize 10\n",
      ),
    ).toBeNull();
    expect(
      parseLfsPointer(
        `version https://git-lfs.github.com/spec/v1\noid sha256:${VALID_OID}\nsize -5\n`,
      ),
    ).toBeNull();
  });

  it("extracts old and new pointers from a modified LFS diff", () => {
    const diffText = [
      "diff --git a/assets/hero.png b/assets/hero.png",
      "index 1111111..2222222 100644",
      "--- a/assets/hero.png",
      "+++ b/assets/hero.png",
      "@@ -1,3 +1,3 @@",
      " version https://git-lfs.github.com/spec/v1",
      `-oid sha256:${VALID_OID}`,
      "-size 1024",
      `+oid sha256:${VALID_OID_2}`,
      "+size 2048",
    ].join("\n");

    const parsed = extractLfsPointerDiff(diffText);
    expect(parsed).not.toBeNull();
    expect(parsed?.oldPointer?.oid).toBe(VALID_OID);
    expect(parsed?.oldPointer?.size).toBe(1024);
    expect(parsed?.newPointer?.oid).toBe(VALID_OID_2);
    expect(parsed?.newPointer?.size).toBe(2048);

    const legacyDiff = [
      "diff --git a/assets/legacy.bin b/assets/legacy.bin",
      "@@ -0,0 +1,3 @@",
      "+version https://hawser.github.com/spec/v1",
      `+oid sha256:${VALID_OID}`,
      "+size 512",
    ].join("\n");
    const legacyParsed = extractLfsPointerDiff(legacyDiff);
    expect(legacyParsed?.oldPointer).toBeNull();
    expect(legacyParsed?.newPointer?.version).toBe("https://hawser.github.com/spec/v1");
    expect(legacyParsed?.newPointer?.oid).toBe(VALID_OID);

    const spoofedDiff = [
      "diff --git a/assets/spoof.bin b/assets/spoof.bin",
      "@@ -0,0 +1,3 @@",
      "+version https://evil.example/https://git-lfs.github.com/spec/v1",
      `+oid sha256:${VALID_OID}`,
      "+size 512",
    ].join("\n");
    expect(extractLfsPointerDiff(spoofedDiff)).toBeNull();
  });

  it("formats sizes, short OIDs, and status summaries cleanly", () => {
    expect(formatLfsSize(512)).toBe("512 B");
    expect(formatLfsSize(2048)).toBe("2.0 KB");
    expect(formatLfsSize(5 * 1024 * 1024)).toBe("5.0 MB");
    expect(shortOid(VALID_OID)).toBe(`${"a".repeat(12)}…`);

    const status: LfsStatus = {
      enabled: true,
      endpoint: "https://github.com/org/repo.git/info/lfs",
      tracked_patterns: ["*.png", "*.bin"],
      objects: [
        {
          path: "assets/hero.png",
          oid: VALID_OID,
          size: 4096,
          downloaded: true,
          smudged: true,
        },
        {
          path: "assets/model.bin",
          oid: VALID_OID_2,
          size: 8192,
          downloaded: false,
          smudged: false,
        },
      ],
      locks: [],
      local_cache_bytes: 4096,
      local_cache_objects: 1,
      locks_error: null,
    };

    expect(describeLfsSummary(status)).toContain("2 tracked");
    expect(describeLfsSummary(status)).toContain("1 missing");
  });
});
