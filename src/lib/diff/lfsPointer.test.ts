// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "./wordDiff";
import {
  LFS_SPEC_V1,
  detectLfsPointerDiff,
  isValidLfsOid,
  parseLfsPointerText,
} from "./lfsPointer";

const OID_OLD = "a".repeat(64);
const OID_NEW = "0123456789abcdef".repeat(4);

describe("isValidLfsOid", () => {
  it("accepts exact 64-character lowercase hex OIDs", () => {
    expect(isValidLfsOid(OID_OLD)).toBe(true);
    expect(isValidLfsOid(OID_NEW)).toBe(true);
  });

  it("rejects uppercase, slashes, dots, short/long, and non-hex strings", () => {
    expect(isValidLfsOid("A".repeat(64))).toBe(false);
    expect(isValidLfsOid(`${"a".repeat(61)}/../`)).toBe(false);
    expect(isValidLfsOid(`../${"a".repeat(61)}`)).toBe(false);
    expect(isValidLfsOid("a".repeat(63))).toBe(false);
    expect(isValidLfsOid("a".repeat(65))).toBe(false);
    expect(isValidLfsOid(`g${"a".repeat(63)}`)).toBe(false);
    expect(isValidLfsOid("")).toBe(false);
  });
});

describe("parseLfsPointerText", () => {
  it("parses a valid Git LFS v1 pointer", () => {
    const parsed = parseLfsPointerText([
      `version ${LFS_SPEC_V1}`,
      `oid sha256:${OID_NEW}`,
      "size 4096",
    ]);
    expect(parsed).toEqual({
      version: LFS_SPEC_V1,
      oid: OID_NEW,
      size: 4096,
    });
  });

  it("exits immediately on non-pointer text", () => {
    expect(parseLfsPointerText(["const x = 1;", `oid sha256:${OID_NEW}`, "size 10"])).toBeNull();
    expect(parseLfsPointerText([])).toBeNull();
  });

  it("rejects invalid OIDs, negative sizes, and malformed sizes", () => {
    expect(
      parseLfsPointerText([
        `version ${LFS_SPEC_V1}`,
        `oid sha256:${"A".repeat(64)}`,
        "size 100",
      ]),
    ).toBeNull();
    expect(
      parseLfsPointerText([
        `version ${LFS_SPEC_V1}`,
        `oid sha256:${OID_NEW}`,
        "size -5",
      ]),
    ).toBeNull();
    expect(
      parseLfsPointerText([
        `version ${LFS_SPEC_V1}`,
        `oid sha256:${OID_NEW}`,
        "size 12.5",
      ]),
    ).toBeNull();
    expect(
      parseLfsPointerText([
        `version ${LFS_SPEC_V1}`,
        `oid sha256:${OID_NEW}`,
        "size 01",
      ]),
    ).toBeNull();
  });

  it("accepts zero-byte LFS pointers and extension lines", () => {
    const parsed = parseLfsPointerText([
      `version ${LFS_SPEC_V1}`,
      "ext-0-foo sha256:bar",
      `oid sha256:${OID_OLD}`,
      "size 0",
    ]);
    expect(parsed).toEqual({
      version: LFS_SPEC_V1,
      oid: OID_OLD,
      size: 0,
    });
  });
});

describe("detectLfsPointerDiff", () => {
  it("detects a modified LFS pointer diff", () => {
    const raw = [
      "diff --git a/assets/hero.png b/assets/hero.png",
      "index 1111111..2222222 100644",
      "--- a/assets/hero.png",
      "+++ b/assets/hero.png",
      "@@ -1,3 +1,3 @@",
      ` version ${LFS_SPEC_V1}`,
      `-oid sha256:${OID_OLD}`,
      `-size 12345`,
      `+oid sha256:${OID_NEW}`,
      `+size 67890`,
    ].join("\n");

    expect(detectLfsPointerDiff(parseUnifiedDiff(raw))).toEqual({
      oldPointer: { version: LFS_SPEC_V1, oid: OID_OLD, size: 12345 },
      newPointer: { version: LFS_SPEC_V1, oid: OID_NEW, size: 67890 },
    });
  });

  it("detects an added LFS pointer", () => {
    const raw = [
      "diff --git a/models/scene.glb b/models/scene.glb",
      "new file mode 100644",
      "--- /dev/null",
      "+++ b/models/scene.glb",
      "@@ -0,0 +1,3 @@",
      `+version ${LFS_SPEC_V1}`,
      `+oid sha256:${OID_NEW}`,
      "+size 5242880",
    ].join("\n");

    expect(detectLfsPointerDiff(parseUnifiedDiff(raw))).toEqual({
      oldPointer: null,
      newPointer: { version: LFS_SPEC_V1, oid: OID_NEW, size: 5242880 },
    });
  });

  it("detects a deleted LFS pointer", () => {
    const raw = [
      "diff --git a/models/scene.glb b/models/scene.glb",
      "deleted file mode 100644",
      "--- a/models/scene.glb",
      "+++ /dev/null",
      "@@ -1,3 +0,0 @@",
      `-version ${LFS_SPEC_V1}`,
      `-oid sha256:${OID_OLD}`,
      "-size 1048576",
    ].join("\n");

    expect(detectLfsPointerDiff(parseUnifiedDiff(raw))).toEqual({
      oldPointer: { version: LFS_SPEC_V1, oid: OID_OLD, size: 1048576 },
      newPointer: null,
    });
  });

  it("returns null for multi-file diffs and ordinary text diffs", () => {
    const multi = [
      "diff --git a/a.bin b/a.bin",
      "--- /dev/null",
      "+++ b/a.bin",
      "@@ -0,0 +1,3 @@",
      `+version ${LFS_SPEC_V1}`,
      `+oid sha256:${OID_NEW}`,
      "+size 10",
      "diff --git a/b.bin b/b.bin",
      "--- /dev/null",
      "+++ b/b.bin",
      "@@ -0,0 +1,3 @@",
      `+version ${LFS_SPEC_V1}`,
      `+oid sha256:${OID_OLD}`,
      "+size 20",
    ].join("\n");
    expect(detectLfsPointerDiff(parseUnifiedDiff(multi))).toBeNull();

    const text = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,2 +1,2 @@",
      "-const a = 1;",
      "+const a = 2;",
    ].join("\n");
    expect(detectLfsPointerDiff(parseUnifiedDiff(text))).toBeNull();
  });

  it("exits fast across repeated runs on a 60,000-line non-pointer diff", () => {
    const body = Array.from({ length: 60_000 }, (_, i) => `+export const line_${i} = ${i};`);
    const lines = parseUnifiedDiff(
      [
        "diff --git a/src/huge.ts b/src/huge.ts",
        "--- /dev/null",
        "+++ b/src/huge.ts",
        "@@ -0,0 +1,60000 @@",
        ...body,
      ].join("\n"),
    );

    const samplesMs: number[] = [];
    for (let run = 0; run < 15; run++) {
      const start = performance.now();
      const result = detectLfsPointerDiff(lines);
      const elapsed = performance.now() - start;
      expect(result).toBeNull();
      samplesMs.push(elapsed);
    }

    const sorted = [...samplesMs].sort((a, b) => a - b);
    const median = sorted[Math.floor(sorted.length / 2)];
    const spread = sorted[sorted.length - 1] - sorted[0];
    expect(median).toBeLessThan(10);
    expect(spread).toBeGreaterThanOrEqual(0);
  });
});
