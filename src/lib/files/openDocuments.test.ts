// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

import { invoke } from "../ipc/invoke";
import { clearEditorDraftRegistryForTests, unsavedEditorDrafts } from "./editorDraftRegistry";
import {
  clearExplorerBrowseFolder,
  setExplorerBrowseFolder,
} from "./explorerFolder";
import { UnbasedDraft } from "./fileWrite";
import {
  claimDocuments,
  clearOpenDocumentsForTests,
  discardDraft,
  documentConflict,
  documentIn,
  documentKey,
  draftPaths,
  editDocument,
  getDocument,
  holdDocument,
  isDocumentReadOnly,
  isHeldElsewhere,
  loadDocument,
  normalizeDocumentPath,
  openDocuments,
  refreshHeldDocuments,
  saveDocument,
  saveDraftAsNewFile,
} from "./openDocuments";
import { editorFileSaveQueue } from "./serialSave";
import type { FileBlob } from "./types";

const invokeMock = vi.mocked(invoke);
const REPO = "/work/repo";

interface Disk {
  text: string;
  base: string;
}

/** A host that answers reads and writes from per-checkout, per-path files. */
function fakeHost(files: Record<string, Disk>, eol?: FileBlob["eol"]) {
  const writes: Record<string, unknown>[] = [];
  const reads: string[] = [];
  let writeGate: Promise<void> | null = null;
  let readGate: Promise<void> | null = null;
  let nextBase = 1;
  invokeMock.mockImplementation((async (cmd: string, args: Record<string, unknown>) => {
    const id = `${args.repoPath}:${args.filePath}`;
    if (cmd === "cmd_get_file_blob") {
      reads.push(id);
      if (readGate) await readGate;
      const disk = files[id];
      if (!disk) throw new Error(`no such file ${id}`);
      const blob: FileBlob = {
        path: String(args.filePath),
        is_binary: false,
        is_image: false,
        mime: "text/plain",
        text: disk.text,
        invalid_utf8_bytes: 0,
        eol: eol ?? (disk.text.includes("\r\n") ? "crlf" : "lf"),
        disk_base: disk.base,
      };
      return blob;
    }
    if (cmd === "cmd_write_file_content") {
      writes.push(args);
      if (writeGate) await writeGate;
      const disk = files[id];
      if (args.expectedBase !== null && disk && args.expectedBase !== disk.base) {
        throw {
          code: "changed_on_disk",
          message: "changed on disk",
          path: args.filePath,
          expected: String(args.expectedBase),
          actual: disk.base,
        };
      }
      const base = `w${nextBase++}`;
      files[id] = { text: String(args.content), base };
      return { policy: null, output: { disk_base: base } };
    }
    throw new Error(`unexpected command ${cmd}`);
  }) as unknown as typeof invoke);
  return {
    writes,
    reads,
    gateWrites() {
      let open!: () => void;
      writeGate = new Promise<void>((resolve) => (open = resolve));
      return () => {
        writeGate = null;
        open();
      };
    },
    gateReads() {
      let open!: () => void;
      readGate = new Promise<void>((resolve) => (open = resolve));
      return () => {
        readGate = null;
        open();
      };
    },
  };
}

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  invokeMock.mockReset();
  clearExplorerBrowseFolder();
  clearOpenDocumentsForTests();
  clearEditorDraftRegistryForTests();
});

afterEach(() => {
  clearExplorerBrowseFolder();
  clearOpenDocumentsForTests();
});

describe("document identity", () => {
  it("names one document per checkout and normalized path, and nothing looser", () => {
    expect(normalizeDocumentPath("./src//a.ts")).toBe("src/a.ts");
    expect(normalizeDocumentPath("src/./a.ts")).toBe("src/a.ts");
    // `..` needs the tree to resolve and a name's case is the host's to judge.
    expect(normalizeDocumentPath("src/../a.ts")).toBe("src/../a.ts");
    expect(documentKey(REPO, "./src/a.ts")).toBe(documentKey(REPO, "src/a.ts"));
    expect(documentKey(REPO, "src/A.ts")).not.toBe(documentKey(REPO, "src/a.ts"));
    expect(documentKey("/work/other", "src/a.ts")).not.toBe(documentKey(REPO, "src/a.ts"));
  });

  it("keeps the same path in two checkouts as two documents with their own drafts", async () => {
    fakeHost({
      [`${REPO}:a.ts`]: { text: "main\n", base: "m1" },
      ["/work/wt:a.ts"]: { text: "wt\n", base: "t1" },
    });
    holdDocument(REPO, "a.ts", "h1");
    holdDocument("/work/wt", "a.ts", "h2");
    await loadDocument(REPO, "a.ts");
    await loadDocument("/work/wt", "a.ts");
    editDocument(REPO, "a.ts", "main!\n", "main\n");
    const map = get(openDocuments);
    expect(documentIn(map, REPO, "a.ts")?.draft?.content).toBe("main!\n");
    expect(documentIn(map, "/work/wt", "a.ts")?.draft).toBeNull();
    expect(documentIn(map, "/work/wt", "a.ts")?.blob?.text).toBe("wt\n");
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
  });
});

