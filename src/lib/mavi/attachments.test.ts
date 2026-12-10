import { describe, expect, it, vi } from "vitest";
import {
  MAX_MAVI_ATTACHMENTS,
  MAX_MAVI_IMAGE_BYTES,
  attachmentDraftFromInfo,
  buildElementHandoffDrafts,
  extractClipboardImageFiles,
  fallbackTitleForAttachments,
  formatAttachmentsForPlainPrompt,
  formatBytes,
  inferAttachmentKind,
  inferMimeType,
  mergeAttachments,
  planPathAttachments,
  readBrowserFiles,
  toAttachmentInputs,
} from "./attachments";
import type { MaviAttachmentDraft, MaviAttachmentInfo } from "./types";

function makeDraft(overrides: Partial<MaviAttachmentDraft> = {}): MaviAttachmentDraft {
  return {
    id: overrides.id ?? "d1",
    path: "path" in overrides ? (overrides.path ?? null) : "/repo/src/a.ts",
    relativePath: "relativePath" in overrides ? (overrides.relativePath ?? null) : "src/a.ts",
    name: overrides.name ?? "a.ts",
    kind: overrides.kind ?? "file",
    mimeType: "mimeType" in overrides ? (overrides.mimeType ?? null) : "text/typescript",
    sizeBytes: "sizeBytes" in overrides ? (overrides.sizeBytes ?? null) : 120,
    ...(overrides.previewDataUrl !== undefined ? { previewDataUrl: overrides.previewDataUrl } : {}),
    ...(overrides.dataBase64 !== undefined ? { dataBase64: overrides.dataBase64 } : {}),
    ...(overrides.warning !== undefined ? { warning: overrides.warning } : {}),
  };
}

describe("attachment constants and inference", () => {
  it("exports expected attachment limits", () => {
    expect(MAX_MAVI_ATTACHMENTS).toBe(12);
    expect(MAX_MAVI_IMAGE_BYTES).toBe(5 * 1024 * 1024);
  });

  it("infers mime types from filenames and paths", () => {
    expect(inferMimeType("/tmp/shot.PNG")).toBe("image/png");
    expect(inferMimeType("photo.jpeg")).toBe("image/jpeg");
    expect(inferMimeType("anim.gif")).toBe("image/gif");
    expect(inferMimeType("pic.webp")).toBe("image/webp");
    expect(inferMimeType("src/app.ts")).toBe("text/typescript");
    expect(inferMimeType("README.md")).toBe("text/markdown");
    expect(inferMimeType("Makefile")).toBeNull();
    expect(inferMimeType(".gitignore")).toBeNull();
    expect(inferMimeType("dir/")).toBeNull();
  });

  it("infers attachment kind from mimeType, extension, or trailing slash", () => {
    expect(inferAttachmentKind("shot.png")).toBe("image");
    expect(inferAttachmentKind("blob", "image/webp")).toBe("image");
    expect(inferAttachmentKind("diagram.svg")).toBe("file");
    expect(inferAttachmentKind("src/lib/")).toBe("directory");
    expect(inferAttachmentKind("folder", "inode/directory")).toBe("directory");
    expect(inferAttachmentKind("src/index.ts")).toBe("file");
  });
});

describe("attachmentDraftFromInfo", () => {
  it("computes relativePath inside root, generates unique ids, and preserves optional fields", () => {
    const info: MaviAttachmentInfo = {
      path: "/repo/assets/logo.png",
      name: "logo.png",
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 2048,
      previewDataUrl: "data:image/png;base64,AAAA",
      warning: null,
    };
    const a = attachmentDraftFromInfo(info, "/repo");
    const b = attachmentDraftFromInfo({ ...info, path: "/other/logo.png" }, "/repo");
    expect(a.id).not.toBe(b.id);
    expect(a.relativePath).toBe("assets/logo.png");
    expect(a.previewDataUrl).toBe("data:image/png;base64,AAAA");
    expect(b.relativePath).toBeNull();
    expect(attachmentDraftFromInfo({ ...info, path: null }, "/repo").relativePath).toBeNull();
  });
});

