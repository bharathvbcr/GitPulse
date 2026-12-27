// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LanguageGuards from "./LanguageGuards.svelte";

const body = (path: string) => render(LanguageGuards, { props: { path, text: "x", onApply: () => {}, onReveal: () => {} } }).body;

describe("LanguageGuards", () => {
  it("shows for a file with rules and says it is still checking, not that the file is clean", () => {
    expect(body("cmd/main.go")).toContain("Checking…");
    expect(body("cmd/main.go")).not.toContain("No layout problems found");
  });

  it("draws nothing for a file without rules", () => {
    expect(body("notes.txt")).not.toContain("language-guards");
  });
});
