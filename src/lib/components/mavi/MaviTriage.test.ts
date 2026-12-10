import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviComposer from "./MaviComposer.svelte";
import MaviHunks from "./MaviHunks.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviTriggerMenu, { triggerOptionId } from "./MaviTriggerMenu.svelte";
import ManviClaudeModel from "../ManviClaudeModel.svelte";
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
    expect(source).toContain('const threadRow = target?.closest?.("[data-thread-key]")');
    expect(source).toContain("if (!threadRow) return;");
  });
});

describe("Mavi portaled popover focus trapping and keyboard navigation", () => {
  it("enables opt-in focus trapping and tabindex='-1' across all five Mavi dialogs", () => {
    const customize = readFileSync(new URL("./MaviCustomizePopover.svelte", import.meta.url), "utf8");
    const modePicker = readFileSync(new URL("./MaviModePicker.svelte", import.meta.url), "utf8");
    const shareContext = readFileSync(new URL("./MaviShareContext.svelte", import.meta.url), "utf8");
    const newThread = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

    for (const [name, src] of [
      ["MaviCustomizePopover", customize],
      ["MaviModePicker", modePicker],
      ["MaviShareContext", shareContext],
      ["MaviNewThread", newThread],
    ] as const) {
      expect(src, `${name} enables focus trap`).toContain("trap: true");
      expect(src, `${name} sets restoreTo`).toContain("restoreTo:");
      expect(src, `${name} sets tabindex='-1' on dialog`).toContain('tabindex="-1"');
    }

    // MaviNewThread has both Agent and Target dialogs with tabindex="-1" and restores focus on model choice.
    const dialogTabindexMatches = newThread.match(/role="dialog"[\s\S]*?tabindex="-1"/g) ?? [];
    expect(dialogTabindexMatches.length).toBe(2);
    const restoreCalls = newThread.match(/restoreFocusTo\(agentTriggerEl\)/g) ?? [];
    expect(restoreCalls.length).toBeGreaterThanOrEqual(2);
  });

  it("supports ArrowDown/ArrowUp/Home/End and bypass confirmation focus management in MaviModePicker", () => {
    const src = readFileSync(new URL("./MaviModePicker.svelte", import.meta.url), "utf8");
    expect(src).toContain('event.key !== "ArrowDown"');
    expect(src).toContain('event.key !== "ArrowUp"');
    expect(src).toContain('event.key !== "Home"');
    expect(src).toContain('event.key !== "End"');
    expect(src).toContain('dialogEl?.querySelector<HTMLInputElement>(\'input[type="checkbox"]\')?.focus()');
    expect(src).toContain('dialogEl?.querySelector<HTMLButtonElement>(\'button[data-mode="bypass"]\')?.focus()');
  });
});

describe("MaviTriggerMenu and composer combobox ARIA linkage", () => {
  it("renders deterministic listbox and option IDs when a trigger is open", () => {
    const listboxId = "test-trigger-listbox";
    const { body } = render(MaviTriggerMenu, {
      props: {
        trigger: { kind: "/", start: 0, end: 1, query: "" },
        listboxId,
        commands: [
          { id: "new", command: "/new", label: "New thread", description: "Start fresh", kind: "action" },
          { id: "fix", command: "/fix", label: "Fix", description: "Fix failing tests", kind: "prompt" },
        ],
        files: [],
        agentModels: [],
        selectedIndex: 1,
        onSelectCommand: () => {},
        onSelectFile: () => {},
        onSelectAgentModel: () => {},
        onHoverIndex: () => {},
        onClose: () => {},
      },
    });

    expect(body).toContain(`id="${listboxId}"`);
    expect(body).toContain('role="listbox"');
    expect(body).toContain(`id="${triggerOptionId(listboxId, 0)}"`);
    expect(body).toContain(`id="${triggerOptionId(listboxId, 1)}"`);
    expect(body).toContain('aria-selected="true"');
  });

  it("wires combobox ARIA attributes on MaviComposer and MaviNewThread textareas", () => {
    const composer = render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        draft: "/",
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onReviewApproval: () => {},
      },
    });
    expect(composer.body).toContain('role="combobox"');
    expect(composer.body).toContain('aria-autocomplete="list"');
    expect(composer.body).toContain('aria-expanded="false"');

    const newThread = render(MaviNewThread, {
      props: {
        prefill: "/",
        onStarted: () => {},
      },
    });
    expect(newThread.body).toContain('role="combobox"');
    expect(newThread.body).toContain('aria-autocomplete="list"');
    expect(newThread.body).toContain('aria-expanded="true"');
    expect(newThread.body).toMatch(/aria-controls="mavi-start-trigger-[^"]+"/);
    expect(newThread.body).toMatch(/aria-activedescendant="mavi-start-trigger-[^"]+-opt-0"/);
  });
});

describe("MaviHunks and ManviClaudeModel ARIA semantics", () => {
  it("renders valid role='cell' children inside every role='row' in MaviHunks", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: [
          {
            oldStart: 1,
            oldLines: 2,
            newStart: 1,
            newLines: 2,
            lines: [" context", "-old line", "+new line"],
          },
        ],
      },
    });

    expect(body).toContain('role="table"');
    expect(body).toContain('role="row"');
    expect(body).toContain('<span role="cell">@@');
    expect(body).toContain('role="cell" aria-label="added"');
    expect(body).toContain('role="cell" aria-label="removed"');
    expect(body).toContain('role="cell" aria-label="context"');
  });

  it("exposes accessible API key label and role='alert' error paragraph in ManviClaudeModel", () => {
    const { body } = render(ManviClaudeModel);
    expect(body).toContain("Claude");
    const source = readFileSync(new URL("../ManviClaudeModel.svelte", import.meta.url), "utf8");
    expect(source).toContain('aria-label="Anthropic API key"');
    expect(source).toContain('<p class="text-danger" role="alert">{error}</p>');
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
    expect(body).toContain('aria-pressed="true"');
    expect(body).toContain('aria-pressed="false"');

    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("let canOpen = $derived(Boolean(root));");
    expect(source).not.toContain("root === $currentRepoPath");
    expect(source).toContain("openInPreferredEditor(root, change.path, { line })");
    expect(source).toContain("aria-pressed={t === shownTurn}");
  });

  it("sets aria-pressed on scope buttons and multi-turn chip buttons", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t-edit-1",
          turn: 1,
          name: "Edit",
          input: { file_path: "/repo/a.ts", old_string: "a", new_string: "b" },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-a", "+b"] }],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
        {
          kind: "tool",
          id: "t-edit-2",
          turn: 2,
          name: "Edit",
          input: { file_path: "/repo/b.ts", old_string: "c", new_string: "d" },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-c", "+d"] }],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
      ],
      turn: 2,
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
      lastSeq: 2,
    };

    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "sess-2",
        focus: null,
        onHide: () => {},
      },
    });

    expect(body).toMatch(/aria-pressed="true"[^>]*>Turn 2<\/button>/);
    expect(body).toMatch(/aria-pressed="false"[^>]*>Turn 1<\/button>/);
  });
});
