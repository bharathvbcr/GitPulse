// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviQuestion from "./MaviQuestion.svelte";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviSessionRulesPopover from "./MaviSessionRulesPopover.svelte";
import type { SessionRule, ThreadState, ToolItem } from "../../mavi/types";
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
      ask: 1,
      state: "open",
      reason: null,
    },
    background: false,
    startedAt: null,
  };

  afterEach(() => resetHostPlatformForTests());

  it("offers no answer for a request the host gave no number, and says why", () => {
    const tool: ToolItem = { ...sampleTool, approval: { requestId: "req-1", state: "open", reason: null } };
    const { body } = render(MaviApproval, { props: { tool, root: "/repo", onAnswer: async () => {} } });
    expect(body).toContain("data-unanswerable");
    expect(body).toContain("Waylode has no record of this request");
    expect(body).not.toContain("Allow");
    expect(body).not.toContain("Deny");
  });

  it("offers no answer for a question the host gave no number", () => {
    const tool: ToolItem = {
      ...sampleTool,
      name: "AskUserQuestion",
      input: { questions: [{ question: "Which?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "a" }] }] },
      approval: { requestId: "req-1", state: "open", reason: null },
    };
    const { body } = render(MaviQuestion, { props: { tool, onSubmit: async () => {}, onDecline: async () => {} } });
    expect(body).toContain("data-unanswerable");
    expect(body).not.toContain("Send answers");
    expect(body).not.toContain("Decline");
  });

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

  it("says what the host's checks found, and nothing before they answer", () => {
    const body = (policy?: { outcome: "passed" | "noted" | "refused"; text: string }) =>
      render(MaviApproval, {
        props: {
          tool: { ...sampleTool, approval: { ...sampleTool.approval!, policy } },
          root: "/repo",
          onAnswer: async () => {},
        },
      }).body;
    expect(body()).not.toContain("data-policy");
    expect(body({ outcome: "passed", text: "" })).toContain("checks did not refuse this");
    const noted = body({ outcome: "noted", text: "It was not checked." });
    expect(noted).toContain("It was not checked.");
    expect(noted).not.toContain("checks did not refuse this");
  });

  it("offers the Allow button but not its shortcut when the input is hidden", () => {
    resetHostPlatformForTests({ ...fallbackHostPlatform(), os: "macos" });
    const { body } = render(MaviApproval, {
      props: {
        tool: { ...sampleTool, approval: { ...sampleTool.approval!, hiddenBytes: 300_000 } },
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    const allow = /<button[^>]*title="Allow[^"]*"[^>]*>/.exec(body)?.[0] ?? "";
    expect(allow).toContain('title="Allow"');
    expect(allow).not.toContain("disabled");
    expect(body).not.toContain("⌘↵");
    expect(body).toContain("⌘⌫");
  });

  it("sends both shortcut routes through the arm delay and the hidden-input check", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    const bodyOf = (name: string) =>
      source.slice(source.indexOf(name), source.indexOf("\n  }\n", source.indexOf(name)));
    for (const name of ["function handleKeydown", "function onKeymapAction"]) {
      expect(bodyOf(name), name).toContain("approveByShortcut();");
      expect(bodyOf(name), name).not.toContain('"allow"');
    }
    const approve = bodyOf("function approveByShortcut");
    expect(approve).toContain("if (!guard.admit(keyHeld)) return;");
    expect(source).toContain('window.addEventListener("keydown", noteHeld, true);');
    expect(approve.indexOf("if (inputHidden)")).toBeGreaterThan(-1);
    expect(approve.indexOf("guard.admit(")).toBeLessThan(approve.indexOf("void answer("));
    // The button is a deliberate press and waits for nothing.
    expect(source).toContain('onclick={() => answer("allow")}');
  });

  it("guards keyboard answers behind Cmd/Ctrl chords in source", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).toContain("const mod = event.metaKey || event.ctrlKey;");
    expect(source).toContain("if (!mod || event.altKey || event.shiftKey) return;");
    expect(source).toContain('void answer(denying ? "deny" : "allow");');
    expect(source).toContain('event.key === "Backspace" || event.key === "Delete"');
  });
});

