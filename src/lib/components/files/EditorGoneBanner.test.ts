// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import { describe, expect, it, vi } from "vitest";
import EditorGoneBanner from "./EditorGoneBanner.svelte";

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");

describe("EditorGoneBanner", () => {
  it("says the file cannot be read, that the text is kept, and offers both ways out", () => {
    const { warnings } = compile(read("./EditorGoneBanner.svelte"), { generate: "client", filename: "EditorGoneBanner.svelte" });
    expect(warnings).toEqual([]);
    const html = render(EditorGoneBanner, {
      props: { repo: "/r", path: "a.txt", error: "no such file", draft: "mine", onSaved: vi.fn() },
    }).body;
    expect(html).toContain("a.txt can't be read: no such file");
    expect(html).toContain("Your unsaved text is kept here");
    expect(html).toContain(">Copy</button>");
    expect(html).toContain("Save as new file");
  });

  it("is shown over the editor by both hosts, which keep the editor for a draft", () => {
    const group = read("./EditorGroup.svelte");
    expect(group).toContain("{:else if activeDoc?.error && !(activeDraft && activeBlob)}");
    expect(group).toMatch(/\{#if activeDoc\?\.error && activeDraft && repoPath\}\s*<EditorGoneBanner/);
    const pane = read("../TerminalFilePane.svelte");
    expect(pane).toMatch(/\{#if doc\?\.error && filePath && repoPath && currentDraft\}\s*<EditorGoneBanner/);
  });
});