describe("two hosts on one file", () => {
  it("holds one draft that either host's typing replaces, and one dirty entry for the quit guard", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    const code = holdDocument(REPO, "a.ts", "code");
    const split = holdDocument(REPO, "./a.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    await loadDocument(REPO, "./a.ts");

    editDocument(REPO, "a.ts", "one\ntwo\n", "one\n");
    editDocument(REPO, "./a.ts", "one\ntwo\nthree\n", "one\n");

    const doc = getDocument(REPO, "a.ts");
    expect(get(openDocuments).size).toBe(1);
    expect(doc?.draft).toEqual({ content: "one\ntwo\nthree\n", sourceContent: "one\n", base: "b1" });
    expect(draftPaths(REPO)).toEqual(["a.ts"]);
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
    code();
    split();
  });

  it("saves once from either host and leaves both clean", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    holdDocument(REPO, "a.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "one\ntwo\n", "one\n");

    await saveDocument(REPO, "a.ts", "one\ntwo\n");

    expect(host.writes).toHaveLength(1);
    expect(host.writes[0]).toMatchObject({ filePath: "a.ts", content: "one\ntwo\n", expectedBase: "b1" });
    // Only Overwrite asks the host to skip its encoder check.
    expect(host.writes[0]).not.toHaveProperty("overwrite");
    const doc = getDocument(REPO, "a.ts");
    expect(doc?.draft).toBeNull();
    expect(doc?.blob).toMatchObject({ text: "one\ntwo\n", disk_base: "w1" });
    expect(unsavedEditorDrafts()).toEqual([]);
  });

  it("raises one conflict for both hosts and lets Overwrite from either clear it", async () => {
    const files = { [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    holdDocument(REPO, "a.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine\n", "one\n");
    files[`${REPO}:a.ts`] = { text: "agent\n", base: "b2" };

    await expect(saveDocument(REPO, "a.ts", "mine\n")).rejects.toMatchObject({ code: "changed_on_disk" });
    await flush();

    const doc = getDocument(REPO, "a.ts");
    expect(doc?.draft?.content).toBe("mine\n");
    expect(documentConflict(doc)).toEqual({ actual: "b2" });
    // The refusal re-read the file, so a comparison shows what is there now.
    expect(doc?.blob?.text).toBe("agent\n");

    await saveDocument(REPO, "a.ts", "mine\n", { overrideBase: "b2", overwrite: true });
    expect(host.writes.at(-1)).toMatchObject({ expectedBase: "b2", overwrite: true, content: "mine\n" });
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
  });
});

describe("save lifecycle", () => {
  it("keeps text typed while a write was in flight as a draft re-based on what was saved", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "one\ntwo\n", "one\n");
    const open = host.gateWrites();
    const saving = saveDocument(REPO, "a.ts", "one\ntwo\n");
    await flush();
    editDocument(REPO, "a.ts", "one\ntwo\nthree\n", "one\n");
    open();
    await saving;

    expect(getDocument(REPO, "a.ts")?.draft).toEqual({
      content: "one\ntwo\nthree\n",
      sourceContent: "one\ntwo\n",
      base: "w1",
    });
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
    // The next save is judged against the version the first one produced.
    await saveDocument(REPO, "a.ts", "one\ntwo\nthree\n");
    expect(host.writes.at(-1)).toMatchObject({ expectedBase: "w1" });
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
  });

  it("serialises saves of one file and judges the second against the first's result", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    holdDocument(REPO, "a.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "a\n", "one\n");
    const open = host.gateWrites();
    const first = saveDocument(REPO, "a.ts", "a\n");
    const second = saveDocument(REPO, "a.ts", "a\n");
    await flush();
    expect(host.writes).toHaveLength(1);
    open();
    await Promise.all([first, second]);
    // The second run found no draft, so it saved against the blob the first left.
    expect(host.writes).toHaveLength(2);
    expect(host.writes[1]).toMatchObject({ expectedBase: "w1" });
  });

  it("refuses a draft with no recorded base and writes nothing until Overwrite names one", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    // Typed before any read landed: the draft has no version to be judged by.
    editDocument(REPO, "a.ts", "mine\n", "one\n");
    expect(getDocument(REPO, "a.ts")?.draft?.base).toBeNull();

    await expect(saveDocument(REPO, "a.ts", "mine\n")).rejects.toBeInstanceOf(UnbasedDraft);
    expect(host.writes).toHaveLength(0);
    expect(documentConflict(getDocument(REPO, "a.ts"))).toEqual({ actual: null });

    await saveDocument(REPO, "a.ts", "mine\n", { overrideBase: null, overwrite: true });
    expect(host.writes).toHaveLength(1);
    expect(host.writes[0]).toMatchObject({ expectedBase: null, overwrite: true });
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
  });

  it("keeps the draft when the write fails for any other reason, and records no conflict", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "two\n", "one\n");
    invokeMock.mockImplementationOnce((async () => {
      throw new Error("disk full");
    }) as unknown as typeof invoke);
    await expect(saveDocument(REPO, "a.ts", "two\n")).rejects.toThrow("disk full");
    expect(getDocument(REPO, "a.ts")?.draft?.content).toBe("two\n");
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
  });

  it("does not write when the host's precondition refuses, and leaves the draft", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "two\n", "one\n");
    await expect(
      saveDocument(REPO, "a.ts", "two\n", {
        beforeWrite: () => {
          throw new Error("Repository changed before save; the editor draft was kept");
        },
      }),
    ).rejects.toThrow("Repository changed");
    expect(host.writes).toHaveLength(0);
    expect(getDocument(REPO, "a.ts")?.draft?.content).toBe("two\n");
  });

  it("runs the after-save hook inside the queue, after the draft is completed", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "two\n", "one\n");
    const seen: Array<{ draft: unknown; pending: number }> = [];
    await saveDocument(REPO, "a.ts", "two\n", {
      afterSave: async () => {
        seen.push({ draft: getDocument(REPO, "a.ts")?.draft, pending: editorFileSaveQueue.pending });
      },
    });
    expect(seen).toEqual([{ draft: null, pending: 1 }]);
  });

  it("marks a draft conflicted as soon as a reloaded blob carries a different base", async () => {
    const files = { [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine\n", "one\n");
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
    files[`${REPO}:a.ts`] = { text: "agent\n", base: "b2" };
    await loadDocument(REPO, "a.ts", { force: true });
    expect(documentConflict(getDocument(REPO, "a.ts"))).toEqual({ actual: "b2" });
    // The draft's own base is untouched by a later keystroke.
    editDocument(REPO, "a.ts", "mine!\n", "agent\n");
    expect(getDocument(REPO, "a.ts")?.draft).toEqual({ content: "mine!\n", sourceContent: "one\n", base: "b1" });
    expect(host.writes).toHaveLength(0);
  });
});

