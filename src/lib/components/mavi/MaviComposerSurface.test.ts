import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviComposer from "./MaviComposer.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import { detectTrigger, type ActiveTrigger } from "../../mavi/composerTriggers";
import {
  classifyComposerKeydown,
  fetchRepoFilesRetainingCache,
  requestAgentModelCatalogs,
  resolveActiveTrigger,
  triggerKey,
  type ComposerKeydownContext,
} from "../../mavi/composerSurface";

const surfaceSource = readFileSync(new URL("./MaviComposerSurface.svelte", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

function makeTrigger(overrides: Partial<ActiveTrigger> = {}): ActiveTrigger {
  return {
    kind: "@",
    query: "app",
    start: 0,
    end: 4,
    ...overrides,
  };
}

function makeCtx(overrides: Partial<ComposerKeydownContext> = {}): ComposerKeydownContext {
  return {
    activeTrigger: null,
    itemCount: 0,
    sendKey: "enter",
    working: false,
    text: "hello",
    attachmentCount: 0,
    ...overrides,
  };
}

describe("MaviComposerSurface compilation and delegation", () => {
  it("compiles MaviComposerSurface, MaviComposer, and MaviNewThread with zero warnings", () => {
    for (const [filename, source] of [
      ["MaviComposerSurface.svelte", surfaceSource],
      ["MaviComposer.svelte", composerSource],
      ["MaviNewThread.svelte", newThreadSource],
    ] as const) {
      const { warnings } = compile(source, { generate: "client", filename });
      expect(warnings, `${filename} compiler warnings`).toEqual([]);
    }
  });

  it("removes duplicated trigger, drag-and-drop, paste, and keydown handlers from both parents", () => {
    for (const source of [composerSource, newThreadSource]) {
      expect(source).toContain("<MaviComposerSurface");
      expect(source).not.toContain("<svelte:window");
      expect(source).not.toContain("<MaviTriggerMenu");
      expect(source).not.toContain("<MaviAttachmentBar");
      expect(source).not.toContain("function onKeydown(");
      expect(source).not.toContain("function handleDrop(");
      expect(source).not.toContain("function handlePaste(");
    }
  });
});

describe("reconciled keyboard guards (IME order & Enter modifiers)", () => {
  it("guards IME composition (isComposing and WebKit keyCode 229) before activeTrigger handling", () => {
    const triggerCtx = makeCtx({ activeTrigger: makeTrigger(), itemCount: 3 });

    expect(classifyComposerKeydown({ key: "Enter", isComposing: true }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", keyCode: 229 }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "ArrowDown", isComposing: true }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Escape", keyCode: 229 }, triggerCtx)).toEqual({ kind: "ignore" });

    // Also ignores IME confirmation when no trigger is open.
    const submitCtx = makeCtx({ activeTrigger: null, sendKey: "enter" });
    expect(classifyComposerKeydown({ key: "Enter", isComposing: true }, submitCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", keyCode: 229 }, submitCtx)).toEqual({ kind: "ignore" });
  });

  it("enforces full modifier guards when selecting an active trigger item", () => {
    const triggerCtx = makeCtx({ activeTrigger: makeTrigger(), itemCount: 2 });

    expect(classifyComposerKeydown({ key: "Enter" }, triggerCtx)).toEqual({ kind: "select_trigger" });
    expect(classifyComposerKeydown({ key: "Tab" }, triggerCtx)).toEqual({ kind: "select_trigger" });
    expect(classifyComposerKeydown({ key: "ArrowDown" }, triggerCtx)).toEqual({ kind: "nav_down" });
    expect(classifyComposerKeydown({ key: "ArrowUp" }, triggerCtx)).toEqual({ kind: "nav_up" });

    // Modified Enter must never select the menu item.
    expect(classifyComposerKeydown({ key: "Enter", shiftKey: true }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", metaKey: true }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", ctrlKey: true }, triggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", altKey: true }, triggerCtx)).toEqual({ kind: "ignore" });

    // Empty menu never selects or navigates.
    const emptyTriggerCtx = makeCtx({ activeTrigger: makeTrigger(), itemCount: 0 });
    expect(classifyComposerKeydown({ key: "ArrowDown" }, emptyTriggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "ArrowUp" }, emptyTriggerCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Tab" }, emptyTriggerCtx)).toEqual({ kind: "ignore" });
  });

  it("enforces full Enter modifier guards in both enter and mod_enter modes", () => {
    const enterCtx = makeCtx({ sendKey: "enter" });
    expect(classifyComposerKeydown({ key: "Enter" }, enterCtx)).toEqual({ kind: "submit" });
    expect(classifyComposerKeydown({ key: "Enter", shiftKey: true }, enterCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", metaKey: true }, enterCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", ctrlKey: true }, enterCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", altKey: true }, enterCtx)).toEqual({ kind: "ignore" });

    const modCtx = makeCtx({ sendKey: "mod_enter" });
    expect(classifyComposerKeydown({ key: "Enter", metaKey: true }, modCtx)).toEqual({ kind: "submit" });
    expect(classifyComposerKeydown({ key: "Enter", ctrlKey: true }, modCtx)).toEqual({ kind: "submit" });
    expect(classifyComposerKeydown({ key: "Enter" }, modCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", metaKey: true, shiftKey: true }, modCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", metaKey: true, altKey: true }, modCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", ctrlKey: true, shiftKey: true }, modCtx)).toEqual({ kind: "ignore" });
    expect(classifyComposerKeydown({ key: "Enter", ctrlKey: true, altKey: true }, modCtx)).toEqual({ kind: "ignore" });
  });

  it("emits escape_empty only when working with empty text and zero attachments", () => {
    expect(
      classifyComposerKeydown(
        { key: "Escape" },
        makeCtx({ working: true, text: "", attachmentCount: 0 }),
      ),
    ).toEqual({ kind: "escape_empty" });

    expect(
      classifyComposerKeydown(
        { key: "Escape" },
        makeCtx({ working: false, text: "", attachmentCount: 0 }),
      ),
    ).toEqual({ kind: "ignore" });

    expect(
      classifyComposerKeydown(
        { key: "Escape" },
        makeCtx({ working: true, text: "draft", attachmentCount: 0 }),
      ),
    ).toEqual({ kind: "ignore" });

    expect(
      classifyComposerKeydown(
        { key: "Escape" },
        makeCtx({ working: true, text: "", attachmentCount: 1 }),
      ),
    ).toEqual({ kind: "ignore" });
  });
});

describe("reconciled dismissedKey persistence", () => {
  it("keeps the dismissed trigger closed while editing its query and reopens for a new trigger", () => {
    const initial = detectTrigger("check @src", 10)!;
    const action = classifyComposerKeydown(
      { key: "Escape" },
      makeCtx({ activeTrigger: initial, itemCount: 2 }),
    );
    expect(action).toEqual({ kind: "dismiss_trigger", dismissedKey: triggerKey(initial) });

    const dismissedKey = action.kind === "dismiss_trigger" ? action.dismissedKey : null;

    // Continuing to type inside the same `@src/lib` token preserves `kind:start` and stays closed.
    const edited = detectTrigger("check @src/lib", 14)!;
    expect(resolveActiveTrigger(edited, dismissedKey)).toBeNull();

    // Moving past whitespace clears rawTrigger (null).
    const cleared = detectTrigger("check @src/lib ", 15);
    expect(cleared).toBeNull();
    expect(resolveActiveTrigger(cleared, dismissedKey)).toBeNull();

    // Opening a new trigger at a different start index is not suppressed.
    const nextToken = detectTrigger("check @src/lib @test", 20)!;
    expect(resolveActiveTrigger(nextToken, dismissedKey)).toEqual(nextToken);
  });
});

describe("reconciled async data loading (peekRepoListing & caught loadAgentModels)", () => {
  it("seeds cached files via peekRepoListing and retains them when listRepoFiles rejects", async () => {
    let files: readonly string[] = [];
    const loadingStates: boolean[] = [];

    await fetchRepoFilesRetainingCache("/repo", {
      peek: () => ["src/cached.ts", "README.md"],
      list: () => Promise.reject(new Error("ipc failed")),
      onSeed: (seeded) => {
        files = seeded;
      },
      onResolved: (fresh) => {
        files = fresh;
      },
      onLoadingChange: (loading) => {
        loadingStates.push(loading);
      },
      isCurrentPath: () => true,
    });

    expect(files).toEqual(["src/cached.ts", "README.md"]);
    expect(loadingStates).toEqual([true, false]);
  });

  it("replaces seeded files when listRepoFiles succeeds and ignores stale repo responses", async () => {
    let currentRepo = "/repo-a";
    let files: readonly string[] = [];
    const loadingStates: boolean[] = [];

    await fetchRepoFilesRetainingCache("/repo-a", {
      peek: () => ["old.ts"],
      list: async () => ["fresh.ts"],
      onSeed: (seeded) => {
        files = seeded;
      },
      onResolved: (fresh) => {
        files = fresh;
      },
      onLoadingChange: (loading) => {
        loadingStates.push(loading);
      },
      isCurrentPath: (candidate) => candidate === currentRepo,
    });
    expect(files).toEqual(["fresh.ts"]);
    expect(loadingStates).toEqual([true, false]);

    // Stale response after repoPath changed must not overwrite the new repo's files.
    files = ["repo-b.ts"];
    await fetchRepoFilesRetainingCache("/repo-a", {
      peek: () => undefined,
      list: async () => {
        currentRepo = "/repo-b";
        return ["stale-a.ts"];
      },
      onSeed: () => {},
      onResolved: (fresh) => {
        files = fresh;
      },
      onLoadingChange: () => {},
      isCurrentPath: (candidate) => candidate === currentRepo,
    });
    expect(files).toEqual(["repo-b.ts"]);
  });

  it("catches rejected loadAgentModels calls for both claude and agy", async () => {
    const calls: string[] = [];
    await expect(
      requestAgentModelCatalogs(async (launcher) => {
        calls.push(launcher);
        throw new Error(`${launcher} offline`);
      }),
    ).resolves.toBeUndefined();
    expect(calls).toEqual(["claude", "agy"]);
  });
});

describe("SSR rendering of both composer surfaces", () => {
  it("renders MaviComposer with expected classes, aria-label, mode pill testid, and toolbar controls", () => {
    const html = render(MaviComposer, {
      props: {
        working: true,
        disabled: true,
        queue: [],
        pendingApprovals: 0,
        draft: "check this",
        onChangeMode: vi.fn(async () => {}),
        onSend: vi.fn(async () => {}),
        onStop: vi.fn(async () => {}),
        onUnqueue: vi.fn(),
        onReviewApproval: vi.fn(),
      },
    }).body;

    expect(html).toContain("mavi-composer gp-card");
    expect(html).toContain("mavi-composer-disabled");
    expect(html).toContain('aria-label="Message to the agent"');
    expect(html).toContain('data-testid="mavi-composer-mode-pill"');
    expect(html).toContain('rows="1"');
    expect(html).toContain("check this");
    expect(html).toContain("Stop");
    expect(html).toContain("Queue");
  });

  it("renders MaviNewThread with expected hero classes, aria-label, 4-row textarea, and start pills", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        prefill: "initial prompt",
      },
    }).body;

    expect(html).toContain("mavi-hero gp-card relative w-full rounded-2xl");
    expect(html).toContain('aria-label="First message"');
    expect(html).toContain('data-testid="mavi-start-agent-pill"');
    expect(html).toContain('data-testid="mavi-start-target-pill"');
    expect(html).toContain('data-testid="mavi-start-mode-pill"');
    expect(html).toContain('rows="4"');
    expect(html).toContain("initial prompt");
    expect(html).toContain("Start");
  });
});
