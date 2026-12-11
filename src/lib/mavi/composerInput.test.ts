import { beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import type { CatalogState } from "../terminal/agentModelCatalog";
import type { LauncherKind } from "../terminal/tabs";
import type { AgentModelOption, SlashCommandItem } from "./composerTriggers";

const mocks = vi.hoisted(() => ({
  listRepoFiles: vi.fn<(repoPath: string) => Promise<readonly string[]>>(),
  peekRepoListing: vi.fn<(repoPath: string) => readonly string[] | null>(),
  loadAgentModels: vi.fn<(launcher: LauncherKind, refresh?: boolean) => Promise<CatalogState>>(),
  currentInAppDrag: vi.fn<() => { paths: readonly string[] } | null>(),
  endInAppDrag: vi.fn<() => void>(),
  extractClipboardImageFiles: vi.fn<(data: DataTransfer | null) => File[]>(),
  catalogsStore: null as null | ReturnType<typeof writable<Partial<Record<LauncherKind, CatalogState>>>>,
}));

vi.mock("../files/repoListing", () => ({
  listRepoFiles: (repoPath: string) => mocks.listRepoFiles(repoPath),
  peekRepoListing: (repoPath: string) => mocks.peekRepoListing(repoPath),
}));

vi.mock("../terminal/agentModelCatalog", async () => {
  const { writable: makeWritable } = await import("svelte/store");
  const store = makeWritable<Partial<Record<LauncherKind, CatalogState>>>({});
  mocks.catalogsStore = store;
  return {
    agentModelCatalogs: { subscribe: store.subscribe },
    loadAgentModels: (...args: [LauncherKind, boolean?]) => mocks.loadAgentModels(...args),
  };
});

vi.mock("../terminal/dropZoneRegistry", () => ({
  terminalDropZones: {
    currentInAppDrag: () => mocks.currentInAppDrag(),
    endInAppDrag: () => mocks.endInAppDrag(),
  },
}));

vi.mock("./attachments", () => ({
  extractClipboardImageFiles: (data: DataTransfer | null) => mocks.extractClipboardImageFiles(data),
}));

import { createComposerDropzone, createComposerInput } from "./composerInput.svelte";

interface FakeField {
  selectionStart: number | null;
  selectionEnd: number | null;
  scrollHeight: number;
  style: { height: string };
  focus: ReturnType<typeof vi.fn>;
  setSelectionRange: ReturnType<typeof vi.fn>;
}

function makeField(overrides: Partial<FakeField> = {}): FakeField {
  return {
    selectionStart: 0,
    selectionEnd: 0,
    scrollHeight: 80,
    style: { height: "" },
    focus: vi.fn(),
    setSelectionRange: vi.fn(),
    ...overrides,
  };
}

function makeKeyEvent(
  key: string,
  overrides: Partial<{
    isComposing: boolean;
    keyCode: number;
    shiftKey: boolean;
    metaKey: boolean;
    ctrlKey: boolean;
    altKey: boolean;
  }> = {},
): KeyboardEvent & { prevented: boolean } {
  const evt = {
    key,
    isComposing: false,
    keyCode: 0,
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
  return evt as unknown as KeyboardEvent & { prevented: boolean };
}

function makeDragEvent(overrides: {
  types?: string[];
  filePath?: string;
  files?: File[];
} = {}): DragEvent & { prevented: boolean; dropEffect: string } {
  const dataTransfer = {
    types: overrides.types ?? [],
    dropEffect: "",
    files: (overrides.files ?? []) as unknown as FileList,
    getData: (type: string) => (type === "application/x-waylode-filepath" ? (overrides.filePath ?? "") : ""),
  };
  const evt = {
    dataTransfer,
    prevented: false,
    get dropEffect() {
      return dataTransfer.dropEffect;
    },
    preventDefault() {
      this.prevented = true;
    },
  };
  return evt as unknown as DragEvent & { prevented: boolean; dropEffect: string };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("createComposerInput", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.peekRepoListing.mockReturnValue(null);
    mocks.listRepoFiles.mockResolvedValue([]);
    mocks.loadAgentModels.mockResolvedValue({ status: "failed", message: "none", previous: null });
    mocks.currentInAppDrag.mockReturnValue(null);
    mocks.extractClipboardImageFiles.mockReturnValue([]);
    mocks.catalogsStore?.set({});
  });

  function setup(overrides: {
    text?: string;
    repoPath?: string | null;
    sendKey?: "enter" | "mod_enter";
    inThread?: boolean;
    working?: boolean;
    disabled?: boolean;
    touchedFiles?: readonly string[];
    hasAttachments?: boolean;
    initialCaret?: number;
    minHeight?: number;
    maxHeight?: number;
    field?: FakeField | undefined;
  } = {}) {
    const state = {
      text: overrides.text ?? "",
      repoPath: overrides.repoPath ?? null,
      sendKey: overrides.sendKey ?? ("enter" as "enter" | "mod_enter"),
      working: overrides.working ?? false,
      disabled: overrides.disabled ?? false,
      touchedFiles: overrides.touchedFiles ?? ([] as readonly string[]),
      hasAttachments: overrides.hasAttachments ?? false,
      field: "field" in overrides ? overrides.field : makeField(),
    };
    const callbacks = {
      onTextChange: vi.fn(),
      onSelectCommand: vi.fn<(cmd: SlashCommandItem) => void>(),
      onSelectFile: vi.fn<(path: string) => void>(),
      onSelectAgentModel: vi.fn<(opt: AgentModelOption) => void>(),
      onSubmit: vi.fn(),
      onEscapeEmpty: vi.fn(),
    };

    const controller = createComposerInput({
      getText: () => state.text,
      setText: (next) => {
        state.text = next;
      },
      getField: () => state.field as unknown as HTMLTextAreaElement | undefined,
      getRepoPath: () => state.repoPath,
      getSendKey: () => state.sendKey,
      inThread: overrides.inThread ?? true,
      getWorking: () => state.working,
      getDisabled: () => state.disabled,
      getTouchedFiles: () => state.touchedFiles,
      hasAttachments: () => state.hasAttachments,
      initialCaret: overrides.initialCaret ?? state.text.length,
      minHeight: overrides.minHeight,
      maxHeight: overrides.maxHeight,
      ...callbacks,
    });

    return { state, callbacks, controller };
  }

  it("guards IME composition (isComposing and keyCode 229) before trigger handling and submit", () => {
    const { controller, callbacks } = setup({ text: "/cl" });
    expect(controller.activeTrigger?.kind).toBe("/");

    const composingEnter = makeKeyEvent("Enter", { isComposing: true });
    controller.onKeydown(composingEnter);
    expect(composingEnter.prevented).toBe(false);
    expect(callbacks.onSelectCommand).not.toHaveBeenCalled();
    expect(callbacks.onSubmit).not.toHaveBeenCalled();

    const webkitImeEnter = makeKeyEvent("Enter", { keyCode: 229 });
    controller.onKeydown(webkitImeEnter);
    expect(webkitImeEnter.prevented).toBe(false);
    expect(callbacks.onSelectCommand).not.toHaveBeenCalled();
    expect(callbacks.onSubmit).not.toHaveBeenCalled();

    const composingDown = makeKeyEvent("ArrowDown", { isComposing: true });
    controller.onKeydown(composingDown);
    expect(composingDown.prevented).toBe(false);
    expect(controller.selectedIndex).toBe(0);
  });

  it("checks all modifier keys on trigger Enter, Enter-to-send, and Mod+Enter-to-send", () => {
    const { state, controller, callbacks } = setup({ text: "/cl", sendKey: "enter" });

    // Modified Enter with open trigger must neither pick trigger item nor submit.
    for (const mod of [{ shiftKey: true }, { metaKey: true }, { ctrlKey: true }, { altKey: true }]) {
      const evt = makeKeyEvent("Enter", mod);
      controller.onKeydown(evt);
      expect(evt.prevented).toBe(false);
      expect(callbacks.onSelectCommand).not.toHaveBeenCalled();
      expect(callbacks.onSubmit).not.toHaveBeenCalled();
    }

    // Plain Enter selects the active trigger item.
    const plainTriggerEnter = makeKeyEvent("Enter");
    controller.onKeydown(plainTriggerEnter);
    expect(plainTriggerEnter.prevented).toBe(true);
    expect(callbacks.onSelectCommand).toHaveBeenCalledTimes(1);

    // Without trigger: plain Enter submits in "enter" mode; modified Enter does not.
    state.text = "hello";
    controller.caret = 5;
    for (const mod of [{ shiftKey: true }, { metaKey: true }, { ctrlKey: true }, { altKey: true }]) {
      const evt = makeKeyEvent("Enter", mod);
      controller.onKeydown(evt);
      expect(evt.prevented).toBe(false);
    }
    expect(callbacks.onSubmit).not.toHaveBeenCalled();

    const plainSend = makeKeyEvent("Enter");
    controller.onKeydown(plainSend);
    expect(plainSend.prevented).toBe(true);
    expect(callbacks.onSubmit).toHaveBeenCalledTimes(1);

    // In "mod_enter" mode: Cmd/Ctrl+Enter without Shift/Alt submits; Shift/Alt/plain do not.
    state.sendKey = "mod_enter";
    for (const mod of [
      {},
      { shiftKey: true },
      { altKey: true },
      { metaKey: true, shiftKey: true },
      { ctrlKey: true, altKey: true },
    ]) {
      const evt = makeKeyEvent("Enter", mod);
      controller.onKeydown(evt);
      expect(evt.prevented).toBe(false);
    }
    expect(callbacks.onSubmit).toHaveBeenCalledTimes(1);

    const metaSend = makeKeyEvent("Enter", { metaKey: true });
    controller.onKeydown(metaSend);
    expect(metaSend.prevented).toBe(true);
    expect(callbacks.onSubmit).toHaveBeenCalledTimes(2);

    const ctrlSend = makeKeyEvent("Enter", { ctrlKey: true });
    controller.onKeydown(ctrlSend);
    expect(ctrlSend.prevented).toBe(true);
    expect(callbacks.onSubmit).toHaveBeenCalledTimes(3);
  });

  it("navigates trigger items with ArrowDown/ArrowUp/Tab and suppresses via dismissedKey", () => {
    const { state, controller, callbacks } = setup({ text: "/" });
    const count = controller.itemCount;
    expect(count).toBeGreaterThan(2);

    const down = makeKeyEvent("ArrowDown");
    controller.onKeydown(down);
    expect(down.prevented).toBe(true);
    expect(controller.selectedIndex).toBe(1);

    const up = makeKeyEvent("ArrowUp");
    controller.onKeydown(up);
    expect(up.prevented).toBe(true);
    expect(controller.selectedIndex).toBe(0);

    // Wrap around backwards
    const upWrap = makeKeyEvent("ArrowUp");
    controller.onKeydown(upWrap);
    expect(controller.selectedIndex).toBe(count - 1);

    // Escape dismisses by `${kind}:${start}` and persists as user continues typing in same token
    const esc = makeKeyEvent("Escape");
    controller.onKeydown(esc);
    expect(esc.prevented).toBe(true);
    expect(controller.dismissedKey).toBe("/:0");
    expect(controller.activeTrigger).toBeNull();

    state.text = "/clear";
    controller.caret = 6;
    controller.syncEffects();
    expect(controller.activeTrigger).toBeNull();

    // Leaving the trigger clears dismissedKey so a subsequent trigger opens
    state.text = "/clear ";
    controller.caret = 7;
    controller.syncEffects();
    expect(controller.dismissedKey).toBeNull();

    state.text = "/clear /cl";
    controller.caret = 10;
    controller.syncEffects();
    expect(controller.activeTrigger?.start).toBe(7);

    // Tab selects the active item
    const tab = makeKeyEvent("Tab");
    controller.onKeydown(tab);
    expect(tab.prevented).toBe(true);
    expect(callbacks.onSelectCommand).toHaveBeenCalledTimes(1);

    // Manual dismissTrigger + resetTriggerState
    controller.dismissTrigger();
    expect(controller.dismissedKey).toBe("/:7");
    controller.dismissedKey = null;
    expect(controller.activeTrigger?.start).toBe(7);
    controller.resetTriggerState();
    expect(controller.caret).toBe(0);
    expect(controller.dismissedKey).toBeNull();
    expect(controller.selectedIndex).toBe(0);
  });

  it("invokes onEscapeEmpty only when working, text is empty, and no attachments exist", () => {
    const { state, controller, callbacks } = setup({ text: "", working: true, hasAttachments: false });

    const esc1 = makeKeyEvent("Escape");
    controller.onKeydown(esc1);
    expect(esc1.prevented).toBe(true);
    expect(callbacks.onEscapeEmpty).toHaveBeenCalledTimes(1);

    // Blocked when attachments exist
    state.hasAttachments = true;
    const esc2 = makeKeyEvent("Escape");
    controller.onKeydown(esc2);
    expect(esc2.prevented).toBe(false);

    // Blocked when text is non-empty
    state.hasAttachments = false;
    state.text = "hi";
    const esc3 = makeKeyEvent("Escape");
    controller.onKeydown(esc3);
    expect(esc3.prevented).toBe(false);

    // Blocked when not working
    state.text = "";
    state.working = false;
    const esc4 = makeKeyEvent("Escape");
    controller.onKeydown(esc4);
    expect(esc4.prevented).toBe(false);
    expect(callbacks.onEscapeEmpty).toHaveBeenCalledTimes(1);
  });

  it("hydrates from peekRepoListing, resets on repoPath change/null, and guards stale async responses", async () => {
    const reqA = deferred<readonly string[]>();
    const reqB = deferred<readonly string[]>();
    mocks.peekRepoListing.mockImplementation((path) => (path === "/repo-a" ? ["cached-a.ts"] : null));
    mocks.listRepoFiles.mockImplementation((path) => (path === "/repo-a" ? reqA.promise : reqB.promise));

    const { state, controller, callbacks } = setup({ text: "hello", repoPath: "/repo-a", touchedFiles: ["fresh-a.ts"] });

    // Initial sync hydrates from peekRepoListing without calling listRepoFiles
    controller.syncEffects();
    expect(controller.repoFiles).toEqual(["cached-a.ts"]);
    expect(mocks.listRepoFiles).not.toHaveBeenCalled();

    // Opening @ trigger starts async listRepoFiles("/repo-a")
    state.text = "@";
    controller.caret = 1;
    controller.syncEffects();
    expect(controller.filesLoading).toBe(true);
    expect(mocks.listRepoFiles).toHaveBeenCalledWith("/repo-a");
    expect(controller.matchedFiles).toEqual(["cached-a.ts"]);

    // Switching repoPath to null clears repoFiles and filesLoading immediately
    state.repoPath = null;
    controller.syncEffects();
    expect(controller.repoFiles).toEqual([]);
    expect(controller.filesLoading).toBe(false);

    // Resolving stale reqA must NOT overwrite cleared list
    reqA.resolve(["stale-a.ts"]);
    await new Promise((r) => setTimeout(r, 0));
    expect(controller.repoFiles).toEqual([]);

    // Switching to /repo-b fetches /repo-b and updates repoFiles
    state.repoPath = "/repo-b";
    controller.syncEffects();
    expect(controller.filesLoading).toBe(true);
    reqB.resolve(["src/b.ts", "src/other.ts"]);
    await new Promise((r) => setTimeout(r, 0));
    expect(controller.filesLoading).toBe(false);
    expect(controller.repoFiles).toEqual(["src/b.ts", "src/other.ts"]);
    expect(controller.matchedFiles).toEqual(["src/b.ts", "src/other.ts"]);

    // Selecting active file item invokes onSelectFile
    controller.selectActiveItem();
    expect(callbacks.onSelectFile).toHaveBeenCalledWith("src/b.ts");

    // Rejected listRepoFiles keeps existing listing and clears filesLoading
    mocks.listRepoFiles.mockRejectedValueOnce(new Error("boom"));
    mocks.peekRepoListing.mockReturnValueOnce(["kept.ts"]);
    state.repoPath = "/repo-c";
    controller.syncEffects();
    await new Promise((r) => setTimeout(r, 0));
    expect(controller.repoFiles).toEqual(["kept.ts"]);
    expect(controller.filesLoading).toBe(false);
  });

  it("loads agent catalogs once via ensureAgentCatalogs and exposes catalog states and & matches", () => {
    const { state, controller, callbacks } = setup({ text: "&" });
    expect(controller.activeTrigger?.kind).toBe("&");

    controller.syncEffects();
    expect(mocks.loadAgentModels).toHaveBeenCalledWith("claude");
    expect(mocks.loadAgentModels).toHaveBeenCalledWith("agy");

    // Calling ensureAgentCatalogs again is idempotent
    controller.ensureAgentCatalogs();
    expect(mocks.loadAgentModels).toHaveBeenCalledTimes(2);

    // Loading state
    mocks.catalogsStore?.set({
      claude: { status: "loading", previous: null },
      agy: {
        status: "failed",
        message: "offline",
        previous: {
          launcher: "agy",
          models: [{ id: "gemini-prev", label: "Gemini Prev", source: "cli" }],
          listing: "listed",
          command: null,
          fetched_at: 0,
          cached: false,
          skipped: 0,
          truncated: false,
          error: null,
        },
      },
    });
    expect(controller.modelsLoading).toBe(true);
    expect(controller.claudeCatalogState?.status).toBe("loading");
    expect(controller.agyCatalogState?.status).toBe("failed");
    expect(controller.agentModelOptions.some((o) => o.model === "gemini-prev")).toBe(true);

    // Ready state
    mocks.catalogsStore?.set({
      claude: {
        status: "ready",
        catalog: {
          launcher: "claude",
          models: [{ id: "sonnet-4", label: "Sonnet 4", source: "cli" }],
          listing: "known",
          command: null,
          fetched_at: 0,
          cached: false,
          skipped: 0,
          truncated: false,
          error: null,
        },
      },
      agy: {
        status: "ready",
        catalog: {
          launcher: "agy",
          models: [{ id: "gemini-pro", label: "Gemini Pro", source: "cli" }],
          listing: "listed",
          command: null,
          fetched_at: 0,
          cached: false,
          skipped: 0,
          truncated: false,
          error: null,
        },
      },
    });
    expect(controller.modelsLoading).toBe(false);
    state.text = "&gemini";
    controller.caret = 7;
    expect(controller.matchedModels.map((m) => m.model)).toEqual(["gemini-pro"]);

    controller.selectActiveItem();
    expect(callbacks.onSelectAgentModel).toHaveBeenCalledWith(expect.objectContaining({ agent: "agy", model: "gemini-pro" }));
  });

  it("handles syncCaret, fit (with minHeight/maxHeight), applyReplacement, insertTrigger, and disabled state", async () => {
    const field = makeField({ selectionStart: 3, selectionEnd: 3, scrollHeight: 50 });
    const { state, controller, callbacks } = setup({ text: "abc", field, minHeight: 112, maxHeight: 240 });

    controller.syncCaret();
    expect(controller.caret).toBe(3);

    // Respects minHeight
    controller.fit();
    expect(field.style.height).toBe("112px");

    // Respects maxHeight
    field.scrollHeight = 500;
    controller.fit();
    expect(field.style.height).toBe("240px");

    // Default minHeight (0) uses scrollHeight directly
    const field2 = makeField({ scrollHeight: 42 });
    const { controller: c2 } = setup({ text: "", field: field2 });
    c2.fit();
    expect(field2.style.height).toBe("42px");

    // insertTrigger adds leading space after non-whitespace and focuses field
    await controller.insertTrigger("@");
    expect(state.text).toBe("abc @");
    expect(controller.caret).toBe(5);
    expect(callbacks.onTextChange).toHaveBeenCalledWith("abc @");
    expect(field.focus).toHaveBeenCalled();
    expect(field.setSelectionRange).toHaveBeenCalledWith(5, 5);

    // applyReplacement replaces active trigger span
    await controller.applyReplacement("@src/app.ts ");
    expect(state.text).toBe("abc @src/app.ts ");
    expect(controller.caret).toBe(16);

    // applyReplacement is a no-op when no active trigger
    await controller.applyReplacement("ignored");
    expect(state.text).toBe("abc @src/app.ts ");

    // insertTrigger without needing space (after whitespace)
    field.selectionStart = 16;
    field.selectionEnd = 16;
    await controller.insertTrigger("/");
    expect(state.text).toBe("abc @src/app.ts /");

    // Disabled blocks triggers and insertTrigger
    state.disabled = true;
    expect(controller.rawTrigger).toBeNull();
    expect(controller.activeTrigger).toBeNull();
    await controller.insertTrigger("&");
    expect(state.text).toBe("abc @src/app.ts /");

    // Undefined field does not throw in syncCaret / fit / selectActiveItem
    state.field = undefined;
    controller.syncCaret();
    controller.fit();
    controller.selectActiveItem();
  });
});

