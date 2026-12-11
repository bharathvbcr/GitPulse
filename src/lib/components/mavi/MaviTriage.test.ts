import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRail from "./MaviRail.svelte";
import type { ThreadState, ToolItem } from "../../mavi/types";
import { fallbackHostPlatform, type HostOS } from "../../platform";
import { resetHostPlatformForTests } from "../../stores/platformStore";
import { reviewCommentsStore } from "../../diff/reviewComments";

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
  it("renders without crashing and binds j/k/Arrow/Enter handlers", () => {
    const { body } = render(MaviRail, {
      props: {
        onNew: () => {},
        onOpen: () => {},
      },
    });
    expect(body).toContain('aria-label="Mavi threads"');

    const source = readFileSync(new URL("./MaviRail.svelte", import.meta.url), "utf8");
    expect(source).toContain("stepRailThreadKey");
    expect(source).toContain('lower === "j"');
    expect(source).toContain('lower === "k"');
    expect(source).toContain('event.key === "ArrowDown"');
    expect(source).toContain('event.key === "ArrowUp"');
    expect(source).toContain('event.key === "Enter"');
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

  it("renders interactive hunks, Revert hunk, Discard file, and ReviewCommentsDrawer for applied edits", () => {
    const scopeKey = "mavi:thread-review-1";
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/app.ts",
      startLine: 12,
      endLine: 12,
      side: "new",
      snippet: "+const a = 2;",
      note: "Prefer a named constant",
    });
    try {
      const thread: ThreadState = {
        items: [
          {
            kind: "tool",
            id: "t-applied",
            turn: 1,
            name: "Edit",
            input: { file_path: "/repo/src/app.ts", old_string: "const a = 1;", new_string: "const a = 2;" },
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
        cwd: "/repo",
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
          root: "/repo",
          sessionId: "sess-1",
          threadKey: "thread-review-1",
          focus: "src/app.ts",
          onHide: () => {},
        },
      });

      expect(body).toContain('data-testid="interactive-diff-hunks"');
      expect(body).toContain('data-readonly="false"');
      expect(body).toContain('data-testid="mavi-revert-hunk"');
      expect(body).toContain('data-testid="mavi-copy-hunk"');
      expect(body).toContain('data-testid="mavi-change-discard-file"');
      expect(body).toContain('data-testid="mavi-review-comments-drawer"');
      expect(body).toContain("Prefer a named constant");
      expect(body).toContain("Send 1 comment to thread");
    } finally {
      reviewCommentsStore.clearScope(scopeKey);
    }
  });

  it("renders proposed edits (fromInput) in read-only mode without Revert hunk or Discard file", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t-proposed",
          turn: 1,
          name: "Edit",
          input: { file_path: "/repo/src/proposed.ts", old_string: "old", new_string: "new" },
          partialInput: "",
          status: "running",
          result: "",
          patch: null,
          parentId: null,
          approval: { requestId: "req-1", state: "open", reason: null },
          background: false,
          startedAt: null,
        },
      ],
      turn: 1,
      conversationId: null,
      model: null,
      permissionMode: null,
      cwd: "/repo",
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
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-proposed",
        focus: "src/proposed.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="interactive-diff-hunks"');
    expect(body).toContain('data-readonly="true"');
    expect(body).not.toContain('data-testid="mavi-revert-hunk"');
    expect(body).not.toContain('data-testid="mavi-change-discard-file"');
  });
});
