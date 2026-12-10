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

  it("removes silent 2000-char payload truncation and gates Allow on hidden or high-risk payloads", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).not.toContain(".slice(0, 2000)");
    expect(source).toContain("data-payload-inspector");
    expect(source).toContain("mavi-secondary-confirm");

    const longCommand = `echo ${"a".repeat(2500)} && echo done`;
    const longTool: ToolItem = {
      ...sampleTool,
      id: "tool-long",
      input: { command: longCommand },
      approval: {
        requestId: "req-long",
        state: "open",
        reason: null,
        canonical: {
          toolName: "Bash",
          command: longCommand,
          argv: ["sh", "-c", longCommand],
          filePath: null,
          riskVerdict: {
            status: "allowed",
            checked: true,
            target: longCommand,
            rule: "",
            severity: "",
            reason: "",
            detail: "",
            detailCode: "",
            highRisk: false,
            blocks: false,
          },
          totalBytes: longCommand.length + 20,
          redacted: false,
        },
      },
    };
    const { body: longBody } = render(MaviApproval, {
      props: { tool: longTool, root: "/repo", onAnswer: async () => {} },
    });
    expect(longBody).toContain("echo done");
    expect(longBody).toContain('data-requires-inspection="false"');

    const riskyTool: ToolItem = {
      ...sampleTool,
      id: "tool-risky",
      input: { command: "git push --force origin main" },
      approval: {
        requestId: "req-risky",
        state: "open",
        reason: null,
        canonical: {
          toolName: "Bash",
          command: "git push --force origin main",
          argv: ["git", "push", "--force", "origin", "main"],
          filePath: null,
          riskVerdict: {
            status: "warned",
            checked: true,
            target: "git push --force origin main",
            rule: "git-force-push",
            severity: "high",
            reason: "Force push rewrites remote history",
            detail: "",
            detailCode: "",
            highRisk: true,
            blocks: false,
          },
          totalBytes: 256,
          redacted: false,
        },
      },
    };
    const { body: riskyBody } = render(MaviApproval, {
      props: {
        tool: riskyTool,
        root: "/repo",
        onAnswer: async () => {},
        onInspect: async () => ({
          requestId: "req-risky",
          toolName: "Bash",
          offset: 0,
          limit: 16384,
          totalBytes: 256,
          nextOffset: null,
          hasMore: false,
          redacted: false,
          redactedSpans: 0,
          chunk: '{"command":"git push --force origin main"}',
          riskVerdict: riskyTool.approval!.canonical!.riskVerdict,
        }),
      },
    });
    expect(riskyBody).toContain('data-requires-inspection="true"');
    expect(riskyBody).toContain("Policy warning");
    expect(riskyBody).toContain("Force push rewrites remote history");
    expect(riskyBody).toContain("Inspect full payload");
    expect(riskyBody).toContain("Inspection required before Allow is enabled.");
    expect(riskyBody).toMatch(/<button[^>]*data-allow-btn=""[^>]*disabled/);

    const hiddenTool: ToolItem = {
      ...sampleTool,
      id: "tool-hidden",
      name: "Write",
      input: {},
      approval: {
        requestId: "req-hidden",
        state: "open",
        reason: null,
        hiddenBytes: 1_250_000,
        canonical: {
          toolName: "Write",
          command: null,
          argv: null,
          filePath: "big.bin",
          riskVerdict: {
            status: "allowed",
            checked: true,
            target: "big.bin",
            rule: "",
            severity: "",
            reason: "",
            detail: "",
            detailCode: "",
            highRisk: false,
            blocks: false,
          },
          totalBytes: 1_250_000,
          redacted: true,
          hiddenReason: "too_large",
        },
      },
    };
    const { body: hiddenBody } = render(MaviApproval, {
      props: {
        tool: hiddenTool,
        root: "/repo",
        onAnswer: async () => {},
        onInspect: async () => ({
          requestId: "req-hidden",
          toolName: "Write",
          offset: 0,
          limit: 16384,
          totalBytes: 1_250_000,
          nextOffset: 16384,
          hasMore: true,
          redacted: true,
          redactedSpans: 1,
          chunk: '{"content":"[REDACTED]"}',
          riskVerdict: hiddenTool.approval!.canonical!.riskVerdict,
        }),
      },
    });
    expect(hiddenBody).toContain('data-requires-inspection="true"');
    expect(hiddenBody).toContain("Inspect full payload");
    expect(hiddenBody).toContain("data-redacted-badge");
    expect(hiddenBody).toContain("data-hidden-payload");
    expect(hiddenBody).toMatch(/<button[^>]*data-allow-btn=""[^>]*disabled/);
    expect(source).toContain("allowLocked");
    expect(source).toContain("data-secondary-confirm-wrap");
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
