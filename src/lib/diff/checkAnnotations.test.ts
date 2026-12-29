// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { CheckRunAnnotation } from "../github/types";
import { annotationsByPath, annotationsOnRow, rowOfNewLine, worstAnnotationTone } from "./checkAnnotations";
import { buildRemoteFileDiffModel } from "./remoteDiffModel";
import { splitUnifiedPatch } from "./unifiedPatch";

const on = (path: string, start_line: number, annotation_level = "failure"): CheckRunAnnotation => ({
  path,
  start_line,
  end_line: start_line,
  annotation_level,
  title: "",
  message: "",
});
const [file] = splitUnifiedPatch(
  "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -4,3 +4,3 @@\n four\n-old five\n+five\n six\n",
);
const model = buildRemoteFileDiffModel(file);

describe("check annotations on a remote diff", () => {
  it("sit on the new line they name, never on the removed one with that number", () => {
    const rows = model.lines.filter((row) => annotationsOnRow([on("a.ts", 5)], row).length > 0);
    expect(rows.map((row) => row.content)).toEqual(["+five"]);
  });

  it("find the row of a line in either layout, and say when the diff does not show it", () => {
    expect(model.lines[rowOfNewLine(model, 5, "unified")].content).toBe("+five");
    const split = model.split.rows[rowOfNewLine(model, 5, "split")];
    expect(split.kind !== "span" && split.right?.content).toBe("+five");
    expect(rowOfNewLine(model, 40, "unified")).toBe(-1);
    expect(rowOfNewLine(model, 40, "split")).toBe(-1);
  });

  it("are grouped by file, without the ones that name none", () => {
    const grouped = annotationsByPath([on("a.ts", 1), on("", 1), on("b.ts", 1), on("a.ts", 2)]);
    expect([...grouped].map(([path, list]) => [path, list.length])).toEqual([["a.ts", 2], ["b.ts", 1]]);
    expect(worstAnnotationTone([on("a", 1, "notice"), on("a", 1, "warning")])).toBe("warn");
    expect(worstAnnotationTone([on("a", 1, "warning"), on("a", 1)])).toBe("danger");
    expect(worstAnnotationTone([on("a", 1, "notice")])).toBe("neutral");
  });
});