describe("mergeAttachments", () => {
  it("deduplicates by non-null path, keeps pathless items distinct, and enforces maxCount", () => {
    const existing = [
      makeDraft({ id: "1", path: "/repo/a.ts", name: "a.ts" }),
      makeDraft({ id: "2", path: null, relativePath: null, name: "paste.png", kind: "image" }),
    ];
    const incoming = [
      makeDraft({ id: "3", path: "/repo/a.ts", name: "a.ts" }),
      makeDraft({ id: "4", path: "/repo/b.ts", name: "b.ts" }),
      makeDraft({ id: "5", path: "/repo/b.ts", name: "b.ts" }),
      makeDraft({ id: "6", path: null, relativePath: null, name: "paste2.png", kind: "image" }),
      makeDraft({ id: "7", path: "/repo/c.ts", name: "c.ts" }),
    ];
    const merged = mergeAttachments(existing, incoming, 4);
    expect(merged.items.map((i) => i.id)).toEqual(["1", "2", "4", "6"]);
    expect(merged.dropped).toBe(1);
  });

  it("caps existing items when maxCount is smaller", () => {
    const existing = [makeDraft({ id: "1", path: "/a" }), makeDraft({ id: "2", path: "/b" })];
    const merged = mergeAttachments(existing, [], 1);
    expect(merged.items.map((i) => i.id)).toEqual(["1"]);
    expect(merged.dropped).toBe(1);
  });
});

describe("planPathAttachments", () => {
  it("deduplicates against existing and incoming paths before applying remaining capacity", () => {
    const existing = [
      makeDraft({ id: "1", path: "/repo/a.ts" }),
      makeDraft({ id: "2", path: "/repo/b.ts" }),
    ];
    const plan = planPathAttachments(
      existing,
      ["/repo/a.ts", "", "/repo/c.ts", "/repo/c.ts", "/repo/d.ts", "/repo/e.ts"],
      4,
    );
    expect(plan).toEqual({
      toInspect: ["/repo/c.ts", "/repo/d.ts"],
      skipped: 1,
    });
  });

  it("reports all unique incoming paths as skipped when already at capacity", () => {
    const existing = [makeDraft({ id: "1", path: "/repo/a.ts" })];
    expect(planPathAttachments(existing, ["/repo/a.ts", "/repo/b.ts", "/repo/c.ts"], 1)).toEqual({
      toInspect: [],
      skipped: 2,
    });
  });
});

describe("toAttachmentInputs", () => {
  it("omits dataBase64 when path is present and retains it when path is null", () => {
    const diskImage = makeDraft({
      path: "/repo/img.png",
      name: "img.png",
      kind: "image",
      mimeType: "image/png",
      dataBase64: "SHOULD_NOT_BE_SENT",
      previewDataUrl: "data:image/png;base64,AAA",
      sizeBytes: 100,
    });
    const pastedImage = makeDraft({
      path: null,
      relativePath: null,
      name: "paste.png",
      kind: "image",
      mimeType: "image/png",
      dataBase64: "RAWBASE64",
      sizeBytes: 50,
    });
    expect(toAttachmentInputs([diskImage, pastedImage])).toEqual([
      { path: "/repo/img.png", name: "img.png", kind: "image", mimeType: "image/png", sizeBytes: 100 },
      {
        path: null,
        name: "paste.png",
        kind: "image",
        mimeType: "image/png",
        dataBase64: "RAWBASE64",
        sizeBytes: 50,
      },
    ]);
  });
});

describe("formatAttachmentsForPlainPrompt & fallbackTitleForAttachments", () => {
  it("formats relative files, directories, and images cleanly", () => {
    expect(formatAttachmentsForPlainPrompt("  hello  ", [], "/repo")).toBe("hello");
    const drafts = [
      makeDraft({ path: "/repo/src/main.ts", relativePath: "src/main.ts", name: "main.ts", kind: "file" }),
      makeDraft({ path: "/repo/src/lib", relativePath: "src/lib", name: "lib", kind: "directory" }),
      makeDraft({ path: "/outside/pic.png", relativePath: null, name: "pic.png", kind: "image" }),
      makeDraft({ path: null, relativePath: null, name: "clipboard.png", kind: "image" }),
    ];
    expect(formatAttachmentsForPlainPrompt("Inspect these", drafts, "/repo")).toBe(
      [
        "Inspect these",
        "",
        "Attached files:",
        "- src/main.ts (file)",
        "- src/lib/ (directory)",
        "- /outside/pic.png (image)",
        "- clipboard.png (image, clipboard/in-memory — no disk path)",
      ].join("\n"),
    );
    expect(formatAttachmentsForPlainPrompt("", [drafts[0]!], "/repo")).toBe(
      "Attached files:\n- src/main.ts (file)",
    );
  });

  it("builds fallback titles for empty, single, and multiple attachments", () => {
    expect(fallbackTitleForAttachments(undefined)).toBe("");
    expect(fallbackTitleForAttachments([])).toBe("");
    expect(fallbackTitleForAttachments([makeDraft({ name: "screen.png" })])).toBe("Attached screen.png");
    expect(fallbackTitleForAttachments([makeDraft({ name: "a.png" }), makeDraft({ name: "b.png" })])).toBe(
      "Attached 2 files",
    );
  });
});

