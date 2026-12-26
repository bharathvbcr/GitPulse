// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { isUneditedTemplate, noteTemplate, templateDraft, writtenDraft } from "./commitTemplate";

const TEMPLATE = "\nWhy:\nRefs:";

describe("commit template", () => {
  it("starts an empty new message and never replaces a written one", () => {
    expect(templateDraft(TEMPLATE, "", true)).toBe(TEMPLATE);
    expect(templateDraft(TEMPLATE, " \n", true)).toBe(TEMPLATE);
    expect(templateDraft(TEMPLATE, "fix: typo", true)).toBeNull();
    expect(templateDraft(null, "", true)).toBeNull();
  });

  it("leaves an amend, fixup or squash its own message", () => {
    expect(templateDraft(TEMPLATE, TEMPLATE, false)).toBe("");
    expect(templateDraft(TEMPLATE, `feat: x\n${TEMPLATE}`, false)).toBeNull();
    expect(templateDraft(TEMPLATE, "", false)).toBeNull();
    expect(templateDraft(null, "feat: x", false)).toBeNull();
  });

  it("knows an unedited template from a message", () => {
    expect(isUneditedTemplate(TEMPLATE, `${TEMPLATE}\n`)).toBe(true);
    expect(isUneditedTemplate(TEMPLATE, `feat: x\n${TEMPLATE}`)).toBe(false);
    expect(isUneditedTemplate(TEMPLATE, "")).toBe(false);
    expect(isUneditedTemplate(null, "")).toBe(false);
  });

  it("offers a draft elsewhere only once somebody wrote in it", () => {
    expect(writtenDraft(TEMPLATE)).toBe(TEMPLATE);
    noteTemplate(null);
    noteTemplate(TEMPLATE);
    expect(writtenDraft(TEMPLATE)).toBe("");
    expect(writtenDraft(`feat: x\n${TEMPLATE}`)).toBe(`feat: x\n${TEMPLATE}`);
  });
});
