import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviComposer from "./MaviComposer.svelte";
import MaviRail from "./MaviRail.svelte";
import { maviStore } from "../../mavi/store.svelte";
import type { MaviSummary, ThreadState, ToolItem } from "../../mavi/types";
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

describe("MaviRail triage filters, disambiguated grouping, and host telemetry", () => {
  afterEach(() => {
    maviStore.records = [];
    maviStore.summaries = {};
    maviStore.timelines = {};
  });

  it("renders always-visible search, filter chips, disambiguated colliding local roots, and background telemetry", () => {
    const baseSummary: MaviSummary = {
      id: "mavi-1",
      backend: "claude",
      target: { kind: "local", root: "/work/alpha/app" },
      mode: "ask",
      model: null,
      phase: "working",
      conversation_id: null,
      pending: 0,
      turns: 2,
      cost_usd: 0.12,
      touched: [],
      background_tasks: 0,
      started_at_ms: 1,
      last_activity_ms: 2,
      exit: null,
      exit_ok: true,
      last_turn: null,
      context_telemetry: {
        used_tokens: 170_000,
        context_window: 200_000,
        autocompact_threshold: 160_000,
      },
    };
    maviStore.records = [
      {
        key: "k1",
        sessionId: "mavi-1",
        title: "Alpha thread",
        target: { kind: "local", root: "/work/alpha/app" },
        mode: "ask",
        model: null,
        conversationId: null,
        createdAt: 1,
        lastActivityAt: 20,
        seenAt: 1,
        movedToTerminalAt: null,
      },
      {
        key: "k2",
        sessionId: "mavi-2",
        title: "Beta thread",
        target: { kind: "local", root: "/work/beta/app" },
        mode: "ask",
        model: null,
        conversationId: null,
        createdAt: 1,
        lastActivityAt: 10,
        seenAt: 1,
        movedToTerminalAt: null,
      },
    ];
    maviStore.summaries = {
      "mavi-1": baseSummary,
      "mavi-2": {
        ...baseSummary,
        id: "mavi-2",
        target: { kind: "local", root: "/work/beta/app" },
        context_telemetry: { rate_limit_status: "allowed_warning" },
      },
    };
    // Background threads have no open timelines; rail must still render host telemetry.
    maviStore.timelines = {};

    const { body } = render(MaviRail, {
      props: {
        onNew: () => {},
        onOpen: () => {},
      },
    });
    expect(body).toContain('aria-label="Filter threads"');
    expect(body).toContain('data-testid="mavi-rail-filters"');
    expect(body).toContain("All");
    expect(body).toContain("Needs you");
    expect(body).toContain("Working");
    expect(body).toContain("Failed");
    expect(body).toContain("High context");
    expect(body).toContain("alpha/app");
    expect(body).toContain("beta/app");
    expect(body).toContain("106% ctx");
    expect(body).toContain("Limit warn");
  });
});

describe("MaviComposer expandable queue drawer", () => {
  it("renders the expandable queue drawer toggle and steer action", () => {
    const { body } = render(MaviComposer, {
      props: {
        draft: "",
        attachments: [],
        queue: ["Check the migration script carefully before applying"],
        queuedAttachments: [[]],
        working: true,
        pendingApprovals: 0,
        onDraft: () => {},
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onUpdateQueue: () => {},
        onMoveQueue: () => {},
        onSteerQueue: async () => {},
        onReviewApproval: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-queue-drawer"');
    expect(body).toContain('data-testid="mavi-queue-toggle"');
    expect(body).toContain('data-testid="mavi-queue-steer"');
    expect(body).toContain("Queued (1)");
  });
});
