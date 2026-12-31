// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * An unsaved edit of a pull request's title, base branch and description, held
 * against what GitHub has now. The edit outlives the row it was typed in, so
 * the pull request can change on GitHub before it is saved.
 */
import type { PullRequestDetail } from "./types";

export interface PrEditText {
  readonly title: string;
  readonly base: string;
  readonly body: string;
}

export type PrEditField = keyof PrEditText;

/** What was typed, and what each field held when the typing began. */
export interface PrEdit {
  readonly start: PrEditText;
  readonly form: PrEditText;
}

const FIELDS: readonly PrEditField[] = ["title", "base", "body"];

export function prEditText(detail: Pick<PullRequestDetail, "title" | "base_ref" | "body">): PrEditText {
  return { title: detail.title, base: detail.base_ref, body: detail.body };
}

/** Whether two values are one to GitHub, by the rules `pullRequestEdit` sends by. */
function same(field: PrEditField, a: string, b: string): boolean {
  if (field === "body") return a.replaceAll("\r\n", "\n") === b.replaceAll("\r\n", "\n");
  return a.trim() === b.trim();
}

/** Whether two edits would leave the pull request with the same text. */
export function samePrEditText(a: PrEditText, b: PrEditText): boolean {
  return FIELDS.every((field) => same(field, a[field], b[field]));
}

function each(pick: (field: PrEditField) => string): PrEditText {
  return { title: pick("title"), base: pick("base"), body: pick("body") };
}

/** Takes a kept edit up again: fields nobody typed in show what GitHub has now. */
export function resumePrEdit({ start, form }: PrEdit, live: PrEditText): PrEdit {
  const touched = (field: PrEditField) => !same(field, form[field], start[field]);
  return {
    start: each((field) => (touched(field) ? start : live)[field]),
    form: each((field) => (touched(field) ? form : live)[field]),
  };
}

/** The same edit, now meant to replace what GitHub has. */
export function replaceLive(edit: PrEdit, live: PrEditText): PrEdit {
  return { start: live, form: resumePrEdit(edit, live).form };
}

export function prEditStatus(
  { start, form }: PrEdit,
  live: PrEditText,
): {
  /** What a save is measured against. */
  before: PrEditText;
  /** The fields that hold unsaved text. */
  changed: PrEditField[];
  /** The changed fields that GitHub has other text for than when the edit began. */
  clashes: PrEditField[];
} {
  // Text that GitHub already has needs no saving, however it got there.
  const before = each((field) => (same(field, form[field], live[field]) ? live : start)[field]);
  const changed = FIELDS.filter((field) => !same(field, form[field], before[field]));
  return { before, changed, clashes: changed.filter((field) => !same(field, start[field], live[field])) };
}
