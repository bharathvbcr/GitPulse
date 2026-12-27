// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The delegate form offers what the host says, and keeps no rule of its own. */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const form = readFileSync(new URL("./MaviDelegateForm.svelte", import.meta.url), "utf8");

describe("the delegate form", () => {
  it("asks the host which modes each agent may have, again when the thread's mode changes", () => {
    expect(form).toContain("delegationClient.options(key, review)");
    expect(form).toContain("void parentMode;");
    expect(form).toContain("offer?.modes.includes(m.id)");
  });

  it("sends nothing before the host has answered", () => {
    expect(form).toContain("offered !== null && choiceUsable");
  });
});