describe("readBrowserFiles", () => {
  it("reads inlineable images <= 5 MiB into dataBase64 and previewDataUrl", async () => {
    const bytes = new Uint8Array([137, 80, 78, 71]);
    const file = new File([bytes], "shot.png", { type: "image/png" });
    const drafts = await readBrowserFiles([file]);
    expect(drafts).toHaveLength(1);
    expect(drafts[0]).toMatchObject({
      path: null,
      relativePath: null,
      name: "shot.png",
      kind: "image",
      mimeType: "image/png",
      sizeBytes: 4,
      dataBase64: "iVBORw==",
      previewDataUrl: "data:image/png;base64,iVBORw==",
    });
  });

  it("marks oversized images > 5 MiB as metadata-only with a warning", async () => {
    const big = new Uint8Array(MAX_MAVI_IMAGE_BYTES + 1);
    const file = new File([big], "huge.jpg", { type: "image/jpeg" });
    const drafts = await readBrowserFiles([file]);
    expect(drafts[0]).toMatchObject({
      path: null,
      name: "huge.jpg",
      kind: "image",
      mimeType: "image/jpeg",
      sizeBytes: MAX_MAVI_IMAGE_BYTES + 1,
    });
    expect(drafts[0]!.dataBase64).toBeUndefined();
    expect(drafts[0]!.previewDataUrl).toBeUndefined();
    expect(drafts[0]!.warning).toContain("5.0 MiB");
  });

  it("creates metadata-only drafts for non-image files and handles read failures", async () => {
    const txt = new File(["hello"], "notes.txt", { type: "text/plain" });
    const broken = {
      name: "broken.png",
      type: "image/png",
      size: 10,
      arrayBuffer: vi.fn(async () => {
        throw new Error("disk error");
      }),
    } as unknown as File;
    const drafts = await readBrowserFiles([txt, broken]);
    expect(drafts[0]).toMatchObject({
      path: null,
      name: "notes.txt",
      kind: "file",
      mimeType: "text/plain",
      sizeBytes: 5,
    });
    expect(drafts[0]!.dataBase64).toBeUndefined();
    expect(drafts[0]!.warning).toBeUndefined();
    expect(drafts[1]).toMatchObject({
      name: "broken.png",
      kind: "image",
      warning: "Couldn't read image data.",
    });
  });
});

describe("extractClipboardImageFiles", () => {
  it("extracts image files from clipboard items or falls back to files", () => {
    expect(extractClipboardImageFiles(null)).toEqual([]);
    const png = new File([new Uint8Array([1, 2])], "clip.png", { type: "image/png" });
    const txt = new File(["abc"], "clip.txt", { type: "text/plain" });

    const withItems = {
      items: [
        { kind: "string", type: "text/plain", getAsFile: () => null },
        { kind: "file", type: "text/plain", getAsFile: () => txt },
        { kind: "file", type: "image/png", getAsFile: () => png },
      ],
      files: [],
    } as unknown as DataTransfer;
    expect(extractClipboardImageFiles(withItems)).toEqual([png]);

    const filesOnly = {
      items: [],
      files: [txt, png],
    } as unknown as DataTransfer;
    expect(extractClipboardImageFiles(filesOnly)).toEqual([png]);
  });
});

describe("formatBytes", () => {
  it("formats byte sizes concisely and returns empty string for invalid values", () => {
    expect(formatBytes(null)).toBe("");
    expect(formatBytes(undefined)).toBe("");
    expect(formatBytes(-1)).toBe("");
    expect(formatBytes(Number.NaN)).toBe("");
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KiB");
    expect(formatBytes(20 * 1024)).toBe("20 KiB");
    expect(formatBytes(2.5 * 1024 * 1024)).toBe("2.5 MiB");
    expect(formatBytes(3 * 1024 * 1024 * 1024)).toBe("3.0 GiB");
  });
});

