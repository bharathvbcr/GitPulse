import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRail from "./MaviRail.svelte";
import { classifyRailKeyAction } from "../../mavi/triageJump";
import type { ThreadState, ToolItem } from "../../mavi/types";
import { fallbackHostPlatform, type HostOS } from "../../platform";
import { resetHostPlatformForTests } from "../../stores/platformStore";

describe("MaviApproval keyboard triage", () => {
  const sampleTool: ToolItem = {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name: "Bash",
    input: { command: "git status", description: "Check tree" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-1",
      state: "open",
      reason: null,
    },
    background: false,
    startedAt: null,
  };

  afterEach(() => resetHostPlatformForTests());

  // The keycaps follow the host platform, so each OS is pinned rather than
  // inherited from whatever machine runs the suite: a Linux runner reads
  // "Ctrl+↵", which a macOS-only expectation never saw.
  it.each<[HostOS, string, string]>([
    ["macos", "⌘↵", "⌘⌫"],
    ["linux", "Ctrl+↵", "Ctrl+⌫"],
    ["windows", "Ctrl+↵", "Ctrl+⌫"],
  ])("renders guarded modifier keycaps for Allow and Deny on %s", (os, allowKeys, denyKeys) => {
    resetHostPlatformForTests({ ...fallbackHostPlatform(), os });
    const { body } = render(MaviApproval, {
      props: {
        tool: sampleTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("Allow");
    expect(body).toContain("Deny");
    expect(body).toContain(allowKeys);
    expect(body).toContain(denyKeys);
  });

  it("guards keyboard answers behind Cmd/Ctrl chords in source", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).toContain("const mod = event.metaKey || event.ctrlKey;");
    expect(source).toContain("if (!mod || event.altKey || event.shiftKey) return;");
    expect(source).toContain('void answer(denying ? "deny" : "allow");');
    expect(source).toContain('event.key === "Backspace" || event.key === "Delete"');
  });
});

describe("MaviRail keyboard navigation", () => {
  it("renders without crashing and delegates key classification to classifyRailKeyAction", () => {
    const { body } = render(MaviRail, {
      props: {
        onNew: () => {},
        onOpen: () => {},
      },
    });
    expect(body).toContain('aria-label="Mavi threads"');

    const source = readFileSync(new URL("./MaviRail.svelte", import.meta.url), "utf8");
    expect(source).toContain("classifyRailKeyAction");
    expect(source).toContain('target?.closest?.("[data-thread-key]")');
    expect(source).not.toContain("focusedKey ??\n        maviStore.openKey");
  });

  it("never hijacks Enter on New, Clear filter, Split, Rename, or Remove buttons", () => {
    const onOpen = vi.fn();
    const flatKeys = ["thread-a", "thread-b"];

    function simulateRailEnter(button: {
      label: string;
      threadKey: string | null;
      activate: () => void;
    }) {
      const target = {
        tagName: "BUTTON",
        isContentEditable: false,
        closest: (selector: string) =>
          selector === "[data-thread-key]" && button.threadKey
            ? { dataset: { threadKey: button.threadKey } }
            : null,
      };
      const targetThreadKey =
        target.closest("[data-thread-key]")?.dataset.threadKey ?? null;
      const action = classifyRailKeyAction({
        key: "Enter",
        renaming: false,
        isInput: false,
        targetThreadKey,
        flatKeys,
        focusedKey: "thread-a",
        openKey: "thread-b",
      });
      if (action.kind === "open") {
        onOpen(action.key);
      } else {
        button.activate();
      }
      return action;
    }

    const nonThreadButtons = [
      { label: "New", activate: vi.fn() },
      { label: "Clear filter", activate: vi.fn() },
      { label: "Split", activate: vi.fn() },
      { label: "Rename", activate: vi.fn() },
      { label: "Remove", activate: vi.fn() },
    ];

    for (const btn of nonThreadButtons) {
      const action = simulateRailEnter({
        label: btn.label,
        threadKey: null,
        activate: btn.activate,
      });
      expect(action, btn.label).toEqual({ kind: "none" });
      expect(btn.activate, btn.label).toHaveBeenCalledTimes(1);
    }
    expect(onOpen).not.toHaveBeenCalled();

    // Pressing Enter on an actual thread row button opens that thread.
    const threadRowAction = simulateRailEnter({
      label: "Thread A",
      threadKey: "thread-a",
      activate: vi.fn(),
    });
    expect(threadRowAction).toEqual({ kind: "open", key: "thread-a" });
    expect(onOpen).toHaveBeenCalledWith("thread-a");
  });
});

describe("MaviChanges cross-worktree actions", () => {
  it("renders Open in Explorer, Open in Diff, and Open in editor even when root differs from currentRepoPath", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t-edit",
          turn: 1,
          name: "Edit",
          input: {
            file_path: "/other/worktree/src/app.ts",
            old_string: "const a = 1;",
            new_string: "const a = 2;",
          },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [
            {
              oldStart: 12,
              oldLines: 1,
              newStart: 12,
              newLines: 1,
              lines: ["-const a = 1;", "+const a = 2;"],
            },
          ],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
      ],
      turn: 1,
      conversationId: null,
      model: null,
      permissionMode: null,
      cwd: "/other/worktree",
      agentVersion: null,
      activity: null,
      costUsd: 0,
      backgroundTasks: [],
      lineAt: null,
      turnFiles: {},
      stderr: [],
      ended: null,
      lastSeq: 1,
    };

    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/other/worktree",
        sessionId: "sess-1",
        focus: "src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-change-open-explorer"');
    expect(body).toContain('data-testid="mavi-change-open-diff"');
    expect(body).toContain('data-testid="mavi-change-open-editor"');
    expect(body).toContain("Open in Explorer");
    expect(body).toContain("Open in Diff");
    expect(body).toContain("Open in editor");

    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("let canOpen = $derived(Boolean(root));");
    expect(source).not.toContain("root === $currentRepoPath");
    expect(source).toContain("openInPreferredEditor(root, change.path, { line })");
  });
});
