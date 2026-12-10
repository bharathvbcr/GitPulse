import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviQuestion from "./MaviQuestion.svelte";
import MaviRail from "./MaviRail.svelte";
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
    expect(source).toContain("export function handleKeymapAction(");
    expect(source).not.toContain("window.addEventListener(KEYMAP_ACTION_EVENT");
  });

  it("marks MaviApproval with data-pending-prompt for unified off-screen prompt tracking", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: sampleTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-pending-prompt="req-1"');
  });
});

describe("MaviQuestion pending-prompt contract and centralized pane keymap dispatch", () => {
  const baseQuestionTool: ToolItem = {
    kind: "tool",
    id: "tool-q1",
    turn: 2,
    name: "AskUserQuestion",
    input: {
      questions: [
        {
          question: "Which retry strategy?",
          header: "Retry",
          options: [
            { label: "Exponential", description: "Back off exponentially" },
            { label: "Linear", description: "Fixed delay" },
          ],
          multiSelect: false,
        },
      ],
    },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-q1",
      state: "open",
      reason: null,
    },
    background: false,
    startedAt: null,
  };

  it("sets data-pending-prompt on open MaviQuestion cards and omits it on answered or declined cards", () => {
    const openHtml = render(MaviQuestion, {
      props: {
        tool: baseQuestionTool,
        onSubmit: async () => {},
        onDecline: async () => {},
      },
    }).body;
    expect(openHtml).toContain('data-state="open"');
    expect(openHtml).toContain('data-pending-prompt="req-q1"');

    const answeredHtml = render(MaviQuestion, {
      props: {
        tool: {
          ...baseQuestionTool,
          status: "ok",
          approval: { requestId: "req-q1", state: "allowed", reason: null },
        },
      },
    }).body;
    expect(answeredHtml).toContain('data-state="answered"');
    expect(answeredHtml).not.toContain("data-pending-prompt=");

    const declinedHtml = render(MaviQuestion, {
      props: {
        tool: {
          ...baseQuestionTool,
          status: "denied",
          approval: { requestId: "req-q1", state: "denied", reason: null },
        },
      },
    }).body;
    expect(declinedHtml).toContain('data-state="declined"');
    expect(declinedHtml).not.toContain("data-pending-prompt=");
  });

  it("centralizes approval keymap dispatch in MaviView and tracks [data-pending-prompt] in MaviPane", () => {
    const viewSource = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
    expect(viewSource).toContain("window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction)");
    expect(viewSource).toContain('document.visibilityState !== "visible" || covered() || endDialogOpen');
    expect(viewSource).toContain("paneRefs[maviStore.focusedPaneId]?.handleApprovalKeymapAction(action, rawEvent)");

    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("export function handleApprovalKeymapAction(");
    expect(paneSource).toContain("if (handled) event?.preventDefault();");
    expect(paneSource).toContain('querySelectorAll<HTMLElement>("[data-pending-prompt]")');
    expect(paneSource).toContain("dataset.pendingPrompt");
    expect(paneSource).not.toContain(".mavi-approval[data-request]");

    const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
    expect(timelineSource).toContain("export function handleApprovalKeymapAction(");
    expect(timelineSource).toContain("bind:this={approvalRefs[row.key]}");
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
});
