import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviComposer from "./MaviComposer.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviPane from "./MaviPane.svelte";
import MaviView from "./MaviView.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { MaviAttachmentDraft } from "../../mavi/types";

const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");

function makeAttachment(id: string, name: string): MaviAttachmentDraft {
  return {
    id,
    path: `/repo/${name}`,
    relativePath: name,
    name,
    kind: "file",
    mimeType: "text/plain",
    sizeBytes: 128,
  };
}

beforeEach(() => {
  maviStore.records = [];
  maviStore.summaries = {};
  maviStore.timelines = {};
  maviStore.drafts = {};
  maviStore.draftAttachments = {};
  maviStore.newThreadDrafts = {};
  maviStore.newThreadDraftAttachments = {};
  maviStore.panes = [
    { id: "pane-a", key: null },
    { id: "pane-b", key: null },
  ];
  maviStore.focusedPaneId = "pane-a";
});

describe("Mavi per-pane drafts and shared autosize", () => {
  it("compiles MaviComposer, MaviNewThread, and MaviPane cleanly without Svelte warnings", () => {
    for (const [filename, source] of [
      ["MaviComposer.svelte", composerSource],
      ["MaviNewThread.svelte", newThreadSource],
      ["MaviPane.svelte", paneSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename });
      expect(warnings, `${filename} warnings`).toEqual([]);
    }
  });

  it("renders distinct per-pane drafts and attachments across split panes in MaviView", () => {
    maviStore.newThreadDrafts = {
      "pane-a": "Investigate left pane bug",
      "pane-b": "Refactor right pane helper",
    };
    maviStore.newThreadDraftAttachments = {
      "pane-a": [makeAttachment("att-left", "left.ts")],
      "pane-b": [makeAttachment("att-right", "right.ts")],
    };

    const html = render(MaviView).body;
    expect(html).toContain("Investigate left pane bug");
    expect(html).toContain("Refactor right pane helper");
    expect(html).toContain("left.ts");
    expect(html).toContain("right.ts");
  });

  it("reads its pane slot in MaviNewThread while letting explicit prefill override", () => {
    maviStore.newThreadDrafts = { "pane-a": "Saved pane draft" };
    maviStore.newThreadDraftAttachments = { "pane-a": [makeAttachment("att-1", "saved.ts")] };

    const restored = render(MaviNewThread, {
      props: { paneId: "pane-a", onStarted: vi.fn() },
    }).body;
    expect(restored).toContain("Saved pane draft");
    expect(restored).toContain("saved.ts");

    const prefilled = render(MaviNewThread, {
      props: {
        paneId: "pane-a",
        prefill: "Explicit prefill",
        initialAttachments: [makeAttachment("att-2", "handoff.ts")],
        onStarted: vi.fn(),
      },
    }).body;
    expect(prefilled).toContain("Explicit prefill");
    expect(prefilled).toContain("handoff.ts");
  });

  it("wires shared autosize action and reactive draft sync in MaviComposer and MaviNewThread", () => {
    expect(composerSource).toContain("use:autosize={{ value: text, maxHeight: 240, trigger: textSize }}");
    expect(composerSource).not.toContain("svelte-ignore state_referenced_locally");
    expect(composerSource).toContain("if (draft !== lastDraft)");

    expect(newThreadSource).toContain("use:autosize={{ value: message, minHeight: 112, maxHeight: 240, trigger: maviPrefs.textSize }}");
    expect(newThreadSource).toContain("maviStore.setNewThreadDraft(paneId, next)");
    expect(newThreadSource).toContain("maviStore.setNewThreadDraftAttachments(paneId, next)");
    expect(newThreadSource).toContain("maviStore.clearNewThreadDraft(paneId)");

    expect(paneSource).toContain("{paneId}");
    expect(paneSource).not.toContain("clearNewThreadDraft");
  });

  it("renders MaviComposer with recovered multiline draft and attachments", () => {
    const html = render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        draft: "Line one\nLine two\nLine three",
        attachments: [makeAttachment("att-rec", "recovered.ts")],
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;
    expect(html).toContain("Line one\nLine two\nLine three");
    expect(html).toContain("recovered.ts");
  });

  it("keeps MaviPane switching cleanly between thread view and new-thread form without losing pane draft", () => {
    maviStore.records = [
      {
        key: "t1",
        sessionId: "s1",
        title: "Existing thread",
        target: { kind: "local", root: "/repo" },
        mode: "ask",
        model: null,
        conversationId: null,
        createdAt: 1,
        lastActivityAt: 1,
        seenAt: 1,
        movedToTerminalAt: null,
      },
    ];
    maviStore.timelines = { t1: emptyThread() };
    maviStore.newThreadDrafts = { "pane-a": "Preserved across thread view" };

    const threadHtml = render(MaviPane, {
      props: {
        paneId: "pane-a",
        threadKey: "t1",
        focused: true,
        paneCount: 1,
        onFocus: vi.fn(),
        onSplit: vi.fn(),
        onClose: vi.fn(),
        onShowChanges: vi.fn(),
        onToggleChanges: vi.fn(),
        onShowFile: vi.fn(),
        onShowTurn: vi.fn(),
        onOpenCustomize: vi.fn(),
        onRequestEnd: vi.fn(),
      },
    }).body;
    expect(threadHtml).toContain("Existing thread");
    expect(maviStore.newThreadDrafts["pane-a"]).toBe("Preserved across thread view");
  });
});
