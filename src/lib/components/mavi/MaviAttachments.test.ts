import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
import MaviComposer from "./MaviComposer.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { MaviAttachmentDraft, MaviAttachmentInfo, ThreadState } from "../../mavi/types";

const attachmentBarSource = readFileSync(new URL("./MaviAttachmentBar.svelte", import.meta.url), "utf8");
const composerInputSource = readFileSync(new URL("../../mavi/composerInput.svelte.ts", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");
const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");

function makeDraft(overrides: Partial<MaviAttachmentDraft> = {}): MaviAttachmentDraft {
  return {
    id: "att-1",
    path: "/repo/src/app.ts",
    relativePath: "src/app.ts",
    name: "app.ts",
    kind: "file",
    mimeType: "text/typescript",
    sizeBytes: 2048,
    ...overrides,
  };
}

function makeInfo(overrides: Partial<MaviAttachmentInfo> = {}): MaviAttachmentInfo {
  return {
    path: "/repo/docs/spec.md",
    name: "spec.md",
    kind: "file",
    mimeType: "text/markdown",
    sizeBytes: 4096,
    ...overrides,
  };
}

describe("MaviAttachmentBar", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(attachmentBarSource, { generate: "client", filename: "MaviAttachmentBar.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing when attachments is empty", () => {
    const html = render(MaviAttachmentBar, { props: { attachments: [] } }).body;
    expect(html).not.toContain("mavi-att-bar");
  });

  it("renders thumbnail img for images with previewDataUrl and icons for other kinds", () => {
    const html = render(MaviAttachmentBar, {
      props: {
        root: "/repo",
        attachments: [
          makeDraft({
            id: "img-1",
            name: "shot.png",
            path: "/repo/shot.png",
            relativePath: "shot.png",
            kind: "image",
            mimeType: "image/png",
            sizeBytes: 1536,
            previewDataUrl: "data:image/png;base64,AAAA",
          }),
          makeDraft({
            id: "dir-1",
            name: "components",
            path: "/repo/src/components",
            relativePath: "src/components",
            kind: "directory",
            mimeType: "inode/directory",
            sizeBytes: null,
          }),
          makeDraft({
            id: "warn-1",
            name: "huge.png",
            path: "/repo/huge.png",
            relativePath: "huge.png",
            kind: "image",
            mimeType: "image/png",
            sizeBytes: 6 * 1024 * 1024,
            warning: "Exceeds 5 MiB inline limit",
          }),
        ],
        onRemove: vi.fn(),
      },
    }).body;

    expect(html).toContain('src="data:image/png;base64,AAAA"');
    expect(html).toContain('alt="shot.png"');
    expect(html).toContain("mavi-att-thumb");
    expect(html).toContain("shot.png");
    expect(html).toContain("1.5 KiB");
    expect(html).toContain("components");
    expect(html).toContain("src/components");
    expect(html).toContain("Folder");
    expect(html).toContain("huge.png");
    expect(html).toContain('title="Exceeds 5 MiB inline limit"');
    expect(html).toContain('aria-label="Remove shot.png"');
    expect(html).toContain('aria-label="Remove components"');
  });

  it("renders clickable open button only in readonly mode for in-repo non-directory items", () => {
    const html = render(MaviAttachmentBar, {
      props: {
        readonly: true,
        root: "/repo",
        onOpenFile: vi.fn(),
        attachments: [
          makeInfo({ name: "spec.md", path: "/repo/docs/spec.md", kind: "file" }),
          makeInfo({ name: "secret.txt", path: "/outside/secret.txt", kind: "file" }),
          makeInfo({ name: "src", path: "/repo/src", kind: "directory", sizeBytes: null }),
          makeInfo({ name: "paste.png", path: null, kind: "image", mimeType: "image/png", sizeBytes: 512 }),
        ],
      },
    }).body;

    expect(html).toContain('aria-label="Open spec.md"');
    expect(html).toContain("docs/spec.md");
    expect(html).not.toContain('aria-label="Open secret.txt"');
    expect(html).not.toContain('aria-label="Open src"');
    expect(html).not.toContain('aria-label="Open paste.png"');
    expect(html).not.toContain("Remove spec.md");
    expect(attachmentBarSource).toContain("onOpenFile?.(rel)");
  });

  it("renders compact removable chip for element_context in composer and collapsible read-only details card in timeline", () => {
    const elementContext = {
      url: "http://localhost:5173/dashboard",
      picks: [
        {
          url: "http://localhost:5173/dashboard",
          selector: "button#deploy.cta",
          tag: "button",
          text: "Deploy now",
          width: 120,
          height: 36,
        },
      ],
      note: "Align with header",
    };

    const composerHtml = render(MaviAttachmentBar, {
      props: {
        root: "/repo",
        attachments: [
          makeDraft({
            id: "el-1",
            path: null,
            relativePath: null,
            name: "button#deploy.cta",
            kind: "element_context",
            mimeType: "application/json",
            sizeBytes: null,
            elementContext,
          }),
        ],
        onRemove: vi.fn(),
      },
    }).body;

    expect(composerHtml).toContain("button#deploy.cta");
    expect(composerHtml).toContain('aria-label="Remove button#deploy.cta"');
    expect(composerHtml).not.toContain("<details");

    const timelineHtml = render(MaviAttachmentBar, {
      props: {
        readonly: true,
        root: "/repo",
        attachments: [
          makeInfo({
            path: null,
            name: "button#deploy.cta",
            kind: "element_context",
            mimeType: "application/json",
            sizeBytes: null,
            elementContext,
          }),
        ],
      },
    }).body;

    expect(timelineHtml).toContain("<details");
    expect(timelineHtml).toContain("mavi-el-card");
    expect(timelineHtml).toContain("http://localhost:5173/dashboard");
    expect(timelineHtml).toContain("button#deploy.cta");
    expect(timelineHtml).toContain("Deploy now");
    expect(timelineHtml).toContain("120×36");
    expect(timelineHtml).not.toContain('aria-label="Remove button#deploy.cta"');
  });
});

describe("MaviComposer attachments", () => {
  const baseProps = {
    working: false,
    queue: [] as readonly string[],
    pendingApprovals: 0,
    onSend: vi.fn(async () => {}),
    onStop: vi.fn(async () => {}),
    onUnqueue: vi.fn(),
    onReviewApproval: vi.fn(),
  };

  it("renders Paperclip button, hidden file input, attachment bar, drop cue only when local-only, and queue badges", () => {
    const html = render(MaviComposer, {
      props: {
        ...baseProps,
        draft: "",
        dropActive: true,
        attachments: [makeDraft({ name: "notes.txt", sizeBytes: 120 })],
        queue: ["First queued", ""],
        queuedAttachments: [[makeDraft()], [makeDraft(), makeDraft({ id: "att-2", name: "b.png" })]],
      },
    }).body;

    expect(html).toContain('aria-label="Attach files"');
    expect(html).toContain('type="file"');
    expect(html).toContain("multiple");
    // Suppresses duplicate inline cue when parent MaviView overlay (dropActive) is active.
    expect(html).toContain("mavi-composer-drop");
    expect(html).not.toContain("Drop files to attach");
    expect(html).toContain("notes.txt");
    // Send button is enabled even when draft text is empty if attachments exist.
    expect(html).toMatch(/<button[^>]*data-variant="primary"[^>]*>[\s\S]*Send[\s\S]*<\/button>/);
    expect(html).not.toMatch(/<button[^>]*data-variant="primary"[^>]*disabled/);
    // Queue attachment count badges and fallback label for attachment-only queued message.
    expect(html).toContain("2 attachments");
    expect(html).toContain('title="1 attached"');
    expect(html).toContain('title="2 attached"');
  });

  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(composerSource, { generate: "client", filename: "MaviComposer.svelte" });
    expect(warnings).toEqual([]);
  });

  it("wires /attach, isTauri picker vs file input, window drag reset, Escape guard, paste, and clearing on send", () => {
    expect(composerInputSource).toContain('cmd.id === "attach"');
    expect(composerInputSource).toContain('input.value = ""');
    expect(composerInputSource).toContain("#dragDepth = 0");
    expect(composerInputSource).toContain('event.key === "Escape" && !this.text && this.#options.onEscapeEmpty');
    expect(composerInputSource).toContain("terminalDropZones.currentInAppDrag()");
    expect(composerInputSource).toContain('types.includes("application/x-waylode-filepath")');
    expect(composerInputSource).toContain("terminalDropZones.endInAppDrag()");
    expect(composerInputSource).toContain("extractClipboardImageFiles(event.clipboardData)");

    expect(composerSource).toContain("createComposerInput({");
    expect(composerSource).toContain("onAttachTrigger: () => triggerAttach()");
    expect(composerSource).toContain("isTauri() && onPickFiles");
    expect(composerSource).toContain("await onPickFiles()");
    expect(composerSource).toContain("fileInputEl?.click()");
    expect(composerSource).toContain("onchange={input.handleFileInputChange}");
    expect(composerSource).toContain("<svelte:window ondragend={input.resetDrag} ondrop={input.resetDrag} onblur={input.resetDrag} />");
    expect(composerSource).toContain("{#if input.localDragOver && !dropActive}");
    expect(composerSource).toContain("working && attachments.length === 0 ? () => stop() : undefined");
    expect(composerSource).toContain("onpaste={input.handlePaste}");
    expect(composerSource).toContain("await onSend(value, sentAttachments)");
    expect(composerSource).toContain("onAttachmentsChange?.(attachments.filter((a) => !sentIds.has(a.id)))");
    for (const symbol of [
      "hasAcceptedDrag",
      "handleDragEnter",
      "handleDragOver",
      "handleDragLeave",
      "handleDrop",
      "handlePaste",
      "applyReplacement",
      "insertTrigger",
      "triggerSuppressed",
    ]) {
      expect(composerSource).not.toContain(`function ${symbol}`);
    }
    // Ensure the pre-existing 1-line deletion in .mavi-composer-wrap stays preserved.
    expect(composerSource).not.toContain("linear-gradient(to bottom, transparent, rgb(var(--c-bg)) 18px)");
  });
});

