// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { MaviNewThreadDraft } from "../stores/composerDraftStore";
import { MAX_MAVI_ATTACHMENTS } from "./attachments";
import { seedNewThread } from "./newThreadSeed";
import type { MaviAttachmentDraft } from "./types";

const file = (name: string): MaviAttachmentDraft => ({
  id: name, path: `/r/${name}`, relativePath: name, name, kind: "file", mimeType: null, sizeBytes: null,
});
const draft = (over: Partial<MaviNewThreadDraft> = {}): MaviNewThreadDraft => ({
  kind: "mavi-new-thread", message: "Half a thought", where: "local", host: "", dir: "~/", newWorktree: false,
  attachments: [file("notes.md")], ...over,
});

describe("what the new-thread form opens with", () => {
  it("opens the unsent draft when nothing was handed to it", () => {
    const saved = draft();
    expect(seedNewThread("", undefined, saved)).toEqual({
      message: "Half a thought", attachments: [file("notes.md")], draft: saved, joined: false, dropped: 0,
    });
    expect(seedNewThread("", undefined, undefined)).toMatchObject({ message: "", attachments: [], joined: false });
  });

  it("adds handed text below an unsent draft instead of destroying it", () => {
    const seed = seedNewThread("Discuss #12", undefined, draft({ message: "Half a thought\n" }));
    expect(seed.message).toBe("Half a thought\n\nDiscuss #12");
    expect(seed.attachments).toEqual([file("notes.md")]);
    expect(seed.joined).toBe(true);
  });

  it("gives handed text none of the files of a draft that is not there", () => {
    expect(seedNewThread("Discuss #12", undefined, undefined)).toMatchObject({ message: "Discuss #12", attachments: [], joined: false });
    // A draft of settings alone holds no words or files to keep.
    const settings = draft({ message: "  ", attachments: [], where: "ssh", host: "box" });
    expect(seedNewThread("Discuss #12", undefined, settings)).toMatchObject({ message: "Discuss #12", draft: undefined, joined: false });
  });

  it("does not add the same text twice", () => {
    const once = seedNewThread("Discuss #12", undefined, draft());
    const again = seedNewThread("Discuss #12", undefined, draft({ message: once.message }));
    expect(again.message).toBe(once.message);
    expect(again.joined).toBe(false);
    expect(seedNewThread("#1", undefined, draft({ message: "About #12 and #1" })).message).toBe("About #12 and #1\n\n#1");
  });

  it("keeps the files of both, and counts the ones past the limit", () => {
    const full = Array.from({ length: MAX_MAVI_ATTACHMENTS }, (_, index) => file(`f${index}`));
    expect(seedNewThread("x", [file("b.md")], draft())).toMatchObject({ attachments: [file("notes.md"), file("b.md")], dropped: 0 });
    const seed = seedNewThread("x", [file("b.md")], draft({ attachments: full }));
    expect(seed.attachments).toEqual(full);
    expect(seed.dropped).toBe(1);
  });

  it("is what the form starts from, and the form says so", () => {
    const form = readFileSync(new URL("../components/mavi/MaviNewThread.svelte", import.meta.url), "utf8");
    expect(form).toContain("seedNewThread(prefill, initialAttachments, composerDraftStore.get");
    expect(form).toContain("let message = $state(seed.message);");
    expect(form).toContain("$state<MaviAttachmentDraft[]>(seed.attachments)");
    expect(form).toMatch(/\{#if joinedDraft && message\.trim\(\)\}[\s\S]*?role="status"/);
  });
});
