// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Check-run annotations placed on the rows of a remote diff. */
import type { CheckRunAnnotation } from "../github/types";
import type { RemoteDiffLine, RemoteFileDiffModel } from "./remoteDiffModel";

export type AnnotationTone = "danger" | "warn" | "neutral";

export function annotationTone(level: string): AnnotationTone {
  if (level === "failure") return "danger";
  return level === "warning" ? "warn" : "neutral";
}

/** The most serious tone among `annotations`. */
export function worstAnnotationTone(annotations: readonly CheckRunAnnotation[]): AnnotationTone {
  const tones = new Set(annotations.map((annotation) => annotationTone(annotation.annotation_level)));
  return tones.has("danger") ? "danger" : tones.has("warn") ? "warn" : "neutral";
}

/** Annotations by the path they are on. */
export function annotationsByPath(annotations: readonly CheckRunAnnotation[]): Map<string, CheckRunAnnotation[]> {
  const byPath = new Map<string, CheckRunAnnotation[]>();
  for (const annotation of annotations) {
    if (!annotation.path) continue;
    const list = byPath.get(annotation.path);
    if (list) list.push(annotation);
    else byPath.set(annotation.path, [annotation]);
  }
  return byPath;
}

/** The annotations that start on this row. They count lines of the new file, so a removed line has none. */
export function annotationsOnRow(
  annotations: readonly CheckRunAnnotation[],
  row: RemoteDiffLine | null | undefined,
): CheckRunAnnotation[] {
  if (!row?.newNo || row.type === "del") return [];
  return annotations.filter((annotation) => annotation.start_line === row.newNo);
}

/** The index of the row that shows `line` of the new file, or -1 when the diff does not show it. */
export function rowOfNewLine(model: RemoteFileDiffModel, line: number, view: "unified" | "split"): number {
  if (view === "unified") return model.lines.findIndex((row) => row.type !== "del" && row.newNo === line);
  return model.split.rows.findIndex((row) => row.kind !== "span" && row.right?.newNo === line);
}
