import { describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "../diff/wordDiff";
import { buildFilePatchForHunk } from "../diff/patchBuilder";
import type { ChangeEdit } from "./changes";
import {
  adaptChangeEdit,
  adaptFilePatch,
  adaptMaviHunks,
  hunksToUnifiedDiff,
  isEditReadOnly,
} from "./diffAdapter";

describe("mavi diffAdapter", () => {
  it("serializes numbered ChangeEdit hunks into unified diff compatible with parseUnifiedDiff and buildFilePatchForHunk", () => {
    const edit: ChangeEdit = {
      toolId: "t-1",
      toolName: "Edit",
      turn: 1,
      state: "applied",
      fromInput: false,
      requestId: null,
      hunks: [
        {
          oldStart: 18,
          oldLines: 3,
          newStart: 18,
          newLines: 4,
          lines: [
            " export function getSession() {",
            "-  return null;",
            "+  const token = readCookie();",
            "+  return token ?? null;",
            " }",
          ],
        },
      ],
    };

    const adapted = adaptChangeEdit("src/lib/auth/session.ts", edit, { isLocal: true });
    expect(adapted.numbered).toBe(true);
    expect(adapted.readOnly).toBe(false);
    expect(adapted.binary).toBe(false);
    expect(adapted.truncated).toBe(false);

    const parsed = parseUnifiedDiff(adapted.diff);
    const hdrIdx = parsed.findIndex((l) => l.type === "hdr" && l.content.startsWith("@@"));
    expect(hdrIdx).toBeGreaterThan(-1);
    expect(parsed[hdrIdx].content).toBe("@@ -18,3 +18,4 @@");

    const addLines = parsed.filter((l) => l.type === "add");
    expect(addLines.map((l) => l.newNo)).toEqual([19, 20]);

    const patch = buildFilePatchForHunk(parsed, adapted.filePath, hdrIdx);
    expect(patch).not.toBeNull();
    expect(patch!.old_path).toBe("src/lib/auth/session.ts");
    expect(patch!.new_path).toBe("src/lib/auth/session.ts");
    expect(patch!.hunks).toHaveLength(1);
    expect(patch!.hunks[0].old_start).toBe(18);
    expect(patch!.hunks[0].new_start).toBe(18);
  });

  it("produces unnumbered read-only diff for proposed fromInput edits", () => {
    const edit: ChangeEdit = {
      toolId: "t-prop",
      toolName: "Edit",
      turn: 2,
      state: "proposed",
      fromInput: true,
      requestId: "req-1",
      hunks: [
        {
          oldStart: 0,
          oldLines: 1,
          newStart: 0,
          newLines: 2,
          lines: ["-const a = 1;", "+const a = 2;", "+const b = 3;"],
        },
      ],
    };

    const adapted = adaptChangeEdit("src/demo.ts", edit, { isLocal: true });
    expect(adapted.numbered).toBe(false);
    expect(adapted.readOnly).toBe(true);
    expect(adapted.diff).toContain("Proposed: line numbers are known once it is applied");

    const parsed = parseUnifiedDiff(adapted.diff);
    const codeLines = parsed.filter((l) => l.type === "add" || l.type === "del");
    expect(codeLines).toHaveLength(3);
    expect(codeLines.every((l) => l.oldNo === undefined && l.newNo === undefined)).toBe(true);
  });

  it("marks remote SSH and unapplied edit states as read-only", () => {
    const base = { fromInput: false };
    expect(isEditReadOnly({ ...base, state: "applied" }, true)).toBe(false);
    expect(isEditReadOnly({ ...base, state: "applying" }, true)).toBe(false);
    expect(isEditReadOnly({ ...base, state: "applied" }, false)).toBe(true);
    expect(isEditReadOnly({ ...base, state: "proposed" }, true)).toBe(true);
    expect(isEditReadOnly({ ...base, state: "denied" }, true)).toBe(true);
    expect(isEditReadOnly({ ...base, state: "failed" }, true)).toBe(true);
    expect(isEditReadOnly({ ...base, state: "not_applied" }, true)).toBe(true);
  });

  it("adapts unattributed patches without 400-line truncation and flags binary/truncation", () => {
    const bodyLines = Array.from({ length: 650 }, (_, i) => `+line ${i + 1}`);
    const bigPatch = [
      "diff --git a/src/large.ts b/src/large.ts",
      "--- a/src/large.ts",
      "+++ b/src/large.ts",
      `@@ -1,0 +1,${bodyLines.length} @@`,
      ...bodyLines,
    ].join("\n");

    const local = adaptFilePatch("src/large.ts", bigPatch, { isLocal: true, truncated: false });
    expect(local.readOnly).toBe(false);
    expect(local.binary).toBe(false);
    expect(parseUnifiedDiff(local.diff).filter((l) => l.type === "add")).toHaveLength(650);

    const remote = adaptFilePatch("src/large.ts", bigPatch, { isLocal: false, truncated: true });
    expect(remote.readOnly).toBe(true);
    expect(remote.truncated).toBe(true);
    expect(remote.truncationReason).toBe("was cut at 256 KiB");

    const bin = adaptFilePatch("assets/logo.png", "Binary files a/assets/logo.png and b/assets/logo.png differ", {
      isLocal: true,
    });
    expect(bin.binary).toBe(true);
  });

  it("handles empty hunks and compact hunks adapter", () => {
    expect(hunksToUnifiedDiff("src/a.ts", [])).toBe("");
    const compact = adaptMaviHunks(
      "src/a.ts",
      [{ oldStart: 4, oldLines: 1, newStart: 4, newLines: 1, lines: ["-old", "+new"] }],
    );
    expect(compact.readOnly).toBe(true);
    expect(compact.numbered).toBe(true);
    expect(compact.diff).toContain("@@ -4,1 +4,1 @@");
  });
});