describe("element_context attachments and buildElementHandoffDrafts", () => {
  const samplePick = {
    selector: "button#deploy.cta",
    short_selector: "button#deploy",
    tag: "button",
    id: "deploy",
    classes: ["cta"],
    text: "Deploy now",
    url: "http://localhost:5173/dashboard",
    rect: { x: 10, y: 20, width: 120, height: 36 },
    viewport_width: 800,
    viewport_height: 600,
  };

  it("builds local image attachment plus element_context draft when imagePath is provided", () => {
    const result = buildElementHandoffDrafts(
      {
        picks: [samplePick],
        note: "Fix button alignment",
        captureMode: "crop",
        includeStyles: false,
        includeAncestors: false,
        imagePath: "/tmp/captures/crop-1.png",
        imageBase64: "iVBORw==",
        imageMimeType: "image/png",
        imageSizeBytes: 128,
        previewDataUrl: "data:image/png;base64,iVBORw==",
      },
      { isSsh: false, root: "/repo" },
    );

    expect(result.warning).toBeNull();
    expect(result.drafts).toHaveLength(2);
    expect(result.drafts[0]).toMatchObject({
      kind: "image",
      path: "/tmp/captures/crop-1.png",
      mimeType: "image/png",
    });
    expect(result.drafts[1]).toMatchObject({
      kind: "element_context",
      path: null,
      elementContext: {
        url: "http://localhost:5173/dashboard",
        picks: [
          expect.objectContaining({
            selector: "button#deploy.cta",
            url: "http://localhost:5173/dashboard",
            text: "Deploy now",
            width: 120,
            height: 36,
          }),
        ],
        note: "Fix button alignment",
      },
    });

    const inputs = toAttachmentInputs(result.drafts);
    expect(inputs[0]).toMatchObject({
      kind: "image",
      path: "/tmp/captures/crop-1.png",
    });
    expect(inputs[0]!.dataBase64).toBeUndefined();
    expect(inputs[1]).toMatchObject({
      kind: "element_context",
      path: null,
      elementContext: expect.objectContaining({ note: "Fix button alignment" }),
    });
  });

  it("inlines base64 image for SSH threads within MAX_MAVI_IMAGE_BYTES and warns when oversized", () => {
    const small = buildElementHandoffDrafts(
      {
        picks: [samplePick],
        note: "",
        captureMode: "crop",
        includeStyles: false,
        includeAncestors: false,
        imagePath: "/tmp/captures/crop-1.png",
        imageBase64: "iVBORw==",
        imageMimeType: "image/png",
        imageSizeBytes: 1024,
        previewDataUrl: "data:image/png;base64,iVBORw==",
      },
      { isSsh: true, root: null },
    );
    expect(small.warning).toBeNull();
    expect(small.drafts).toHaveLength(2);
    expect(small.drafts[0]).toMatchObject({
      kind: "image",
      path: null,
      dataBase64: "iVBORw==",
      mimeType: "image/png",
    });
    expect(small.drafts[1]!.kind).toBe("element_context");

    const oversized = buildElementHandoffDrafts(
      {
        picks: [samplePick],
        note: "",
        captureMode: "crop",
        includeStyles: false,
        includeAncestors: false,
        imagePath: "/tmp/captures/huge.png",
        imageBase64: "AAAA",
        imageMimeType: "image/png",
        imageSizeBytes: MAX_MAVI_IMAGE_BYTES + 1024,
        previewDataUrl: null,
      },
      { isSsh: true, root: null },
    );
    expect(oversized.warning).toContain("5.0 MiB");
    expect(oversized.drafts).toHaveLength(1);
    expect(oversized.drafts[0]!.kind).toBe("element_context");
  });

  it("round-trips elementContext through attachmentDraftFromInfo and formats for plain prompt", () => {
    const info: MaviAttachmentInfo = {
      path: null,
      name: "button#deploy",
      kind: "element_context",
      mimeType: "application/json",
      sizeBytes: null,
      elementContext: {
        url: "http://localhost:5173/",
        picks: [{ selector: "button#deploy", tag: "button", url: "http://localhost:5173/" }],
        note: "Check focus ring",
      },
    };
    const draft = attachmentDraftFromInfo(info, "/repo");
    expect(draft.elementContext).toEqual(info.elementContext);
    const plain = formatAttachmentsForPlainPrompt("Fix this", [draft], "/repo");
    expect(plain).toContain("button#deploy");
    expect(plain).toContain("element context");
  });
});
