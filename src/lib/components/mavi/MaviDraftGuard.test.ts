import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviComposer from "./MaviComposer.svelte";

const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");

describe("MaviComposer mount sizing and external draft sync", () => {
  it("compiles MaviComposer, MaviNewThread, MaviPane, and MaviView cleanly for the client", () => {
    for (const [filename, source] of [
      ["MaviComposer.svelte", composerSource],
      ["MaviNewThread.svelte", newThreadSource],
      ["MaviPane.svelte", paneSource],
      ["MaviView.svelte", viewSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename });
      expect(warnings, filename).toEqual([]);
    }
  });

  it("renders initial multiline drafts and enables sending immediately", () => {
    const html = render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        draft: "Line one\nLine two\nLine three",
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;

    expect(html).toContain("Line one\nLine two\nLine three");
    expect(html).not.toMatch(/<button[^>]*data-variant="primary"[^>]*disabled/);
  });

  it("fits the textarea on mount and syncs external draft updates without reactive loops", () => {
    expect(composerSource).toContain('import { onMount, tick, untrack } from "svelte";');
    expect(composerSource).toContain("let text = $state(untrack(() => draft));");
    expect(composerSource).toContain("onMount(() => {\n    if (text) fit();\n  });");
    expect(composerSource).toContain("if (next !== untrack(() => text))");
    expect(composerSource).toContain("void tick().then(fit);");
  });
});

describe("MaviNewThread dirty-state check and navigation discard guards", () => {
  it("exposes hasUnsentDraft() on MaviNewThread using component-local message and attachments", () => {
    expect(newThreadSource).toContain("export function hasUnsentDraft(): boolean");
    expect(newThreadSource).toContain("return message.trim().length > 0 || attachments.length > 0;");
  });

  it("guards MaviPane.startFreshThread() and exports confirmDiscardNewThread() via askConfirm", () => {
    expect(paneSource).toContain("export function hasUnsentNewThreadDraft(): boolean");
    expect(paneSource).toContain("return showNew && Boolean(newThreadRef?.hasUnsentDraft());");
    expect(paneSource).toContain("export async function confirmDiscardNewThread(): Promise<boolean>");
    expect(paneSource).toContain("if (!hasUnsentNewThreadDraft()) return true;");
    expect(paneSource).toContain("return askConfirm({");
    expect(paneSource).toContain("export async function startFreshThread(): Promise<boolean>");
    expect(paneSource).toContain("if (!(await confirmDiscardNewThread())) return false;");
  });

  it("guards MaviView.open() before opening a thread or calling resetView()", () => {
    const openBlock = viewSource.slice(viewSource.indexOf("async function open("), viewSource.indexOf("async function openInSplit("));
    expect(openBlock).toContain("confirmDiscardNewThread()");
    expect(openBlock.indexOf("confirmDiscardNewThread()")).toBeLessThan(openBlock.indexOf("maviStore.open("));
    expect(openBlock.indexOf("maviStore.open(")).toBeLessThan(openBlock.indexOf("resetView()"));
  });
});
