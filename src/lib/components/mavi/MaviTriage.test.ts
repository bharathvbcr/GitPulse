import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviReviewDrawer from "./MaviReviewDrawer.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRail from "./MaviRail.svelte";
import type { ThreadState, ToolItem } from "../../mavi/types";
import { resetHostPlatformForTests } from "../../stores/platformStore";

describe("MaviReviewDrawer modal triage and inline MaviApproval status card", () => {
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
      reason: "Check working tree status",
      rule: "shell.exec",
      severity: "high",
      grantable: true,
      arrivedAt: 1_000,
    },
    background: false,
    startedAt: 1_000,
  };

  const sampleQuestion: ToolItem = {
    kind: "tool",
    id: "tool-q1",
    turn: 1,
    name: "AskUserQuestion",
    input: {
      questions: [
        {
          header: "Database",
          question: "Which database should we target?",
          options: [
            { label: "PostgreSQL", description: "Primary production DB" },
            { label: "SQLite", description: "Local embedded DB" },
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
      arrivedAt: 2_000,
    },
    background: false,
    startedAt: 2_000,
  };

  afterEach(() => resetHostPlatformForTests());

  it("renders MaviReviewDrawer with FIFO queue position, rule, severity, wait time, and Deny-first options", () => {
    const { body } = render(MaviReviewDrawer, {
      props: {
        approvals: [sampleTool, sampleQuestion],
        root: "/repo",
        active: true,
        onAnswer: async () => {},
        clock: () => 16_000,
      },
    });
    expect(body).toContain('data-testid="mavi-review-drawer"');
    expect(body).toContain('data-request="req-1"');
    expect(body).toContain("shell.exec");
    expect(body).toContain("high");
    expect(body).toContain("1 of 2");
    expect(body).toContain("15s");
    expect(body).toContain("Deny — refuse this operation [Esc]");
    expect(body).toContain("Allow once — record a reasoned grant [Enter]");
    expect(body).toContain("Esc");
    expect(body).toContain("Enter");
  });

  it("renders AskUserQuestion inside MaviReviewDrawer with options and write-in row", () => {
    const { body } = render(MaviReviewDrawer, {
      props: {
        approvals: [sampleQuestion],
        root: "/repo",
        active: true,
        onAnswer: async () => {},
        clock: () => 7_000,
      },
    });
    expect(body).toContain("Agent question");
    expect(body).toContain("Which database should we target?");
    expect(body).toContain("PostgreSQL");
    expect(body).toContain("SQLite");
    expect(body).toContain("Write in a different answer");
    expect(body).toContain("1 of 1");
    expect(body).toContain("5s");
  });

  it("renders hiddenBytes warning and disarms Allow in MaviReviewDrawer", () => {
    const hiddenTool: ToolItem = {
      ...sampleTool,
      approval: {
        ...sampleTool.approval!,
        hiddenBytes: 128_000,
      },
    };
    const { body } = render(MaviReviewDrawer, {
      props: {
        approvals: [hiddenTool],
        root: "/repo",
        active: true,
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-review-hidden-warning"');
    expect(body).toContain("Allow is disarmed");
  });

  it("renders inline MaviApproval as a read-only status card with Focus in queue and no window keymap listeners", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: sampleTool,
        root: "/repo",
        queuePosition: 1,
        queueTotal: 3,
        onFocusQueue: () => {},
      },
    });
    expect(body).toContain('data-readonly="true"');
    expect(body).toContain("Queued 1 of 3");
    expect(body).toContain("Focus in queue");

    const inlineSource = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(inlineSource).not.toContain("KEYMAP_ACTION_EVENT");
    expect(inlineSource).not.toContain("window.addEventListener");

    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).not.toContain("IntersectionObserver");
    expect(paneSource).toContain("<MaviReviewDrawer");
  });

  it("removes the Scoped operator grant fallback in PolicyActivity.svelte", () => {
    const policySource = readFileSync(new URL("../PolicyActivity.svelte", import.meta.url), "utf8");
    expect(policySource).not.toContain("Scoped operator grant");
    expect(policySource).toContain("validateGrantReason");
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