describe("drafts", () => {
  it("is not a draft when the input is back to the baseline", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "two\n", "one\n");
    editDocument(REPO, "a.ts", "one\n", "one\n");
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
    expect(unsavedEditorDrafts()).toEqual([]);
  });

  it("drops the draft when it is edited back to the text it was made from, even after a reload", async () => {
    const files = { [`${REPO}:a.ts`]: { text: "v1 text", base: "3:v1" } };
    fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine", "v1 text");
    files[`${REPO}:a.ts`] = { text: "agent text", base: "9:v2" };
    await loadDocument(REPO, "a.ts", { force: true });
    // The editor now reports the reloaded text as its baseline with every keystroke.
    editDocument(REPO, "a.ts", "v1 text", "agent text");
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
  });

  it("compares disk versions as tokens: only a different one on both sides is a conflict", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "v1 text", base: "3:v1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine", "v1 text");
    const doc = getDocument(REPO, "a.ts");
    if (!doc?.blob) throw new Error("document not loaded");
    const reloaded = (disk_base: string | null | undefined) => ({ ...doc, blob: { ...doc.blob!, disk_base } });
    expect(documentConflict(reloaded("9:v2"))).toEqual({ actual: "9:v2" });
    expect(documentConflict(reloaded("3:v1"))).toBeNull();
    expect(documentConflict(reloaded(null))).toBeNull();
    expect(documentConflict(reloaded(undefined))).toBeNull();
    expect(documentConflict(undefined)).toBeNull();
    expect(documentConflict({ ...doc, draft: null })).toBeNull();
    // A draft with no recorded base has nothing to compare, until a save refuses it.
    expect(documentConflict({ ...reloaded("9:v2"), draft: { ...doc.draft!, base: null } })).toBeNull();
  });

  it("goes only when discarded, with its refusal", async () => {
    const files = { [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } };
    fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine\n", "one\n");
    files[`${REPO}:a.ts`] = { text: "agent\n", base: "b2" };
    await expect(saveDocument(REPO, "a.ts", "mine\n")).rejects.toBeDefined();
    discardDraft(REPO, "a.ts");
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
    expect(getDocument(REPO, "a.ts")?.refusal).toBeNull();
    // A new draft starts clean, not under the old refusal.
    await loadDocument(REPO, "a.ts", { force: true });
    editDocument(REPO, "a.ts", "again\n", "agent\n");
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
  });
});

describe("loading", () => {
  it("answers a loaded document from memory and joins a read already in flight", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    const open = host.gateReads();
    const first = loadDocument(REPO, "a.ts");
    const joined = loadDocument(REPO, "./a.ts");
    open();
    await Promise.all([first, joined]);
    expect(host.reads).toHaveLength(1);
    await loadDocument(REPO, "a.ts");
    expect(host.reads).toHaveLength(1);
    await loadDocument(REPO, "a.ts", { force: true });
    expect(host.reads).toHaveLength(2);
  });

  it("keeps the blob on screen through a forced read and blanks it only when asked to", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    const open = host.gateReads();
    const reload = loadDocument(REPO, "a.ts", { force: true });
    expect(getDocument(REPO, "a.ts")).toMatchObject({ loading: true, blob: { text: "one\n" } });
    open();
    await reload;
    const remount = host.gateReads();
    const blanked = loadDocument(REPO, "a.ts", { force: true, remount: true });
    expect(getDocument(REPO, "a.ts")).toMatchObject({ loading: true, blob: null });
    remount();
    await blanked;
    expect(getDocument(REPO, "a.ts")?.blob?.text).toBe("one\n");
  });

  it("lets only the newest read answer", async () => {
    const files = { [`${REPO}:a.ts`]: { text: "old\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    const open = host.gateReads();
    const stale = loadDocument(REPO, "a.ts", { force: true });
    files[`${REPO}:a.ts`] = { text: "new\n", base: "b2" };
    const fresh = loadDocument(REPO, "a.ts", { force: true });
    open();
    expect(await stale).toEqual({ status: "superseded" });
    expect(await fresh).toMatchObject({ status: "loaded" });
    expect(getDocument(REPO, "a.ts")?.blob?.text).toBe("new\n");
  });

  it("reports a failed read on the document and leaves no stale text", async () => {
    fakeHost({});
    holdDocument(REPO, "missing.ts", "code");
    const result = await loadDocument(REPO, "missing.ts");
    expect(result).toMatchObject({ status: "failed" });
    expect(getDocument(REPO, "missing.ts")).toMatchObject({ blob: null, loading: false });
    expect(getDocument(REPO, "missing.ts")?.error).toContain("no such file");
  });
});

