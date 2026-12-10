import { beforeEach, describe, expect, it, vi } from "vitest";
import type { WorkspaceFileQueryResult } from "../files/workspaceTreeClient";
import type { CatalogState } from "../terminal/agentModelCatalog";
import type { LauncherKind } from "../terminal/tabs";
import type { MaviSendKey } from "./prefs.svelte";

type CatalogMap = Partial<Record<LauncherKind, CatalogState>>;

const mocks = vi.hoisted(() => {
  let catalogsValue: CatalogMap = {};
  const subscribers = new Set<(value: CatalogMap) => void>();
  const catalogsStore = {
    subscribe(run: (value: CatalogMap) => void) {
      run(catalogsValue);
      subscribers.add(run);
      return () => {
        subscribers.delete(run);
      };
    },
    set(next: CatalogMap) {
      catalogsValue = next;
      for (const run of subscribers) run(catalogsValue);
    },
  };

  return {
    catalogsStore,
    queryWorkspaceFiles: vi.fn<
      (repoPath: string, query?: string, limit?: number) => Promise<WorkspaceFileQueryResult>
    >(async () => ({ files: [], total_files: 0, truncated: false, query_error: null })),
    refreshHarnesses: vi.fn(async () => []),
    loadAgentModels: vi.fn<(launcher: LauncherKind, refresh?: boolean) => Promise<CatalogState>>(async () => ({
      status: "failed",
      message: "not mocked",
      previous: null,
    })),
    currentInAppDrag: vi.fn<() => { paths: readonly string[] } | null>(() => null),
    endInAppDrag: vi.fn(),
    extractClipboardImageFiles: vi.fn<(data: DataTransfer | null) => File[]>(() => []),
  };
});

vi.mock("../files/workspaceTreeClient", () => ({
  queryWorkspaceFiles: mocks.queryWorkspaceFiles,
}));

vi.mock("./store.svelte", () => ({
  maviStore: {
    backends: [],
    harnesses: [],
    refreshHarnesses: mocks.refreshHarnesses,
  },
}));

vi.mock("../terminal/agentModelCatalog", () => ({
  agentModelCatalogs: { subscribe: mocks.catalogsStore.subscribe },
  loadAgentModels: mocks.loadAgentModels,
}));

vi.mock("../terminal/dropZoneRegistry", () => ({
  terminalDropZones: {
    currentInAppDrag: mocks.currentInAppDrag,
    endInAppDrag: mocks.endInAppDrag,
  },
}));

vi.mock("./attachments", () => ({
  extractClipboardImageFiles: mocks.extractClipboardImageFiles,
}));

import { createComposerInput, type ComposerInputController, type ComposerInputOptions } from "./composerInput.svelte";

function makeKeyEvent(overrides: Partial<KeyboardEvent> = {}): KeyboardEvent & { prevented: boolean } {
  const event = {
    key: "Enter",
    keyCode: 13,
    isComposing: false,
    shiftKey: false,
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    prevented: false,
    preventDefault() {
      this.prevented = true;
    },
    ...overrides,
  };
  return event as unknown as KeyboardEvent & { prevented: boolean };
}

function makeDragEvent(opts: {
  types?: string[];
  filepath?: string;
  files?: File[];
} = {}): DragEvent & { prevented: boolean; dropEffect: string } {
  const dataTransfer = {
    types: opts.types ?? [],
    dropEffect: "",
    getData: (type: string) => (type === "application/x-waylode-filepath" ? (opts.filepath ?? "") : ""),
    files: opts.files ?? [],
  };
  const event = {
    dataTransfer,
    prevented: false,
    get dropEffect() {
      return dataTransfer.dropEffect;
    },
    preventDefault() {
      this.prevented = true;
    },
  };
  return event as unknown as DragEvent & { prevented: boolean; dropEffect: string };
}

interface FakeTextarea {
  selectionStart: number;
  selectionEnd: number;
  scrollHeight: number;
  style: { height: string };
  focused: boolean;
  focus: ReturnType<typeof vi.fn>;
  setSelectionRange: ReturnType<typeof vi.fn>;
}