describe("MaviNewThread attachments", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(newThreadSource, { generate: "client", filename: "MaviNewThread.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders Paperclip button, hidden file input, attachment bar, and suppresses duplicate drop cue under dropActive", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        dropActive: true,
        initialAttachments: [makeDraft({ name: "diagram.png", kind: "image", mimeType: "image/png" })],
      },
    }).body;

    expect(html).toContain('aria-label="Attach files"');
    expect(html).toContain('type="file"');
    expect(html).toContain("multiple");
    expect(html).toContain("mavi-hero-drop");
    expect(html).not.toContain("Drop files to attach");
    expect(html).toContain("diagram.png");
    expect(newThreadSource).toContain("(input.text.trim().length > 0 || attachments.length > 0)");
  });

  it("wires attachPaths/attachFiles exports, planPathAttachments, window drag reset, agy notice, and SSH note", () => {
    expect(newThreadSource).toContain("createComposerInput({");
    expect(newThreadSource).toContain("export async function attachPaths(");
    expect(newThreadSource).toContain("export async function attachFiles(");
    expect(newThreadSource).toContain("planPathAttachments(attachments, paths)");
    expect(newThreadSource).toContain("<svelte:window ondragend={input.resetDrag} ondrop={input.resetDrag} onblur={input.resetDrag} />");
    expect(newThreadSource).toContain("{#if input.localDragOver && !dropActive}");
    expect(newThreadSource).toContain("onAttachTrigger: () => pickFiles()");
    expect(newThreadSource).toContain("onDropPaths: (paths) => attachPaths(paths)");
    expect(newThreadSource).toContain("onDropFiles: (files) => attachFiles(files)");
    expect(newThreadSource).toContain("onchange={input.handleFileInputChange}");
    expect(newThreadSource).toContain("onpaste={input.handlePaste}");
    expect(newThreadSource).toContain("formatAttachmentsForPlainPrompt(finalMessage, attachments, repoPath)");
    expect(newThreadSource).toContain("attachments: supportsAttachments && attachments.length > 0 ? [...attachments] : undefined");
    expect(newThreadSource).toContain("Local file paths cannot be read directly on the remote SSH host; inline images still work.");
    expect(newThreadSource).toContain("Clipboard images without a file path can't be sent directly to Antigravity; save the image to a file first.");
    for (const symbol of [
      "hasAcceptedDrag",
      "handleDragEnter",
      "handleDragOver",
      "handleDragLeave",
      "handleDrop",
      "handlePaste",
      "applyReplacement",
      "insertTrigger",
      "triggerSuppressed",
    ]) {
      expect(newThreadSource).not.toContain(`function ${symbol}`);
      expect(newThreadSource).not.toContain(`let ${symbol}`);
    }
  });
});