describe("unloading", () => {
  it("drops a document when its last holder leaves and it has no draft", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    const code = holdDocument(REPO, "a.ts", "code");
    const split = holdDocument(REPO, "a.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    code();
    expect(getDocument(REPO, "a.ts")).toBeDefined();
    split();
    expect(getDocument(REPO, "a.ts")).toBeUndefined();
    expect(get(openDocuments).size).toBe(0);
  });

  it("keeps a document that carries a draft after every host has left, until it is discarded", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    const release = holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "two\n", "one\n");
    release();
    expect(getDocument(REPO, "a.ts")?.draft?.content).toBe("two\n");
    expect(unsavedEditorDrafts()).toEqual([{ repo: REPO, paths: ["a.ts"] }]);
    discardDraft(REPO, "a.ts");
    expect(getDocument(REPO, "a.ts")).toBeUndefined();
    expect(unsavedEditorDrafts()).toEqual([]);
  });

  it("does not bring a document back from a read that lands after it was unloaded", async () => {
    const host = fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    const release = holdDocument(REPO, "a.ts", "code");
    const open = host.gateReads();
    const read = loadDocument(REPO, "a.ts");
    release();
    open();
    expect(await read).toEqual({ status: "superseded" });
    expect(getDocument(REPO, "a.ts")).toBeUndefined();
  });

  it("counts a host's open-but-unshown file as held, per checkout, until it stops claiming it", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    holdDocument(REPO, "a.ts", "terminal-file:1");
    // The Code page has a.ts as a background tab; nothing of it is on screen.
    claimDocuments(REPO, "code-page", ["a.ts", "b.ts"]);
    expect(isHeldElsewhere(REPO, "a.ts", "terminal-file:1")).toBe(true);
    expect(isHeldElsewhere(REPO, "./b.ts", "terminal-file:1")).toBe(true);
    expect(isHeldElsewhere(REPO, "c.ts", "terminal-file:1")).toBe(false);
    expect(isHeldElsewhere("/work/other", "a.ts", "terminal-file:1")).toBe(false);
    // A host's own claim is not "elsewhere" to it.
    expect(isHeldElsewhere(REPO, "a.ts", "code-page")).toBe(true);
    expect(isHeldElsewhere(REPO, "b.ts", "code-page")).toBe(false);
    // A claim keeps no text: once the split leaves, nothing is loaded.
    expect(getDocument(REPO, "b.ts")).toBeUndefined();
    // A new claim replaces the old one.
    claimDocuments(REPO, "code-page", ["b.ts"]);
    expect(isHeldElsewhere(REPO, "a.ts", "terminal-file:1")).toBe(false);
    claimDocuments(REPO, "code-page", []);
    expect(isHeldElsewhere(REPO, "b.ts", "terminal-file:1")).toBe(false);
  });

  it("tells a host whether another still shows the file, and a release twice is one release", async () => {
    fakeHost({ [`${REPO}:a.ts`]: { text: "one\n", base: "b1" } });
    const code = holdDocument(REPO, "a.ts", "code");
    holdDocument(REPO, "a.ts", "terminal-file:1");
    expect(isHeldElsewhere(REPO, "a.ts", "code")).toBe(true);
    expect(isHeldElsewhere(REPO, "./a.ts", "terminal-file:1")).toBe(true);
    code();
    code();
    expect(isHeldElsewhere(REPO, "a.ts", "code")).toBe(true);
    expect(isHeldElsewhere(REPO, "a.ts", "terminal-file:1")).toBe(false);
  });
});

