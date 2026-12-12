import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";
import { maviStore } from "../../mavi/store.svelte";
import type { MaviAttachmentDraft } from "../../mavi/types";

const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");

function makeAttachment(overrides: Partial<MaviAttachmentDraft> = {}): MaviAttachmentDraft {
  return {
    id: "att-1",
    path: "/repo/src/app.ts",
    relativePath: "src/app.ts",
    name: "app.ts",
    kind: "file",
    mimeType: "text/typescript",
    sizeBytes: 1024,
    ...overrides,
  };
}

beforeEach(() => {
  maviStore.clearNewThreadDraft();
});

describe("Mavi draft synchronization & new-thread persistence", () => {
  it("compiles MaviComposer, MaviNewThread, and MaviPane with zero compiler warnings", () => {
    expect(compile(composerSource, { generate: "client", filename: "MaviComposer.svelte" }).warnings).toEqual([]);
    expect(compile(newThreadSource, { generate: "client", filename: "MaviNewThread.svelte" }).warnings).toEqual([]);
    expect(compile(paneSource, { generate: "client", filename: "MaviPane.svelte" }).warnings).toEqual([]);
  });

  it("hydrates MaviNewThread text and attachments from MaviStore when mounted without prefill or handoff", () => {
    const att = makeAttachment({ id: "saved-1", name: "spec.md", path: "/repo/spec.md", relativePath: "spec.md" });
    maviStore.setNewThreadDraft("Line 1\nLine 2");
    maviStore.setNewThreadDraftAttachments([att]);

    const html = render(MaviNewThread, {
      props: { onStarted: vi.fn() },
    }).body;

    expect(html).toContain("Line 1\nLine 2");
    expect(html).toContain("spec.md");
  });

  it("populates MaviNewThread from explicit prefill or handoff without losing stored new-thread draft", () => {
    const savedAtt = makeAttachment({ id: "saved-1", name: "saved.md" });
    const handoffAtt = makeAttachment({ id: "handoff-1", name: "handoff.ts" });
    maviStore.setNewThreadDraft("Unsent new-thread draft");
    maviStore.setNewThreadDraftAttachments([savedAtt]);

    const html = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        prefill: "Explicit compose prefill",
        initialAttachments: [handoffAtt],
      },
    }).body;

    expect(html).toContain("Explicit compose prefill");
    expect(html).toContain("handoff.ts");
    expect(html).not.toContain("Unsent new-thread draft");
    expect(html).not.toContain("saved.md");
    // Prior unsent new-thread draft in MaviStore remains untouched.
    expect(maviStore.newThreadDraft).toBe("Unsent new-thread draft");
    expect(maviStore.newThreadDraftAttachments).toEqual([savedAtt]);
  });
});