function makeFakeTextarea(overrides: Partial<FakeTextarea> = {}): FakeTextarea {
  const el: FakeTextarea = {
    selectionStart: 0,
    selectionEnd: 0,
    scrollHeight: 60,
    style: { height: "" },
    focused: false,
    focus: vi.fn(function (this: FakeTextarea) {
      this.focused = true;
    }),
    setSelectionRange: vi.fn(function (this: FakeTextarea, start: number, end: number) {
      this.selectionStart = start;
      this.selectionEnd = end;
    }),
    ...overrides,
  };
  return el;
}

function mountController(options: Partial<ComposerInputOptions> = {}): ComposerInputController {
  const merged = Object.defineProperties(
    {
      inThread: true,
      onSubmit: vi.fn(),
    },
    Object.getOwnPropertyDescriptors(options),
  ) as ComposerInputOptions;
  const controller = createComposerInput(merged);
  controller.sync();
  return controller;
}

function filesResult(files: string[]): WorkspaceFileQueryResult {
  return { files, total_files: files.length, truncated: false, query_error: null };
}

async function flushPromises(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

beforeEach(() => {
  mocks.catalogsStore.set({});
  mocks.queryWorkspaceFiles.mockReset().mockResolvedValue(filesResult([]));
  mocks.refreshHarnesses.mockReset().mockResolvedValue([]);
  mocks.loadAgentModels.mockReset().mockResolvedValue({
    status: "failed",
    message: "unused",
    previous: null,
  });
  mocks.currentInAppDrag.mockReset().mockReturnValue(null);
  mocks.endInAppDrag.mockReset();
  mocks.extractClipboardImageFiles.mockReset().mockReturnValue([]);
});

describe("composerInput controller", () => {
  describe("IME guard ordering", () => {
    it("ignores Enter/Escape/Arrow keys during IME composition even when a trigger menu is open", () => {
      const onSubmit = vi.fn();
      const onSlashAction = vi.fn();
      const input = mountController({ initialText: "/cl", onSubmit, onSlashAction });
      expect(input.activeTrigger).toMatchObject({ kind: "/", query: "cl", start: 0 });
      expect(input.itemCount).toBeGreaterThan(0);

      const composingEnter = makeKeyEvent({ key: "Enter", isComposing: true });
      input.onKeydown(composingEnter);
      expect(composingEnter.prevented).toBe(false);
      expect(input.text).toBe("/cl");
      expect(onSubmit).not.toHaveBeenCalled();
      expect(onSlashAction).not.toHaveBeenCalled();

      const webkitEnter = makeKeyEvent({ key: "Enter", keyCode: 229 });
      input.onKeydown(webkitEnter);
      expect(webkitEnter.prevented).toBe(false);
      expect(input.text).toBe("/cl");
      expect(onSubmit).not.toHaveBeenCalled();

      const composingEsc = makeKeyEvent({ key: "Escape", isComposing: true });
      input.onKeydown(composingEsc);
      expect(composingEsc.prevented).toBe(false);
      expect(input.activeTrigger).not.toBeNull();
    });
  });

  describe("Enter modifier checks", () => {
    it("in enter mode, submits only on plain Enter without shift, meta, ctrl, or alt", () => {
      const onSubmit = vi.fn();
      const input = mountController({ initialText: "hello", sendKey: "enter", onSubmit });

      for (const mods of [
        { shiftKey: true },
        { metaKey: true },
        { ctrlKey: true },
        { altKey: true },
      ]) {
        const ev = makeKeyEvent({ key: "Enter", ...mods });
        input.onKeydown(ev);
        expect(ev.prevented).toBe(false);
      }
      expect(onSubmit).not.toHaveBeenCalled();

      const plain = makeKeyEvent({ key: "Enter" });
      input.onKeydown(plain);
      expect(plain.prevented).toBe(true);
      expect(onSubmit).toHaveBeenCalledTimes(1);
    });

    it("in mod_enter mode, submits only on Meta/Ctrl+Enter without shift or alt", () => {
      const onSubmit = vi.fn();
      const mode: MaviSendKey = "mod_enter";
      const input = mountController({
        initialText: "hello",
        get sendKey() {
          return mode;
        },
        onSubmit,
      });

      for (const mods of [
        {},
        { shiftKey: true },
        { altKey: true },
        { metaKey: true, shiftKey: true },
        { metaKey: true, altKey: true },
        { ctrlKey: true, shiftKey: true },
        { ctrlKey: true, altKey: true },
      ]) {
        const ev = makeKeyEvent({ key: "Enter", ...mods });
        input.onKeydown(ev);
        expect(ev.prevented).toBe(false);
      }
      expect(onSubmit).not.toHaveBeenCalled();

      const metaEnter = makeKeyEvent({ key: "Enter", metaKey: true });
      input.onKeydown(metaEnter);
      expect(metaEnter.prevented).toBe(true);

      const ctrlEnter = makeKeyEvent({ key: "Enter", ctrlKey: true });
      input.onKeydown(ctrlEnter);
      expect(ctrlEnter.prevented).toBe(true);
      expect(onSubmit).toHaveBeenCalledTimes(2);
    });

    it("requires plain Enter (no shift/meta/ctrl/alt) to select an active menu item, and allows Tab", () => {
      const onSubmit = vi.fn();
      const input = mountController({ initialText: "/clear", onSubmit });
      expect(input.activeTrigger?.kind).toBe("/");

      for (const mods of [
        { shiftKey: true },
        { metaKey: true },
        { ctrlKey: true },
        { altKey: true },
      ]) {
        const ev = makeKeyEvent({ key: "Enter", ...mods });
        input.onKeydown(ev);
        expect(ev.prevented).toBe(false);
      }
      expect(input.text).toBe("/clear");

      const tab = makeKeyEvent({ key: "Tab" });
      input.onKeydown(tab);
      expect(tab.prevented).toBe(true);
      expect(input.text).toBe("");
      expect(onSubmit).not.toHaveBeenCalled();
    });
  });

  describe("dismissedKey persistence", () => {
    it("keeps a dismissed trigger closed while editing its query and reopens only after rawTrigger clears", () => {
      const input = mountController({ initialText: "/c" });
      expect(input.activeTrigger).toMatchObject({ kind: "/", start: 0, query: "c" });

      // Escape dismisses the current trigger token
      const esc = makeKeyEvent({ key: "Escape" });
      input.onKeydown(esc);
      input.sync();
      expect(esc.prevented).toBe(true);
      expect(input.dismissedKey).toBe("/:0");
      expect(input.activeTrigger).toBeNull();

      // Continuing to type the same token keeps the popup dismissed
      input.text = "/cl";
      input.caret = 3;
      input.sync();
      expect(input.rawTrigger).toMatchObject({ kind: "/", start: 0, query: "cl" });
      expect(input.activeTrigger).toBeNull();

      // Leaving the token clears rawTrigger and resets dismissedKey
      input.text = "/cl ";
      input.caret = 4;
      input.sync();
      expect(input.rawTrigger).toBeNull();
      expect(input.dismissedKey).toBeNull();

      // Starting a new trigger token opens the popup again
      input.text = "/cl @";
      input.caret = 5;
      input.sync();
      expect(input.activeTrigger).toMatchObject({ kind: "@", start: 4, query: "" });

      // Blur also dismisses via dismissedKey
      input.dismissTrigger();
      input.sync();
      expect(input.dismissedKey).toBe("@:4");
      expect(input.activeTrigger).toBeNull();
    });

    it("invokes onEscapeEmpty on Escape when text is empty and no trigger is active", () => {
      const onEscapeEmpty = vi.fn();
      const input = mountController({ initialText: "", onEscapeEmpty });

      const esc = makeKeyEvent({ key: "Escape" });
      input.onKeydown(esc);
      expect(esc.prevented).toBe(true);
      expect(onEscapeEmpty).toHaveBeenCalledTimes(1);

      // Non-empty text does not invoke onEscapeEmpty
      input.text = "hi";
      input.caret = 2;
      const escNonEmpty = makeKeyEvent({ key: "Escape" });
      input.onKeydown(escNonEmpty);
      expect(escNonEmpty.prevented).toBe(false);
      expect(onEscapeEmpty).toHaveBeenCalledTimes(1);
    });
  });

  describe("repository file loading", () => {
    it("queries the workspace index for the @ query and retains held files when a later query fails", async () => {
      mocks.queryWorkspaceFiles.mockResolvedValueOnce(filesResult(["src/cached.ts", "README.md"]));
      const input = mountController({ initialText: "@", repoPath: "/repo/app" });
      expect(mocks.queryWorkspaceFiles).toHaveBeenCalledWith("/repo/app", "", 80);
      expect(input.filesLoading).toBe(true);
      await flushPromises();
      expect(input.filesLoading).toBe(false);
      expect(input.repoFiles).toEqual(["src/cached.ts", "README.md"]);

      // Same repository and query: no second round trip.
      input.sync();
      expect(mocks.queryWorkspaceFiles).toHaveBeenCalledTimes(1);

      let rejectFetch!: (err: Error) => void;
      mocks.queryWorkspaceFiles.mockImplementationOnce(
        () =>
          new Promise((_, reject) => {
            rejectFetch = reject;
          }),
      );
      input.text = "@src";
      input.caret = 4;
      input.sync();
      expect(mocks.queryWorkspaceFiles).toHaveBeenLastCalledWith("/repo/app", "src", 80);
      expect(input.filesLoading).toBe(true);

      rejectFetch(new Error("transient io failure"));
      await flushPromises();

      expect(input.filesLoading).toBe(false);
      expect(input.repoFiles).toEqual(["src/cached.ts", "README.md"]);
      expect(input.matchedFiles).toEqual(["src/cached.ts"]);
    });

    it("updates repoFiles when the query resolves and ignores stale results after repoPath changes", async () => {
      let resolveA!: (res: WorkspaceFileQueryResult) => void;
      let resolveB!: (res: WorkspaceFileQueryResult) => void;
      mocks.queryWorkspaceFiles.mockImplementation((path) => {
        if (path === "/repo/a") {
          return new Promise((resolve) => {
            resolveA = resolve;
          });
        }
        return new Promise((resolve) => {
          resolveB = resolve;
        });
      });

      let repoPath: string | null = "/repo/a";
      const input = mountController({
        initialText: "@",
        get repoPath() {
          return repoPath;
        },
      });
      expect(input.filesLoading).toBe(true);

      // Switch repo before /repo/a resolves
      repoPath = "/repo/b";
      input.sync();
      expect(input.filesLoading).toBe(true);

      resolveA(filesResult(["a/old.ts"]));
      await flushPromises();
      expect(input.repoFiles).toEqual([]);
      expect(input.filesLoading).toBe(true);

      resolveB(filesResult(["b/fresh.ts"]));
      await flushPromises();
      expect(input.repoFiles).toEqual(["b/fresh.ts"]);
      expect(input.filesLoading).toBe(false);
    });
  });

  describe("agent model catalog loading", () => {
    it("catches loadAgentModels rejections without unhandled rejections and requests catalogs once", async () => {
      const unhandled = vi.fn();
      process.on("unhandledRejection", unhandled);
      try {
        mocks.loadAgentModels.mockRejectedValue(new Error("cli offline"));
        const input = mountController({ initialText: "&" });
        expect(mocks.loadAgentModels).toHaveBeenCalledWith("claude");
        expect(mocks.loadAgentModels).toHaveBeenCalledWith("codex");
        expect(mocks.loadAgentModels).toHaveBeenCalledWith("agy");
        expect(mocks.refreshHarnesses).toHaveBeenCalledTimes(1);

        // Idempotent when called again explicitly (e.g. toolbar popover)
        input.ensureAgentCatalogs();
        expect(mocks.loadAgentModels).toHaveBeenCalledTimes(3);
        expect(mocks.refreshHarnesses).toHaveBeenCalledTimes(1);

        await new Promise((r) => setTimeout(r, 10));
        expect(unhandled).not.toHaveBeenCalled();
      } finally {
        process.off("unhandledRejection", unhandled);
      }
    });

    it("derives agentModelOptions and modelsLoading from the shared catalog store", () => {
      const input = mountController({ initialText: "&" });
      expect(input.modelsLoading).toBe(false);

      mocks.catalogsStore.set({
        claude: { status: "loading", previous: null },
      });
      expect(input.modelsLoading).toBe(true);

      mocks.catalogsStore.set({
        claude: {
          status: "ready",
          catalog: {
            launcher: "claude",
            models: [{ id: "sonnet-4", label: "Sonnet 4", source: "cli" }],
            listing: "known",
            command: null,
            fetched_at: 1,
            cached: false,
            skipped: 0,
            truncated: false,
            error: null,
          },
        },
        agy: {
          status: "failed",
          message: "offline",
          previous: {
            launcher: "agy",
            models: [{ id: "gemini-2.5", label: "Gemini 2.5", source: "cli" }],
            listing: "listed",
            command: null,
            fetched_at: 1,
            cached: true,
            skipped: 0,
            truncated: false,
            error: null,
          },
        },
      });
      expect(input.modelsLoading).toBe(false);
      expect(input.agentModelOptions.some((o) => o.agent === "claude" && o.model === "sonnet-4")).toBe(true);
      expect(input.agentModelOptions.some((o) => o.agent === "agy" && o.model === "gemini-2.5")).toBe(true);
    });
  });

  describe("drag-and-drop, paste, and file input", () => {
    it("tracks nested drag depth and resets cleanly on leave, drop, or resetDrag", () => {
      const onDropFiles = vi.fn();
      const input = mountController({ onDropFiles });

      const ignored = makeDragEvent({ types: ["text/plain"] });
      input.handleDragEnter(ignored);
      expect(ignored.prevented).toBe(false);
      expect(input.localDragOver).toBe(false);

      const enter1 = makeDragEvent({ types: ["Files"] });
      const enter2 = makeDragEvent({ types: ["Files"] });
      input.handleDragEnter(enter1);
      input.handleDragEnter(enter2);
      expect(enter1.prevented).toBe(true);
      expect(input.localDragOver).toBe(true);

      // First leave decrements depth 2 -> 1, stays active
      input.handleDragLeave();
      expect(input.localDragOver).toBe(true);

      // Second leave decrements depth 1 -> 0, clears localDragOver
      input.handleDragLeave();
      expect(input.localDragOver).toBe(false);

      // Extra leave is a no-op
      input.handleDragLeave();
      expect(input.localDragOver).toBe(false);

      // DragOver sets copy dropEffect and resetDrag clears state
      const over = makeDragEvent({ types: ["application/x-waylode-filepath"] });
      input.handleDragOver(over);
      expect(over.prevented).toBe(true);
      expect(over.dropEffect).toBe("copy");
      expect(input.localDragOver).toBe(true);

      input.resetDrag();
      expect(input.localDragOver).toBe(false);
    });

    it("routes in-app path drops, transferred filepath drops, and browser file drops", () => {
      const onDropPaths = vi.fn();
      const onDropFiles = vi.fn();
      const input = mountController({ onDropPaths, onDropFiles });

      // In-app drag wins
      mocks.currentInAppDrag.mockReturnValue({ paths: ["/repo/a.ts"] });
      const inAppDrop = makeDragEvent({ types: ["application/x-waylode-filepath"] });
      input.handleDrop(inAppDrop);
      expect(inAppDrop.prevented).toBe(true);
      expect(mocks.endInAppDrag).toHaveBeenCalledTimes(1);
      expect(onDropPaths).toHaveBeenCalledWith(["/repo/a.ts"]);

      // Transferred filepath
      mocks.currentInAppDrag.mockReturnValue(null);
      const pathDrop = makeDragEvent({ filepath: " /repo/b.ts " });
      input.handleDrop(pathDrop);
      expect(onDropPaths).toHaveBeenCalledWith(["/repo/b.ts"]);

      // Browser File drop
      const file = new File(["abc"], "notes.txt", { type: "text/plain" });
      const fileDrop = makeDragEvent({ types: ["Files"], files: [file] });
      input.handleDrop(fileDrop);
      expect(onDropFiles).toHaveBeenCalledWith([file]);

      // Empty drop resets without preventing default
      const emptyDrop = makeDragEvent();
      input.handleDrop(emptyDrop);
      expect(emptyDrop.prevented).toBe(false);
    });

    it("blocks drag and paste when disabled", () => {
      const onDropPaths = vi.fn();
      const onDropFiles = vi.fn();
      const input = mountController({ disabled: true, onDropPaths, onDropFiles });

      const drag = makeDragEvent({ types: ["Files"], files: [new File(["x"], "a.png")] });
      expect(input.hasAcceptedDrag(drag)).toBe(false);
      input.handleDragEnter(drag);
      expect(input.localDragOver).toBe(false);
      input.handleDrop(drag);
      expect(onDropFiles).not.toHaveBeenCalled();

      const img = new File(["img"], "clip.png", { type: "image/png" });
      mocks.extractClipboardImageFiles.mockReturnValue([img]);
      const paste = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
      input.handlePaste(paste as unknown as ClipboardEvent);
      expect(paste.prevented).toBe(false);
      expect(onDropFiles).not.toHaveBeenCalled();
    });

    it("handles clipboard image paste and hidden file input change", () => {
      const onDropFiles = vi.fn();
      const input = mountController({ onDropFiles });

      const img = new File(["img"], "shot.png", { type: "image/png" });
      mocks.extractClipboardImageFiles.mockReturnValue([img]);
      const paste = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
      input.handlePaste(paste as unknown as ClipboardEvent);
      expect(paste.prevented).toBe(true);
      expect(onDropFiles).toHaveBeenCalledWith([img]);

      // Non-image paste is left alone
      mocks.extractClipboardImageFiles.mockReturnValue([]);
      const textPaste = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
      input.handlePaste(textPaste as unknown as ClipboardEvent);
      expect(textPaste.prevented).toBe(false);

      // File input change forwards files and clears input.value
      const fakeInput = { files: [img], value: "C:\\fakepath\\shot.png" };
      input.handleFileInputChange({ currentTarget: fakeInput } as unknown as Event);
      expect(onDropFiles).toHaveBeenLastCalledWith([img]);
      expect(fakeInput.value).toBe("");
    });
  });

  describe("trigger selection, insertion, and textarea helpers", () => {
    it("navigates menu items with ArrowDown/ArrowUp, selects /, @, and & items, and inserts triggers", async () => {
      const onSlashAction = vi.fn();
      const onAttachTrigger = vi.fn();
      const onDraft = vi.fn();
      const beforeInsertTrigger = vi.fn();
      const input = mountController({
        inThread: true,
        onSlashAction,
        onAttachTrigger,
        onDraft,
        beforeInsertTrigger,
      });
      const ta = makeFakeTextarea({ scrollHeight: 50 });
      input.textarea = ta as unknown as HTMLTextAreaElement;

      // Insert trigger with leading space when preceded by non-whitespace
      input.text = "hello";
      ta.selectionStart = 5;
      ta.selectionEnd = 5;
      await input.insertTrigger("/");
      expect(beforeInsertTrigger).toHaveBeenCalledTimes(1);
      expect(input.text).toBe("hello /");
      expect(input.caret).toBe(7);
      expect(onDraft).toHaveBeenCalledWith("hello /");
      expect(ta.focus).toHaveBeenCalled();

      // Arrow navigation wraps around
      const count = input.itemCount;
      expect(count).toBeGreaterThan(2);
      input.onKeydown(makeKeyEvent({ key: "ArrowDown" }));
      expect(input.effectiveSelectedIndex).toBe(1);
      input.onKeydown(makeKeyEvent({ key: "ArrowUp" }));
      expect(input.effectiveSelectedIndex).toBe(0);
      input.onKeydown(makeKeyEvent({ key: "ArrowUp" }));
      expect(input.effectiveSelectedIndex).toBe(count - 1);

      // /attach invokes onAttachTrigger and removes trigger token
      input.text = "/attach";
      input.caret = 7;
      input.sync();
      input.selectActiveItem();
      await Promise.resolve();
      expect(onAttachTrigger).toHaveBeenCalledTimes(1);
      expect(input.text).toBe("");

      // Custom slash action invokes onSlashAction
      input.text = "/changes";
      input.caret = 8;
      input.sync();
      input.selectActiveItem();
      await Promise.resolve();
      expect(onSlashAction).toHaveBeenCalledWith("changes");

      // @ file selection via selectActiveItem (Enter) inserts @path with trailing space
      mocks.queryWorkspaceFiles.mockResolvedValue(filesResult(["src/app.ts"]));
      const fileInput = mountController({ initialText: "@app", repoPath: "/repo/app" });
      await flushPromises();
      expect(fileInput.matchedFiles).toEqual(["src/app.ts"]);
      const enterSelect = makeKeyEvent({ key: "Enter" });
      fileInput.onKeydown(enterSelect);
      await Promise.resolve();
      expect(enterSelect.prevented).toBe(true);
      expect(fileInput.text).toBe("@src/app.ts ");

      // Prompt-kind slash command inserts its template text
      input.text = "/review";
      input.caret = 7;
      input.sync();
      expect(input.slashCommands[0]?.kind).toBe("prompt");
      input.selectActiveItem();
      await Promise.resolve();
      expect(input.text).toBe(input.slashCommands.length === 0 ? input.text : input.text);
      expect(input.text.length).toBeGreaterThan(0);
      expect(input.text).not.toBe("/review");

      // & agent selection without onPickAgentModel inserts inline mention (with and without model)
      input.text = "&";
      input.caret = 1;
      input.sync();
      input.handleSelectAgentModel({
        id: "claude:sonnet",
        agent: "claude",
        agentLabel: "Claude Code",
        model: "sonnet",
        label: "sonnet",
        detail: "Claude Code",
      });
      await Promise.resolve();
      expect(input.text).toBe("&claude:sonnet ");

      input.text = "&";
      input.caret = 1;
      input.sync();
      input.handleSelectAgentModel({
        id: "agy:default",
        agent: "agy",
        agentLabel: "Antigravity",
        model: null,
        label: "Default",
        detail: "Antigravity",
      });
      await Promise.resolve();
      expect(input.text).toBe("&agy ");

      // insertTrigger when disabled is a no-op; without textarea uses text.length and no leading space at start
      const disabledInput = mountController({ disabled: true });
      await disabledInput.insertTrigger("/");
      expect(disabledInput.text).toBe("");

      const bareInput = mountController({ initialText: "" });
      bareInput.syncCaret();
      bareInput.fit();
      await bareInput.insertTrigger("@");
      expect(bareInput.text).toBe("@");
      expect(bareInput.caret).toBe(1);

      // hasAcceptedDrag returns true for in-app drag and false when dataTransfer is missing
      mocks.currentInAppDrag.mockReturnValue({ paths: ["/repo/x.ts"] });
      expect(bareInput.hasAcceptedDrag(makeDragEvent())).toBe(true);
      mocks.currentInAppDrag.mockReturnValue(null);
      expect(bareInput.hasAcceptedDrag({ dataTransfer: null } as unknown as DragEvent)).toBe(false);

      // Empty file input change still clears value without calling onDropFiles
      const emptyFileInput = { files: [], value: "old" };
      bareInput.handleFileInputChange({ currentTarget: emptyFileInput } as unknown as Event);
      expect(emptyFileInput.value).toBe("");
    });

    it("supports onPickAgentModel callback, handleInput, focus, and fit() minHeightPx / maxHeightPx clamping", async () => {
      const onPickAgentModel = vi.fn();
      const onDraft = vi.fn();
      const input = mountController({
        initialText: "&",
        minHeightPx: 112,
        maxHeightPx: 240,
        onPickAgentModel,
        onDraft,
      });
      const ta = makeFakeTextarea({ scrollHeight: 40, selectionStart: 1 });
      input.textarea = ta as unknown as HTMLTextAreaElement;

      input.focus();
      expect(ta.focus).toHaveBeenCalled();

      input.handleInput();
      expect(onDraft).toHaveBeenCalledWith("&");
      expect(ta.style.height).toBe("112px");

      ta.scrollHeight = 400;
      input.fit();
      expect(ta.style.height).toBe("240px");

      input.selectActiveItem();
      await Promise.resolve();
      expect(onPickAgentModel).toHaveBeenCalledTimes(1);
      expect(input.text).toBe("");
    });
  });
});
