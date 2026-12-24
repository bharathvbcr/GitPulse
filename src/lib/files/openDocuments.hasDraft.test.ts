// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { clearOpenDocumentsForTests, discardDraft, editDocument, hasDraft, loadDocument } from "./openDocuments";
import { invoke } from "../ipc/invoke";

const REPO = "/work/repo";

beforeEach(async () => {
  clearOpenDocumentsForTests();
  vi.mocked(invoke).mockResolvedValue({
    path: "a.ts",
    is_binary: false,
    is_image: false,
    mime: "text/plain",
    text: "one\n",
    invalid_utf8_bytes: 0,
    eol: "lf",
    disk_base: "base-1",
  });
  await loadDocument(REPO, "a.ts");
});

describe("hasDraft", () => {
  it("is true from the first edit until the draft is dropped or typed back", () => {
    expect(hasDraft(REPO, "a.ts")).toBe(false);
    editDocument(REPO, "a.ts", "two\n", "one\n");
    expect(hasDraft(REPO, "a.ts")).toBe(true);
    editDocument(REPO, "a.ts", "one\n", "one\n");
    expect(hasDraft(REPO, "a.ts")).toBe(false);
    editDocument(REPO, "a.ts", "", "one\n");
    expect(hasDraft(REPO, "a.ts"), "an emptied file is a draft too").toBe(true);
    discardDraft(REPO, "a.ts");
    expect(hasDraft(REPO, "a.ts")).toBe(false);
  });

  it("speaks for one file of one repository", () => {
    editDocument(REPO, "a.ts", "two\n", "one\n");
    expect(hasDraft(REPO, "b.ts")).toBe(false);
    expect(hasDraft("/work/other", "a.ts")).toBe(false);
  });
});