describe("read-only browse folder mode", () => {
  const FOLDER = "/Users/someone/Code/content/shorts/111-how-i-build";

  it("routes reads through cmd_get_folder_file_blob and blocks edits/saves while browse folder is active", async () => {
    const folderBlob: FileBlob = {
      path: "SHORTS.md",
      is_binary: false,
      is_image: false,
      mime: "text/markdown",
      text: "# How I Build\n",
      invalid_utf8_bytes: 0,
      eol: "lf",
      disk_base: null,
    };
    invokeMock.mockResolvedValueOnce(folderBlob);

    setExplorerBrowseFolder({
      folderPath: FOLDER,
      sourceRepoPath: REPO,
      truncated: false,
    });

    holdDocument(FOLDER, "SHORTS.md", "code");
    const loaded = await loadDocument(FOLDER, "SHORTS.md");
    expect(loaded).toEqual({ status: "loaded", blob: folderBlob });
    expect(invokeMock).toHaveBeenCalledWith("cmd_get_folder_file_blob", {
      folderPath: FOLDER,
      filePath: "SHORTS.md",
      withDigest: null,
    });
    expect(getDocument(FOLDER, "SHORTS.md")?.readOnly).toBe(true);
    expect(isDocumentReadOnly(FOLDER, "SHORTS.md")).toBe(true);

    // Edits are ignored so no draft or quit-guard entry is created.
    editDocument(FOLDER, "SHORTS.md", "# Modified\n", "# How I Build\n");
    expect(getDocument(FOLDER, "SHORTS.md")?.draft).toBeNull();
    expect(unsavedEditorDrafts()).toEqual([]);

    // Saves fail closed without touching cmd_write_file_content.
    await expect(saveDocument(FOLDER, "SHORTS.md", "# Modified\n")).rejects.toThrow(/read-only/i);
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it("supports explicit folderMode option even when explorerBrowseFolder is not set", async () => {
    const folderBlob: FileBlob = {
      path: "notes.md",
      is_binary: false,
      is_image: false,
      mime: "text/markdown",
      text: "hello\n",
      invalid_utf8_bytes: 0,
      eol: "lf",
      disk_base: "1:xyz",
    };
    invokeMock.mockResolvedValueOnce(folderBlob);

    holdDocument(FOLDER, "notes.md", "code");
    const loaded = await loadDocument(FOLDER, "notes.md", { folderMode: true, withDigest: true });
    expect(loaded).toEqual({ status: "loaded", blob: folderBlob });
    expect(invokeMock).toHaveBeenCalledWith("cmd_get_folder_file_blob", {
      folderPath: FOLDER,
      filePath: "notes.md",
      withDigest: true,
    });
    expect(isDocumentReadOnly(FOLDER, "notes.md")).toBe(true);

    editDocument(FOLDER, "notes.md", "changed\n", "hello\n");
    expect(getDocument(FOLDER, "notes.md")?.draft).toBeNull();

    await expect(saveDocument(FOLDER, "notes.md", "changed\n")).rejects.toThrow(/read-only/i);
    await expect(
      saveDocument(REPO, "a.ts", "changed\n", { folderMode: true }),
    ).rejects.toThrow(/read-only/i);
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });
});

describe("a browsed folder the person allowed editing in", () => {
  const FOLDER = "/plain/notes";
  const at = { folderPath: FOLDER, sourceRepoPath: null, truncated: false };

  /** Answers the folder commands from one file; a repository command is a test failure. */
  function folderHost(text = "one\n") {
    const disk = { text, base: "b1" };
    const writes: Record<string, unknown>[] = [];
    const fail: { next: unknown } = { next: null };
    invokeMock.mockImplementation((async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "cmd_get_folder_file_blob") {
        return {
          path: String(args.filePath), is_binary: false, is_image: false, mime: "text/plain", text: disk.text,
          invalid_utf8_bytes: 0, eol: "lf", disk_base: args.withDigest ? disk.base : null,
        } satisfies FileBlob;
      }
      if (cmd === "cmd_write_folder_file") {
        writes.push(args);
        if (fail.next) throw fail.next;
        disk.text = String(args.content);
        disk.base = `b${writes.length + 1}`;
        return { disk_base: disk.base };
      }
      throw new Error(`unexpected ${cmd}`);
    }) as typeof invoke);
    return { disk, writes, fail };
  }

  it("becomes editable once its text is read again with a base, and saves through the folder command", async () => {
    const host = folderHost();
    setExplorerBrowseFolder(at);
    holdDocument(FOLDER, "n.md", "code");
    await loadDocument(FOLDER, "n.md");
    expect(getDocument(FOLDER, "n.md")).toMatchObject({ readOnly: true, folder: true });

    setExplorerBrowseFolder({ ...at, writable: true });
    // The text on screen carries no base yet, so it is not editable yet either.
    const read = loadDocument(FOLDER, "n.md", { force: true });
    editDocument(FOLDER, "n.md", "early\n", "one\n");
    expect(getDocument(FOLDER, "n.md")).toMatchObject({ readOnly: true, draft: null });
    await read;
    expect(getDocument(FOLDER, "n.md")).toMatchObject({ readOnly: false, blob: { disk_base: "b1" } });

    editDocument(FOLDER, "n.md", "two\n", "one\n");
    await saveDocument(FOLDER, "n.md", "two\n");
    expect(host.writes).toEqual([{ folderPath: FOLDER, filePath: "n.md", content: "two\n", expectedBase: "b1" }]);
    expect(getDocument(FOLDER, "n.md")).toMatchObject({ draft: null, blob: { disk_base: "b2" } });
  });

  it("keeps the draft on a refusal and tries no other way to write", async () => {
    const host = folderHost();
    setExplorerBrowseFolder({ ...at, writable: true });
    holdDocument(FOLDER, "n.md", "code");
    await loadDocument(FOLDER, "n.md");
    editDocument(FOLDER, "n.md", "mine\n", "one\n");
    host.fail.next = { code: "refused", message: "This file is in a Git repository. Open that repository to edit it." };
    await expect(saveDocument(FOLDER, "n.md", "mine\n")).rejects.toMatchObject({ code: "refused" });
    expect(getDocument(FOLDER, "n.md")?.draft?.content).toBe("mine\n");

    host.disk.text = "theirs\n";
    host.disk.base = "b9";
    host.fail.next = { code: "changed_on_disk", message: "changed", path: "n.md", expected: "b1", actual: "b9" };
    await expect(saveDocument(FOLDER, "n.md", "mine\n")).rejects.toMatchObject({ code: "changed_on_disk" });
    expect(documentConflict(getDocument(FOLDER, "n.md"))).toEqual({ actual: "b9" });
    expect(invokeMock.mock.calls.map(([cmd]) => cmd)).not.toContain("cmd_write_file_content");
  });

  it("never sends a draft down the repository's path after the Explorer has left the folder", async () => {
    const host = folderHost();
    setExplorerBrowseFolder({ ...at, writable: true });
    holdDocument(FOLDER, "n.md", "code");
    await loadDocument(FOLDER, "n.md");
    editDocument(FOLDER, "n.md", "mine\n", "one\n");
    clearExplorerBrowseFolder();
    await saveDocument(FOLDER, "n.md", "mine\n");
    expect(host.writes).toHaveLength(1);
  });

  it("makes no new file there", async () => {
    folderHost();
    setExplorerBrowseFolder({ ...at, writable: true });
    holdDocument(FOLDER, "n.md", "code");
    await loadDocument(FOLDER, "n.md");
    editDocument(FOLDER, "n.md", "mine\n", "one\n");
    invokeMock.mockClear();
    await expect(saveDraftAsNewFile(FOLDER, "n.md", "new.md")).rejects.toThrow(/New files can't be made/);
    expect(invokeMock).not.toHaveBeenCalled();
  });
});

describe("refreshHeldDocuments", () => {
  it("reloads only held documents matching changed file or directory paths on worktree events", async () => {
    const files: Record<string, Disk> = {
      [`${REPO}:src/a.ts`]: { text: "a1\n", base: "a1" },
      [`${REPO}:src2/b.ts`]: { text: "b1\n", base: "b1" },
      [`${REPO}:README.md`]: { text: "r1\n", base: "r1" },
      ["/work/other:src/a.ts"]: { text: "o1\n", base: "o1" },
    };
    const host = fakeHost(files);
    holdDocument(REPO, "src/a.ts", "code");
    holdDocument(REPO, "src2/b.ts", "code");
    holdDocument(REPO, "README.md", "code");
    holdDocument("/work/other", "src/a.ts", "code");
    await Promise.all([
      loadDocument(REPO, "src/a.ts"),
      loadDocument(REPO, "src2/b.ts"),
      loadDocument(REPO, "README.md"),
      loadDocument("/work/other", "src/a.ts"),
    ]);
    host.reads.length = 0;

    files[`${REPO}:src/a.ts`] = { text: "a2\n", base: "a2" };
    files[`${REPO}:src2/b.ts`] = { text: "b2\n", base: "b2" };
    files[`${REPO}:README.md`] = { text: "r2\n", base: "r2" };
    files["/work/other:src/a.ts"] = { text: "o2\n", base: "o2" };

    // Directory prefix "src" matches "src/a.ts" without matching sibling "src2/b.ts" or "README.md".
    await refreshHeldDocuments(REPO, {
      kinds: ["worktree"],
      paths: ["src"],
      paths_truncated: false,
    });

    expect(host.reads).toEqual([`${REPO}:src/a.ts`]);
    expect(getDocument(REPO, "src/a.ts")?.blob?.text).toBe("a2\n");
    expect(getDocument(REPO, "src2/b.ts")?.blob?.text).toBe("b1\n");
    expect(getDocument(REPO, "README.md")?.blob?.text).toBe("r1\n");
    expect(getDocument("/work/other", "src/a.ts")?.blob?.text).toBe("o1\n");

    // Exact file path match reloads only that file.
    host.reads.length = 0;
    await refreshHeldDocuments(REPO, {
      kinds: ["worktree", "documents"],
      paths: ["./README.md"],
      paths_truncated: false,
    });
    expect(host.reads).toEqual([`${REPO}:README.md`]);
    expect(getDocument(REPO, "README.md")?.blob?.text).toBe("r2\n");
  });

  it("reloads every held document in the repo on null, truncated, index, ignore, or unknown changes", async () => {
    const files: Record<string, Disk> = {
      [`${REPO}:a.ts`]: { text: "a1\n", base: "a1" },
      [`${REPO}:b.ts`]: { text: "b1\n", base: "b1" },
    };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    holdDocument(REPO, "b.ts", "terminal-file:1");
    await loadDocument(REPO, "a.ts");
    await loadDocument(REPO, "b.ts");

    const broadChanges = [
      null,
      { kinds: ["worktree"] as const, paths: ["a.ts"], paths_truncated: true },
      { kinds: ["index"] as const, paths: ["a.ts"], paths_truncated: false },
      { kinds: ["ignore"] as const, paths: [".gitignore"], paths_truncated: false },
      { kinds: ["unknown"] as const, paths: ["a.ts"], paths_truncated: false },
    ];

    for (const change of broadChanges) {
      host.reads.length = 0;
      await refreshHeldDocuments(
        REPO,
        change ? { ...change, kinds: [...change.kinds], paths: [...change.paths] } : null,
      );
      expect(host.reads.sort()).toEqual([`${REPO}:a.ts`, `${REPO}:b.ts`]);
    }
  });

  it("skips unheld drafts and read-only browse folder documents", async () => {
    const FOLDER = "/Users/someone/notes";
    const files: Record<string, Disk> = {
      [`${REPO}:held.ts`]: { text: "h1\n", base: "h1" },
      [`${REPO}:unheld.ts`]: { text: "u1\n", base: "u1" },
    };
    const host = fakeHost(files);
    holdDocument(REPO, "held.ts", "code");
    const releaseUnheld = holdDocument(REPO, "unheld.ts", "code");
    await loadDocument(REPO, "held.ts");
    await loadDocument(REPO, "unheld.ts");
    editDocument(REPO, "unheld.ts", "draft\n", "u1\n");
    releaseUnheld();

    setExplorerBrowseFolder({ folderPath: FOLDER, sourceRepoPath: REPO, truncated: false });
    holdDocument(FOLDER, "note.md", "code");

    host.reads.length = 0;
    await refreshHeldDocuments(REPO, null);
    await refreshHeldDocuments(FOLDER, null);

    expect(host.reads).toEqual([`${REPO}:held.ts`]);
  });

  it("surfaces a conflict on a dirty held document after an external edit, without a false conflict after local save", async () => {
    const files: Record<string, Disk> = {
      [`${REPO}:a.ts`]: { text: "v1\n", base: "b1" },
    };
    fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");

    // Local save updates disk_base to savedBase; subsequent watcher reload must not raise a conflict.
    editDocument(REPO, "a.ts", "saved\n", "v1\n");
    await saveDocument(REPO, "a.ts", "saved\n");
    await refreshHeldDocuments(REPO, {
      kinds: ["worktree"],
      paths: ["a.ts"],
      paths_truncated: false,
    });
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
    expect(getDocument(REPO, "a.ts")?.blob?.text).toBe("saved\n");

    // External edit while dirty reloads blob.disk_base in place and surfaces conflict without losing draft.
    editDocument(REPO, "a.ts", "my draft\n", "saved\n");
    files[`${REPO}:a.ts`] = { text: "external\n", base: "ext2" };
    await refreshHeldDocuments(REPO, {
      kinds: ["worktree"],
      paths: ["a.ts"],
      paths_truncated: false,
    });
    const doc = getDocument(REPO, "a.ts");
    expect(doc?.draft?.content).toBe("my draft\n");
    expect(doc?.blob?.text).toBe("external\n");
    expect(documentConflict(doc)).toEqual({ actual: "ext2" });
  });

  it("costs a burst of changes the running read and one more", async () => {
    const files: Record<string, Disk> = { [`${REPO}:a.ts`]: { text: "v1\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    host.reads.length = 0;

    const open = host.gateReads();
    const first = refreshHeldDocuments(REPO, null);
    await vi.waitFor(() => expect(host.reads).toHaveLength(1));
    const burst = Array.from({ length: 20 }, () => refreshHeldDocuments(REPO, null));
    files[`${REPO}:a.ts`] = { text: "last\n", base: "b2" };
    open();
    await Promise.all([first, ...burst]);

    expect(host.reads).toHaveLength(2);
    expect(getDocument(REPO, "a.ts")?.blob?.text).toBe("last\n");
  });

  it("waits for a save of the file, so its own write is never a conflict", async () => {
    const files: Record<string, Disk> = { [`${REPO}:a.ts`]: { text: "v1\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine\n", "v1\n");
    host.reads.length = 0;

    const open = host.gateWrites();
    const saving = saveDocument(REPO, "a.ts", "mine\n");
    const refreshed = refreshHeldDocuments(REPO, null);
    await Promise.resolve();
    expect(host.reads).toEqual([]);
    open();
    await Promise.all([saving, refreshed]);

    expect(host.reads).toHaveLength(1);
    expect(getDocument(REPO, "a.ts")?.draft).toBeNull();
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
  });

  it("does not put back the text a save replaced while the reload was reading", async () => {
    const files: Record<string, Disk> = { [`${REPO}:a.ts`]: { text: "v1\n", base: "b1" } };
    const host = fakeHost(files);
    holdDocument(REPO, "a.ts", "code");
    await loadDocument(REPO, "a.ts");
    editDocument(REPO, "a.ts", "mine\n", "v1\n");

    const before = { path: "a.ts", is_binary: false, is_image: false, mime: "text/plain", text: "v1\n", invalid_utf8_bytes: 0, eol: "lf", disk_base: "b1" };
    let answer!: (blob: unknown) => void;
    invokeMock.mockImplementationOnce((() => new Promise((resolve) => { answer = resolve; })) as never);
    const refreshed = refreshHeldDocuments(REPO, null);
    await vi.waitFor(() => expect(answer).toBeTypeOf("function"));
    await saveDocument(REPO, "a.ts", "mine\n");
    answer(before);
    await refreshed;

    expect(host.writes).toHaveLength(1);
    const doc = getDocument(REPO, "a.ts");
    expect(doc?.blob?.text).toBe("mine\n");
    expect(doc?.loading).toBe(false);
    editDocument(REPO, "a.ts", "more\n", "mine\n");
    expect(documentConflict(getDocument(REPO, "a.ts"))).toBeNull();
  });

  it("lets a host's own read answer first, so the host still learns that it failed", async () => {
    const host = fakeHost({});
    holdDocument(REPO, "gone.ts", "terminal-file:1");
    const open = host.gateReads();
    const own = loadDocument(REPO, "gone.ts");
    const refreshed = refreshHeldDocuments(REPO, null);
    open();
    expect((await own).status).toBe("failed");
    await refreshed;
    expect(getDocument(REPO, "gone.ts")?.error).toContain("no such file");
  });
});

describe("a draft whose file can no longer be read", () => {
  async function gone(extra: Record<string, Disk> = {}) {
    const files: Record<string, Disk> = { [`${REPO}:a.txt`]: { text: "one\r\n", base: "b1" }, ...extra };
    const host = fakeHost(files);
    holdDocument(REPO, "a.txt", "test");
    await loadDocument(REPO, "a.txt");
    // As the editor hands it over: both sides already LF.
    editDocument(REPO, "a.txt", "mine\n", "one\n");
    delete files[`${REPO}:a.txt`];
    await loadDocument(REPO, "a.txt", { force: true });
    return { files, ...host };
  }

  it("keeps an editor's blob and says why, until a read succeeds", async () => {
    const { files } = await gone();
    expect(getDocument(REPO, "a.txt")).toMatchObject({ blob: { text: "one\r\n" }, draft: { content: "mine\n" } });
    expect(getDocument(REPO, "a.txt")?.error).toContain("no such file");
    // The kept blob is not an answer to a later read.
    expect(await loadDocument(REPO, "a.txt")).toMatchObject({ status: "failed" });
    files[`${REPO}:a.txt`] = { text: "back", base: "b2" };
    await loadDocument(REPO, "a.txt", { force: true });
    expect(getDocument(REPO, "a.txt")?.error).toBeNull();
    expect(documentConflict(getDocument(REPO, "a.txt"))).toEqual({ actual: "b2" });
  });

  it("still drops the blob of a file that carries no draft", async () => {
    const files: Record<string, Disk> = { [`${REPO}:a.txt`]: { text: "one", base: "b1" } };
    fakeHost(files);
    holdDocument(REPO, "a.txt", "test");
    await loadDocument(REPO, "a.txt");
    delete files[`${REPO}:a.txt`];
    await loadDocument(REPO, "a.txt", { force: true });
    expect(getDocument(REPO, "a.txt")?.blob).toBeNull();
  });

  it("is saved to its own path again, asking for a file that is not there", async () => {
    const { files, writes } = await gone();
    await saveDraftAsNewFile(REPO, "a.txt", "a.txt");
    expect(writes.at(-1)).toMatchObject({ expectedBase: "absent", content: "mine\r\n" });
    expect(files[`${REPO}:a.txt`].text).toBe("mine\r\n");
    expect(getDocument(REPO, "a.txt")).toMatchObject({ draft: null, error: null });
  });

  it("is saved under another name and then done with", async () => {
    const { files } = await gone();
    await expect(saveDraftAsNewFile(REPO, "a.txt", "./b.txt")).resolves.toBe("b.txt");
    expect(files[`${REPO}:b.txt`].text).toBe("mine\r\n");
    expect(getDocument(REPO, "a.txt")?.draft).toBeNull();
  });

  it("replaces nothing that exists, and keeps the draft", async () => {
    const { files } = await gone({ [`${REPO}:b.txt`]: { text: "theirs", base: "b9" } });
    await expect(saveDraftAsNewFile(REPO, "a.txt", "b.txt")).rejects.toThrow("already exists");
    files[`${REPO}:a.txt`] = { text: "returned", base: "b3" };
    await expect(saveDraftAsNewFile(REPO, "a.txt", "a.txt")).rejects.toThrow("already exists");
    expect(files[`${REPO}:b.txt`].text).toBe("theirs");
    expect(files[`${REPO}:a.txt`].text).toBe("returned");
    expect(getDocument(REPO, "a.txt")?.draft?.content).toBe("mine\n");
  });

  it("keeps the draft when it is undone to the original, until the file can be read", async () => {
    const { files } = await gone();
    editDocument(REPO, "a.txt", "one\n", "one\n");
    expect(getDocument(REPO, "a.txt")).toMatchObject({ blob: { text: "one\r\n" }, draft: { content: "one\n" } });
    editDocument(REPO, "a.txt", "mine\n", "one\n");
    expect(getDocument(REPO, "a.txt")?.draft?.content).toBe("mine\n");
    editDocument(REPO, "a.txt", "one\n", "one\n");
    files[`${REPO}:a.txt`] = { text: "back", base: "b2" };
    await loadDocument(REPO, "a.txt", { force: true });
    expect(getDocument(REPO, "a.txt")).toMatchObject({ draft: null, blob: { text: "back" } });
  });

  it("is not written over another file's own unsaved text", async () => {
    const { files, writes } = await gone({ [`${REPO}:b.txt`]: { text: "theirs", base: "b9" } });
    holdDocument(REPO, "b.txt", "test");
    await loadDocument(REPO, "b.txt");
    editDocument(REPO, "b.txt", "b's own", "theirs");
    delete files[`${REPO}:b.txt`];
    await expect(saveDraftAsNewFile(REPO, "a.txt", "b.txt")).rejects.toThrow("has unsaved text of its own");
    expect(writes).toHaveLength(0);
    expect(getDocument(REPO, "a.txt")?.draft?.content).toBe("mine\n");
  });

  it("refuses a path that is not inside the checkout", async () => {
    const { writes } = await gone();
    for (const as of ["/tmp/x", "~/x", "C:\\x", "\\\\server\\x"]) {
      await expect(saveDraftAsNewFile(REPO, "a.txt", as)).rejects.toThrow("inside this checkout");
    }
    expect(writes).toHaveLength(0);
  });

  it("is clean again when text typed during a same-name save returns to what was written", async () => {
    const { gateWrites } = await gone();
    const release = gateWrites();
    const saving = saveDraftAsNewFile(REPO, "a.txt", "a.txt");
    await flush();
    editDocument(REPO, "a.txt", "mine more\n", "one\n");
    release();
    await saving;
    expect(getDocument(REPO, "a.txt")?.draft).toMatchObject({ content: "mine more\n", sourceContent: "mine\n" });
    editDocument(REPO, "a.txt", "mine\n", "one\n");
    expect(getDocument(REPO, "a.txt")?.draft).toBeNull();
  });

  it("writes a file that turned mixed as the editor hands it over", async () => {
    const files: Record<string, Disk> = { [`${REPO}:a.txt`]: { text: "one\r\ntwo\n", base: "b1" } };
    const { writes } = fakeHost(files, "mixed");
    holdDocument(REPO, "a.txt", "test");
    await loadDocument(REPO, "a.txt");
    editDocument(REPO, "a.txt", "mine\nmore\n", "one\ntwo\n");
    delete files[`${REPO}:a.txt`];
    await loadDocument(REPO, "a.txt", { force: true });
    await saveDraftAsNewFile(REPO, "a.txt", "b.txt");
    expect(writes.at(-1)).toMatchObject({ content: "mine\nmore\n" });
  });

  it("knows another file's draft under a different case where the disk does not tell them apart", async () => {
    vi.stubGlobal("navigator", { platform: "MacIntel", userAgent: "Mac" });
    try {
      const { files, writes } = await gone({ [`${REPO}:b.txt`]: { text: "theirs", base: "b9" } });
      holdDocument(REPO, "b.txt", "test");
      await loadDocument(REPO, "b.txt");
      editDocument(REPO, "b.txt", "b's own", "theirs");
      delete files[`${REPO}:b.txt`];
      await expect(saveDraftAsNewFile(REPO, "a.txt", "B.txt")).rejects.toThrow("has unsaved text of its own");
      expect(writes).toHaveLength(0);
      // Its own name in another case is not another file's.
      await expect(saveDraftAsNewFile(REPO, "a.txt", "A.txt")).resolves.toBe("A.txt");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