describe("createComposerDropzone", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.currentInAppDrag.mockReturnValue(null);
    mocks.extractClipboardImageFiles.mockReturnValue([]);
  });

  it("tracks dragDepth, ignores unaccepted drags, and resets drag state", () => {
    let disabled = false;
    const onDropPaths = vi.fn();
    const onDropFiles = vi.fn();
    const dz = createComposerDropzone({
      getDisabled: () => disabled,
      onDropPaths,
      onDropFiles,
    });

    // Unaccepted drag (no types)
    const plain = makeDragEvent({ types: ["text/plain"] });
    dz.handleDragEnter(plain);
    expect(plain.prevented).toBe(false);
    expect(dz.localDragOver).toBe(false);

    // DragLeave when idle is a no-op
    dz.handleDragLeave();
    expect(dz.localDragOver).toBe(false);

    // Nested DragEnter / DragLeave with Files type
    const filesDrag = makeDragEvent({ types: ["Files"] });
    dz.handleDragEnter(filesDrag);
    dz.handleDragEnter(filesDrag);
    expect(filesDrag.prevented).toBe(true);
    expect(dz.localDragOver).toBe(true);

    dz.handleDragOver(filesDrag);
    expect(filesDrag.dropEffect).toBe("copy");

    dz.handleDragLeave();
    expect(dz.localDragOver).toBe(true);
    dz.handleDragLeave();
    expect(dz.localDragOver).toBe(false);

    // In-app drag accepted even without dataTransfer.types
    mocks.currentInAppDrag.mockReturnValue({ paths: ["/repo/a.ts"] });
    const inAppDrag = makeDragEvent();
    dz.handleDragEnter(inAppDrag);
    expect(dz.localDragOver).toBe(true);

    dz.resetDrag();
    expect(dz.localDragOver).toBe(false);

    // Disabled rejects drag enter/over
    disabled = true;
    const disabledDrag = makeDragEvent({ types: ["application/x-waylode-filepath"] });
    dz.handleDragEnter(disabledDrag);
    dz.handleDragOver(disabledDrag);
    expect(disabledDrag.prevented).toBe(false);
    expect(dz.localDragOver).toBe(false);
  });

  it("dispatches in-app path drops, filepath transfer drops, browser file drops, file input, and paste", () => {
    let disabled = false;
    const onDropPaths = vi.fn();
    const onDropFiles = vi.fn();
    const dz = createComposerDropzone({
      getDisabled: () => disabled,
      onDropPaths,
      onDropFiles,
    });

    // Empty drop resets state without preventDefault
    const emptyDrop = makeDragEvent();
    dz.handleDrop(emptyDrop);
    expect(emptyDrop.prevented).toBe(false);

    // In-app drag drop
    mocks.currentInAppDrag.mockReturnValue({ paths: ["/repo/one.ts", "/repo/two.ts"] });
    const inAppDrop = makeDragEvent();
    dz.handleDrop(inAppDrop);
    expect(inAppDrop.prevented).toBe(true);
    expect(mocks.endInAppDrag).toHaveBeenCalledTimes(1);
    expect(onDropPaths).toHaveBeenCalledWith(["/repo/one.ts", "/repo/two.ts"]);

    // Transferred filepath drop
    mocks.currentInAppDrag.mockReturnValue(null);
    const pathDrop = makeDragEvent({ filePath: " /repo/file.ts " });
    dz.handleDrop(pathDrop);
    expect(pathDrop.prevented).toBe(true);
    expect(onDropPaths).toHaveBeenCalledWith(["/repo/file.ts"]);

    // Browser FileList drop
    const fakeFile = { name: "shot.png" } as File;
    const fileDrop = makeDragEvent({ files: [fakeFile] });
    dz.handleDrop(fileDrop);
    expect(fileDrop.prevented).toBe(true);
    expect(onDropFiles).toHaveBeenCalledWith([fakeFile]);

    // Drop while disabled prevents default and resets without invoking callbacks
    disabled = true;
    const disabledDrop = makeDragEvent({ files: [fakeFile] });
    dz.handleDrop(disabledDrop);
    expect(disabledDrop.prevented).toBe(true);
    expect(onDropFiles).toHaveBeenCalledTimes(1);

    // File input change dispatches files and resets input.value
    disabled = false;
    const fakeInput = { files: [fakeFile], value: "C:\\fakepath\\shot.png" };
    dz.handleFileInputChange({ currentTarget: fakeInput } as unknown as Event);
    expect(onDropFiles).toHaveBeenCalledWith([fakeFile]);
    expect(fakeInput.value).toBe("");

    // Paste with images
    mocks.extractClipboardImageFiles.mockReturnValue([fakeFile]);
    const pasteEvt = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
    dz.handlePaste(pasteEvt as unknown as ClipboardEvent);
    expect(pasteEvt.prevented).toBe(true);
    expect(onDropFiles).toHaveBeenCalledWith([fakeFile]);

    // Paste without images does not preventDefault
    mocks.extractClipboardImageFiles.mockReturnValue([]);
    const textPaste = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
    dz.handlePaste(textPaste as unknown as ClipboardEvent);
    expect(textPaste.prevented).toBe(false);

    // Paste while disabled is ignored
    disabled = true;
    mocks.extractClipboardImageFiles.mockReturnValue([fakeFile]);
    const disabledPaste = { clipboardData: {}, prevented: false, preventDefault() { this.prevented = true; } };
    dz.handlePaste(disabledPaste as unknown as ClipboardEvent);
    expect(disabledPaste.prevented).toBe(false);
  });
});