describe("MaviApproval leaves a covered request unanswered", () => {
  const otherTool = (input: Record<string, unknown>): ToolItem => ({
    kind: "tool",
    id: "tool-2",
    turn: 1,
    name: "mcp__files__search",
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: { requestId: "req-2", state: "open", reason: null },
    background: false,
    startedAt: null,
  });

  it("says when a long tool input is cut and offers the rest", () => {
    const tail = "TAIL-OF-INPUT";
    const { body } = render(MaviApproval, {
      props: { tool: otherTool({ query: "x".repeat(3000) + tail }), root: "/repo", onAnswer: async () => {} },
    });
    expect(body).toContain("data-input-cut");
    expect(body).toContain("Showing the first 2,000 of");
    expect(body).toContain("Show all");
    expect(body).not.toContain(tail);
  });

  it("adds no notice to an input that fits", () => {
    const { body } = render(MaviApproval, {
      props: { tool: otherTool({ query: "short" }), root: "/repo", onAnswer: async () => {} },
    });
    expect(body).toContain("short");
    expect(body).not.toContain("data-input-cut");
  });

  it("does not dispatch the shortcuts while another surface is in front", () => {
    const app = readFileSync(new URL("../../../App.svelte", import.meta.url), "utf8");
    const branch = app.slice(app.indexOf('case "mavi.approve":'), app.indexOf('case "diff.next_file":'));
    const dispatch = branch.indexOf("dispatchKeymapSurfaceAction(action)");
    for (const condition of ['$interfaceStore.globalSurface === "repository"', '$repoStore.activeTab === "mavi"', "!viewCoveredByTerminal"]) {
      expect(branch.indexOf(condition), condition).toBeGreaterThan(-1);
      expect(branch.indexOf(condition), condition).toBeLessThan(dispatch);
    }
  });

  it("checks that nothing covers the card before either shortcut route answers", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    for (const name of ["function handleKeydown", "function onKeymapAction"]) {
      const handler = source.slice(source.indexOf(name), source.indexOf("\n  }\n", source.indexOf(name)));
      const guard = handler.indexOf("reachesReader(sectionEl)");
      expect(guard, name).toBeGreaterThan(-1);
      expect(guard, name).toBeLessThan(handler.indexOf("void answer("));
    }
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
    expect(body).toContain('aria-label="Manvi threads"');

    const source = readFileSync(new URL("./MaviRail.svelte", import.meta.url), "utf8");
    expect(source).toContain("stepRailThreadKey");
    expect(source).toContain('"mavi.rail_next_thread"');
    expect(source).toContain('"mavi.rail_prev_thread"');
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
      slashCommands: [],
      terminalSlashCommands: [],
      skills: [],
      plugins: [],
      mcpServers: [],
      activity: null,
      compacting: false,
      usageLimit: null,
      turnStartedAt: null,
      costUsd: 0,
      backgroundTasks: [],
      plan: [],
      sessionRules: [],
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

  it("lets the diff it opens send review comments back to the thread", () => {
    const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
    expect(read("./MaviView.svelte")).toContain("threadKey={record.key}");
    const changes = read("./MaviChanges.svelte");
    const open = changes.slice(changes.indexOf("async function openInDiff"));
    expect(open.indexOf("maviStore.diffOrigin = { key: threadKey, root }")).toBeGreaterThan(-1);
    const diff = read("../DiffViewer.svelte");
    expect(diff).toContain('data-testid="diff-send-review-comments-thread"');
    expect(diff).toContain("maviSummary.diffThread($currentRepoPath)");
    // The way to a new thread stays beside it.
    expect(diff).toContain('data-testid="diff-send-review-comments-mavi"');
  });
});

describe("MaviApproval session rule preview and MaviSessionRulesPopover", () => {
  const previewTool: ToolItem = {
    kind: "tool",
    id: "tool-rule-1",
    turn: 1,
    name: "Bash",
    input: { command: "cargo test mavi::session" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-rule-1",
      ask: 1,
      state: "open",
      reason: null,
      rulePreview: {
        tool: "Bash",
        kind: "bash_prefix",
        pattern: "cargo test",
        label: "Allow `cargo test` with ordinary options in this workspace",
      },
    },
    background: false,
    startedAt: null,
  };

  it("renders rule preview and Allow matching in session button when rulePreview is present", () => {
    const { body } = render(MaviApproval, {
      props: { tool: previewTool, root: "/repo", onAnswer: async () => {} },
    });
    expect(body).toContain("data-rule-preview");
    expect(body).toContain("Allow `cargo test` with ordinary options in this workspace");
    expect(body).toContain("Bash: cargo test");
    expect(body).toContain("data-allow-session");
    expect(body).toContain("Allow matching in session");
  });

  it("hides rule preview and Allow matching in session when input is hidden", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: { ...previewTool, approval: { ...previewTool.approval!, hiddenBytes: 400_000 } },
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).not.toContain("data-rule-preview");
    expect(body).not.toContain("data-allow-session");
    expect(body).not.toContain("Allow matching in session");
  });

  it("wires Allow matching in session button to allow_session decision in source", () => {
    const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    expect(source).toContain('onclick={() => answer("allow_session")}');
  });

  it("renders active session rules count chip and revoke controls in MaviSessionRulesPopover", () => {
    const rules: SessionRule[] = [
      {
        id: "rule-1",
        tool: "Bash",
        kind: "bash_prefix",
        pattern: "cargo test",
        label: "Allow `cargo test` with ordinary options in this workspace",
      },
      {
        id: "rule-2",
        tool: "Edit",
        kind: "path_prefix",
        pattern: "src/lib/mavi/",
        label: "Allow Edit under src/lib/mavi/",
      },
    ];
    const { body } = render(MaviSessionRulesPopover, {
      props: {
        rules,
        open: true,
        onRevoke: async () => {},
        onClearAll: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-session-rules-btn"');
    expect(body).toContain("Session rules (2)");
    expect(body).toContain('data-revoke-rule="rule-1"');
    expect(body).toContain('data-revoke-rule="rule-2"');
    expect(body).toContain('data-testid="mavi-clear-rules-btn"');
    expect(body).toContain("Allow Edit under src/lib/mavi/");
  });
});