describe("MaviTimeline attachments", () => {
  const threadWithAttachments = (): ThreadState => ({
    ...emptyThread(),
    items: [
      {
        kind: "user",
        id: "u-1",
        turn: 1,
        text: "Please check these files.",
        at: 1700000000000,
        attachments: [
          makeInfo({ name: "readme.md", path: "/repo/docs/readme.md", sizeBytes: 512 }),
          makeInfo({ name: "preview.png", path: null, kind: "image", mimeType: "image/png", sizeBytes: 1024 }),
        ],
      },
    ],
  });

  it("renders user attachments in both bubbles and editorial message styles", () => {
    const bubblesHtml = render(MaviTimeline, {
      props: {
        thread: threadWithAttachments(),
        root: "/repo",
        working: false,
        messageStyle: "bubbles",
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(bubblesHtml).toContain("mavi-user-row");
    expect(bubblesHtml).toContain("readme.md");
    expect(bubblesHtml).toContain("docs/readme.md");
    expect(bubblesHtml).toContain("preview.png");
    expect(bubblesHtml).toContain('aria-label="Open readme.md"');

    const editorialHtml = render(MaviTimeline, {
      props: {
        thread: threadWithAttachments(),
        root: "/repo",
        working: false,
        messageStyle: "editorial",
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(editorialHtml).toContain("mavi-user-editorial");
    expect(editorialHtml).toContain("readme.md");
    expect(editorialHtml).toContain("preview.png");
    expect(timelineSource).toContain("<MaviAttachmentBar attachments={row.item.attachments} readonly {root} onOpenFile={onOpenAttachment ?? onOpenFile} />");
  });
});

describe("MaviPane drop-zone and attachment wiring", () => {
  it("renders one pane per layout entry, each owning its conversation's wiring", () => {
    expect(viewSource).toContain("{#each maviStore.panes as pane, index (pane.id)}");
    expect(viewSource).toContain("threadKey={pane.key}");
    expect(viewSource).not.toContain("terminalDropZones.register({");
  });

  it("registers a per-pane mavi-chat drop zone, disables edge splitting, and renders drop overlay", () => {
    expect(paneSource).toContain("terminalDropZones.register({");
    // One id per pane: the registry keys targets by id, so a shared id lets the last pane take every drop.
    expect(paneSource).toContain("id: `mavi-chat:${paneId}`");
    expect(paneSource).toContain('!paneEl.closest("[inert]")');
    expect(paneSource).toContain("paneEl.offsetParent !== null");
    expect(paneSource).toContain("canSplitEdges: () => false");
    expect(paneSource).toContain("newThreadRef?.attachPaths(paths)");
    expect(paneSource).toContain("attachPathsToThread(record.key, paths)");
    expect(paneSource).toContain("planPathAttachments(existing, paths)");
    expect(paneSource).toContain("<svelte:window ondragend={resetMainDrag} ondrop={resetMainDrag} onblur={resetMainDrag} />");
    expect(paneSource).toContain("onOpenAttachment={openAttachmentFile}");
    expect(paneSource).toContain("bind:this={composerRef}");
    expect(paneSource).toContain("Resume this thread to attach files");
    expect(paneSource).toContain('types.includes("application/x-waylode-filepath")');
    expect(paneSource).toContain("mavi-drop-overlay pointer-events-none");
    expect(paneSource).toContain("onSend={(text, attachments) => maviStore.send(record.key, text, attachments)}");
    expect(paneSource).toContain("queuedAttachments={maviStore.queuedAttachments[record.key] ?? []}");
    expect(paneSource).toContain("attachments={maviStore.draftAttachments[record.key] ?? []}");
    expect(paneSource).toContain("mavi-reconnecting-banner");
    expect(paneSource).toContain("mavi-uploading-banner");
    expect(paneSource).toContain("Directory attachments are not supported on remote SSH threads");
  });

  it("renders MaviComposer reconnecting and uploading states cleanly", () => {
    const { warnings } = compile(composerSource, { generate: "client", filename: "MaviComposer.svelte" });
    expect(warnings).toEqual([]);

    const reconnectingHtml = render(MaviComposer, {
      props: {
        working: false,
        reconnecting: true,
        remote: true,
        queue: ["queued msg"],
        pendingApprovals: 0,
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;
    expect(reconnectingHtml).toContain("Reconnecting SSH…");
    expect(reconnectingHtml).toContain("Sends when reconnected");
    expect(reconnectingHtml).toContain("Queue");

    const uploadingHtml = render(MaviComposer, {
      props: {
        working: false,
        reconnecting: false,
        uploadingCount: 2,
        remote: true,
        queue: [],
        pendingApprovals: 0,
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;
    expect(uploadingHtml).toContain("Uploading 2 attachments over SSH…");
    expect(uploadingHtml).toContain("Uploading…");
  });
});
