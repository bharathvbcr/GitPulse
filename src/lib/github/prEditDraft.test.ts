// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { prEditStatus, prEditText, replaceLive, resumePrEdit, samePrEditText } from "./prEditDraft";

describe("an unsaved pull request edit against what GitHub has now", () => {
  const start = { title: "Add search", base: "main", body: "One\r\nTwo" };
  const typed = { ...start, body: "One\nThree" };

  it("reads the three editable fields of a pull request", () => {
    expect(prEditText({ title: "Add search", base_ref: "main", body: "One" })).toEqual({ title: "Add search", base: "main", body: "One" });
  });

  it("counts only what was typed, not line endings or outer spaces", () => {
    expect(prEditStatus({ start, form: { title: "Add search ", base: "main", body: "One\nTwo" } }, start).changed).toEqual([]);
    expect(prEditStatus({ start, form: typed }, start)).toEqual({ before: start, changed: ["body"], clashes: [] });
    // An emptied title can't be saved, but it is still typed text to keep.
    expect(prEditStatus({ start, form: { ...start, title: "" } }, start).changed).toEqual(["title"]);
  });

  it("follows GitHub in the fields nobody typed in, and names the typed one that changed there", () => {
    const live = { title: "Renamed", base: "develop", body: "Rewritten" };
    const resumed = resumePrEdit({ start, form: typed }, live);
    expect(resumed).toEqual({
      start: { title: "Renamed", base: "develop", body: "One\r\nTwo" },
      form: { title: "Renamed", base: "develop", body: "One\nThree" },
    });
    expect(prEditStatus(resumed, live).clashes).toEqual(["body"]);
  });

  it("a change on GitHub under an untouched field of an open form is no clash", () => {
    expect(prEditStatus({ start, form: typed }, { ...start, title: "Renamed" })).toMatchObject({ changed: ["body"], clashes: [] });
  });

  it("replacing GitHub's text takes over the typed field only", () => {
    const live = { ...start, title: "Renamed", body: "Rewritten" };
    const next = replaceLive({ start, form: typed }, live);
    expect(next).toEqual({ start: live, form: { title: "Renamed", base: "main", body: "One\nThree" } });
    expect(prEditStatus(next, live)).toEqual({ before: live, changed: ["body"], clashes: [] });
  });

  it("tells the text that was sent from text typed since", () => {
    expect(samePrEditText(typed, { ...typed, title: "Add search ", body: "One\r\nThree" })).toBe(true);
    for (const field of ["title", "base", "body"] as const) {
      expect(samePrEditText(typed, { ...typed, [field]: "Typed since" })).toBe(false);
    }
  });

  it("text GitHub already has is not unsaved", () => {
    const live = { ...start, body: "One\nThree" };
    expect(prEditStatus({ start, form: typed }, live)).toMatchObject({ changed: [], clashes: [] });
  });
});
