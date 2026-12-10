import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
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

describe("Mavi supervision UI controls", () => {
  it("renders MaviRail search, status chips, and disambiguated local groups with fewer than 6 threads", async () => {
    const { maviStore } = await import("../../mavi/store.svelte");
    const prevRecords = maviStore.records;
    try {
      maviStore.records = [
        {
          key: "t-a",
          sessionId: null,
          title: "Frontend fix",
          target: { kind: "local", root: "/work/alpha/app" },
          mode: "ask",
          model: null,
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 100,
          seenAt: 100,
          movedToTerminalAt: null,
        },
        {
          key: "t-b",
          sessionId: null,
          title: "Backend fix",
          target: { kind: "local", root: "/work/beta/app" },
          mode: "ask",
          model: null,
          conversationId: null,
          createdAt: 2,
          lastActivityAt: 200,
          seenAt: 200,
          movedToTerminalAt: null,
        },
      ];
      const { body } = render(MaviRail, {
        props: {
          onNew: () => {},
          onOpen: () => {},
        },
      });
      expect(body).toContain('data-testid="mavi-rail-search"');
      expect(body).toContain('data-testid="mavi-rail-filter-all"');
      expect(body).toContain('data-testid="mavi-rail-filter-needs_you"');
      expect(body).toContain('data-testid="mavi-rail-filter-working"');
      expect(body).toContain('data-testid="mavi-rail-filter-failed"');
      expect(body).toContain("alpha/app");
      expect(body).toContain("beta/app");
    } finally {
      maviStore.records = prevRecords;
    }
  });

  it("renders context meter and rate-limit warning in MaviPane header and token totals in MaviTimeline", async () => {
    const { maviStore } = await import("../../mavi/store.svelte");
    const MaviPane = (await import("./MaviPane.svelte")).default;
    const MaviTimeline = (await import("./MaviTimeline.svelte")).default;
    const prevRecords = maviStore.records;
    const prevTimelines = maviStore.timelines;
    const prevSummaries = maviStore.summaries;
    try {
      const thread: ThreadState = {
        items: [
          {
            kind: "turn_end",
            id: "end:1:1",
            turn: 1,
            subtype: "success",
            ok: true,
            interrupted: false,
            durationMs: 4200,
            costUsd: 0.23,
            usage: {
              inputTokens: 10,
              outputTokens: 300,
              cacheReadTokens: 120_000,
              cacheCreationTokens: 20_000,
              totalTokens: 140_310,
            },
            summary: null,
            history: false,
          },
        ],
        turn: 1,
        conversationId: null,
        model: "claude-opus-5-5",
        permissionMode: "ask",
        cwd: "/repo",
        agentVersion: null,
        activity: null,
        costUsd: 0.23,
        contextTokens: 820_000,
        contextWindow: 1_000_000,
        autocompact: {
          enabled: true,
          effectiveWindow: 980_000,
          threshold: 900_000,
          enforced: true,
          source: "model-default",
        },
        usage: {
          inputTokens: 10,
          outputTokens: 300,
          cacheReadTokens: 120_000,
          cacheCreationTokens: 20_000,
          totalTokens: 140_310,
        },
        rateLimit: {
          status: "allowed_warning",
          resetsAt: null,
          rateLimitType: "five_hour",
          message: null,
        },
        backgroundTasks: [],
        lineAt: null,
        turnFiles: {},
        stderr: [],
        ended: null,
        lastSeq: 1,
      };
      maviStore.records = [
        {
          key: "t-ctx",
          sessionId: "mavi-1",
          title: "Telemetry check",
          target: { kind: "local", root: "/repo" },
          mode: "ask",
          model: "claude-opus-5-5",
          conversationId: null,
          createdAt: 1,
          lastActivityAt: 100,
          seenAt: 100,
          movedToTerminalAt: null,
        },
      ];
      maviStore.timelines = { "t-ctx": thread };
      maviStore.summaries = {
        "mavi-1": {
          id: "mavi-1",
          backend: "claude",
          target: { kind: "local", root: "/repo" },
          mode: "ask",
          model: "claude-opus-5-5",
          phase: "idle",
          conversation_id: null,
          pending: 0,
          turns: 1,
          cost_usd: 0.23,
          touched: [],
          background_tasks: 0,
          started_at_ms: 1,
          last_activity_ms: 100,
          exit: null,
          exit_ok: true,
          last_turn: "ok",
        },
      };

      const pane = render(MaviPane, {
        props: {
          paneId: "p1",
          threadKey: "t-ctx",
          focused: true,
          paneCount: 1,
          onFocus: () => {},
          onSplit: () => {},
          onClose: () => {},
          onShowChanges: () => {},
          onToggleChanges: () => {},
          onShowFile: () => {},
          onShowTurn: () => {},
          onOpenCustomize: () => {},
          onRequestEnd: () => {},
        },
      });
      expect(pane.body).toContain('data-testid="mavi-context-meter"');
      expect(pane.body).toContain('data-tone="warn"');
      expect(pane.body).toContain("82%");
      expect(pane.body).toContain('data-testid="mavi-rate-limit-warning"');
      expect(pane.body).toContain("Limit warning");

      const timeline = render(MaviTimeline, {
        props: {
          thread,
          root: "/repo",
          working: false,
          onAnswer: async () => {},
          onShowTurn: () => {},
          onOpenFile: () => {},
        },
      });
      expect(timeline.body).toContain('data-testid="mavi-turn-tokens"');
      expect(timeline.body).toContain("140k tok");
    } finally {
      maviStore.records = prevRecords;
      maviStore.timelines = prevTimelines;
      maviStore.summaries = prevSummaries;
    }
  });

  it("renders inline edit, reorder, and steer controls for queued prompts in MaviComposer", async () => {
    const MaviComposer = (await import("./MaviComposer.svelte")).default;
    const { body } = render(MaviComposer, {
      props: {
        working: true,
        queue: ["First follow-up", "Second follow-up"],
        queuedAttachments: [[], []],
        pendingApprovals: 0,
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onUpdateQueued: () => {},
        onMoveQueued: () => {},
        onSteerQueued: async () => {},
        onReviewApproval: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-queue-expand"');
    expect(body).toContain('data-testid="mavi-queue-move-up"');
    expect(body).toContain('data-testid="mavi-queue-move-down"');
    expect(body).toContain('data-testid="mavi-queue-steer"');
    expect(body).toContain("Steer now");
  });
});
