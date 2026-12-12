import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviComposer from "./MaviComposer.svelte";
import MaviQuestion from "./MaviQuestion.svelte";
import MaviRail from "./MaviRail.svelte";
import {
  APPROVAL_QUIET_MS,
  REQUEST_CARD_SELECTOR,
  createApprovalGuard,
  dispatchPaneKeymapAction,
  findTargetRequestCard,
  formatWaitDuration,
  isAllowDisarmed,
  isPaneInteractive,
  isScrolledToEnd,
  isTextEntryTarget,
  isVerticallyScrollable,
  resolveQuestionKeyAction,
  severityTone,
  validateCapabilityGrantForm,
  type PaneElementLike,
  type RequestCardElementLike,
} from "../../mavi/approvalGuard";
import { applyLine, emptyThread } from "../../mavi/reduce";
import { maviStore } from "../../mavi/store.svelte";
import { classifyRailKeyAction } from "../../mavi/triageJump";
import type { MaviSummary, ThreadState, ToolItem } from "../../mavi/types";
import { fallbackHostPlatform, type HostOS } from "../../platform";
import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
import { resetHostPlatformForTests } from "../../stores/platformStore";

/** Whether the rendered Allow button (`data-testid="mavi-approval-allow"`) carries `disabled`. */
function allowButtonDisabled(body: string): boolean {
  const tag = body.match(/<button[^>]*data-testid="mavi-approval-allow"[^>]*>/)?.[0];
  if (!tag) throw new Error("Allow button not rendered");
  return /\sdisabled(?=[\s=>])/.test(tag);
}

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
    expect(source).toContain("if (!denying && allowDisarmed) return;");
    expect(source).toContain('if (decision === "allow" && allowDisarmed) return;');
    expect(source).toContain("previewTruncated: isTruncated,");
  });

  it("disables Allow when hiddenBytes is defined", () => {
    const hiddenTool: ToolItem = {
      ...sampleTool,
      input: {},
      approval: {
        requestId: "req-hidden",
        state: "open",
        reason: null,
        hiddenBytes: 1_500_000,
      },
    };
    const { body } = render(MaviApproval, {
      props: {
        tool: hiddenTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("data-hidden-bytes-warning");
    expect(allowButtonDisabled(body)).toBe(true);
  });

  it("disables Allow and renders a truncation notice when fallback JSON exceeds 2,000 characters", () => {
    const largeTool: ToolItem = {
      ...sampleTool,
      name: "CustomTool",
      input: { payload: "x".repeat(2500) },
      approval: {
        requestId: "req-large",
        state: "open",
        reason: null,
      },
    };
    const { body } = render(MaviApproval, {
      props: {
        tool: largeTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("data-truncated-payload-note");
    expect(allowButtonDisabled(body)).toBe(true);

    const smallTool: ToolItem = {
      ...largeTool,
      input: { payload: "short" },
    };
    const { body: smallBody } = render(MaviApproval, {
      props: {
        tool: smallTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(smallBody).not.toContain("data-truncated-payload-note");
    expect(allowButtonDisabled(smallBody)).toBe(false);
  });

  it("renders translated ACP execute commands in the Bash preview block with Allow enabled", () => {
    const acpExecuteTool: ToolItem = {
      ...sampleTool,
      name: "Bash",
      input: {
        title: "Run tests",
        command: "cargo test --lib",
        raw_input: { cmd: "cargo test --lib" },
        options: [],
      },
      approval: {
        requestId: "req-acp-exec",
        state: "open",
        reason: null,
      },
    };
    const { body } = render(MaviApproval, {
      props: {
        tool: acpExecuteTool,
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("cargo test --lib");
    expect(body).not.toContain("data-truncated-payload-note");
    expect(allowButtonDisabled(body)).toBe(false);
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
      rateLimit: null,
      wait: null,
      turnStartedAt: null,
      lastEventAt: null,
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
    expect(body).toContain('data-testid="embedded-diff-viewer"');
    expect(body).toContain("Open in Explorer");
    expect(body).toContain("Open in Diff");
    expect(body).toContain("Open in editor");

    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("let canOpen = $derived(Boolean(root));");
    expect(source).not.toContain("root === $currentRepoPath");
    expect(source).toContain("openInPreferredEditor(root, change.path, { line })");
    expect(source).not.toContain("MaviHunks");

    // SSH remote threads display an explicit read-only HEAD fallback indicator
    const remoteRender = render(MaviChanges, {
      props: {
        thread,
        root: null,
        sessionId: "sess-ssh",
        remote: true,
        focus: "src/app.ts",
        onHide: () => {},
      },
    });
    expect(remoteRender.body).toContain('data-testid="mavi-ssh-head-fallback-indicator"');
  });

  it("preserves compact preview in MaviApproval with an action to open the full diff", () => {
    const editTool: ToolItem = {
      kind: "tool",
      id: "tool-edit-1",
      turn: 1,
      name: "Edit",
      input: {
        file_path: "/repo/src/main.ts",
        old_string: "const x = 1;",
        new_string: "const x = 2;",
      },
      partialInput: "",
      status: "running",
      result: "",
      patch: null,
      parentId: null,
      approval: {
        requestId: "req-edit-1",
        state: "open",
        reason: null,
      },
      background: false,
      startedAt: null,
    };

    const { body } = render(MaviApproval, {
      props: {
        tool: editTool,
        root: "/repo",
        onAnswer: async () => {},
        onOpenFile: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-approval-open-full-diff"');
    expect(body).toContain("Open full diff");
  });
});

function makeMockCard(
  requestId: string,
  opts?: { handle?: boolean; containsTarget?: unknown },
): { card: RequestCardElementLike; received: string[] } {
  const received: string[] = [];
  const card: RequestCardElementLike = {
    dataset: { request: requestId },
    contains: (node) => node === opts?.containsTarget,
    dispatchEvent(event: Event) {
      const action = (event as CustomEvent<{ action?: string }>).detail?.action ?? "";
      received.push(action);
      if (opts?.handle !== false) event.preventDefault();
      return !event.defaultPrevented;
    },
  };
  return { card, received };
}

function makeMockPane(
  cards: RequestCardElementLike[],
  opts?: { inert?: boolean; hidden?: boolean },
): PaneElementLike {
  return {
    offsetParent: opts?.hidden ? null : {},
    closest: (selector: string) => (selector === "[inert]" && opts?.inert ? {} : null),
    querySelectorAll: (selector: string) => (selector === REQUEST_CARD_SELECTOR ? cards : []),
  };
}

describe("Pane-scoped approval dispatch and inert isolation", () => {
  it("routes mavi.approve and mavi.deny only to the focused, visible, non-inert pane with an on-screen card", () => {
    const c1 = makeMockCard("req-pane-1");
    const c2 = makeMockCard("req-pane-2");
    const pane1 = makeMockPane([c1.card]);
    const pane2 = makeMockPane([c2.card]);
    const onScreen1 = new Set(["req-pane-1"]);
    const onScreen2 = new Set(["req-pane-2"]);

    const approveEvt = new CustomEvent(KEYMAP_ACTION_EVENT, {
      detail: { action: "mavi.approve" },
      cancelable: true,
    });
    expect(dispatchPaneKeymapAction(pane1, false, onScreen1, approveEvt)).toBe(false);
    expect(c1.received).toEqual([]);
    expect(approveEvt.defaultPrevented).toBe(false);

    expect(dispatchPaneKeymapAction(pane2, true, onScreen2, approveEvt)).toBe(true);
    expect(c2.received).toEqual(["mavi.approve"]);
    expect(approveEvt.defaultPrevented).toBe(true);

    // Already prevented events are ignored by subsequent panes.
    expect(dispatchPaneKeymapAction(pane1, true, onScreen1, approveEvt)).toBe(false);
    expect(c1.received).toEqual([]);
  });

  it("suppresses shortcuts when pane is inside an [inert] ancestor, hidden, or card is off screen", () => {
    const c1 = makeMockCard("req-1");
    const inertPane = makeMockPane([c1.card], { inert: true });
    const hiddenPane = makeMockPane([c1.card], { hidden: true });
    const livePane = makeMockPane([c1.card]);

    expect(isPaneInteractive(inertPane, true)).toBe(false);
    expect(isPaneInteractive(hiddenPane, true)).toBe(false);
    expect(isPaneInteractive(null, true)).toBe(false);
    expect(isPaneInteractive(livePane, false)).toBe(false);
    expect(isPaneInteractive(livePane, true)).toBe(true);

    const denyInert = new CustomEvent(KEYMAP_ACTION_EVENT, {
      detail: { action: "mavi.deny" },
      cancelable: true,
    });
    expect(dispatchPaneKeymapAction(inertPane, true, new Set(["req-1"]), denyInert)).toBe(false);
    expect(c1.received).toEqual([]);

    const denyOffScreen = new CustomEvent(KEYMAP_ACTION_EVENT, {
      detail: { action: "mavi.deny" },
      cancelable: true,
    });
    expect(dispatchPaneKeymapAction(livePane, true, new Set(), denyOffScreen)).toBe(false);
    expect(c1.received).toEqual([]);

    // Non-approval actions are ignored.
    const otherEvt = new CustomEvent(KEYMAP_ACTION_EVENT, {
      detail: { action: "diff.next_file" },
      cancelable: true,
    });
    expect(dispatchPaneKeymapAction(livePane, true, new Set(["req-1"]), otherEvt)).toBe(false);

    // Unhandled card event returns false without preventing the outer event.
    const unhandled = makeMockCard("req-u", { handle: false });
    const unhandledPane = makeMockPane([unhandled.card]);
    const unhandledEvt = new CustomEvent(KEYMAP_ACTION_EVENT, {
      detail: { action: "mavi.approve" },
      cancelable: true,
    });
    expect(dispatchPaneKeymapAction(unhandledPane, true, new Set(["req-u"]), unhandledEvt)).toBe(false);
    expect(unhandledEvt.defaultPrevented).toBe(false);
  });

  it("prefers the on-screen card containing document.activeElement over earlier cards", () => {
    const innerEl = { id: "focused-child" };
    const c1 = makeMockCard("req-1");
    const c2 = makeMockCard("req-2", { containsTarget: innerEl });
    const pane = makeMockPane([c1.card, c2.card]);
    const onScreen = new Set(["req-1", "req-2"]);

    expect(findTargetRequestCard(pane, onScreen, innerEl)).toBe(c2.card);
    expect(findTargetRequestCard(pane, onScreen, null)).toBe(c1.card);
  });

  it("removes global window listener from MaviApproval and routes through MaviPane", () => {
    const approvalSource = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(approvalSource).not.toContain("window.addEventListener(KEYMAP_ACTION_EVENT");
    expect(approvalSource).toContain("el.addEventListener(KEYMAP_ACTION_EVENT");
    expect(paneSource).toContain("dispatchPaneKeymapAction");
  });
});

describe("approvalGuard 400 ms quiet activation gate", () => {
  it("drops early keystrokes, resets the timer on early input, and arms after 400 ms of quiet", () => {
    let now = 1_000;
    const guard = createApprovalGuard(() => now);

    // Before first paint, nothing is admitted.
    expect(guard.isArmed()).toBe(false);
    expect(guard.admit()).toBe(false);

    guard.markPainted();
    // Repeated markPainted while painted does not reset the timer.
    now = 1_200;
    guard.markPainted();
    expect(guard.isArmed()).toBe(false);

    // Early input at 200 ms is dropped and restarts the 400 ms window from t=1200.
    expect(guard.admit()).toBe(false);
    now = 1_599;
    expect(guard.isArmed()).toBe(false);
    expect(guard.admit()).toBe(false); // restarts again from t=1599

    now = 1_599 + APPROVAL_QUIET_MS;
    expect(guard.isArmed()).toBe(true);
    expect(guard.admit()).toBe(true);
    // Once armed, stays armed.
    expect(guard.isArmed()).toBe(true);
    expect(guard.admit()).toBe(true);
  });

  it("resets on pane leave and drops the first keystroke on pane re-entry", () => {
    let now = 5_000;
    const guard = createApprovalGuard(() => now);
    guard.markPainted();
    now += APPROVAL_QUIET_MS;
    expect(guard.admit()).toBe(true);

    // Leave pane (idempotent if called twice).
    guard.leave();
    guard.leave();
    expect(guard.isArmed()).toBe(false);

    // Re-enter pane: even after 400 ms, first keystroke after return is dropped and restarts quiet window.
    guard.markPainted();
    now += APPROVAL_QUIET_MS + 100;
    expect(guard.isArmed()).toBe(false);
    expect(guard.admit()).toBe(false);

    // 399 ms later still blocked; 400 ms later armed.
    now += APPROVAL_QUIET_MS - 1;
    expect(guard.admit()).toBe(false);
    now += APPROVAL_QUIET_MS;
    expect(guard.admit()).toBe(true);

    // Default Date.now() clock works without custom clock injection.
    const defaultGuard = createApprovalGuard();
    defaultGuard.markPainted();
    expect(defaultGuard.admit()).toBe(false);
  });
});

describe("Allow disarm, safe deny default, and header metadata", () => {
  it("disarms Allow when hiddenBytes is set or scrollable preview is unread", () => {
    expect(isAllowDisarmed({ hiddenBytes: 64_000, subjectScrollable: false, subjectReadToEnd: true })).toBe(true);
    expect(isAllowDisarmed({ previewTruncated: true, subjectScrollable: false, subjectReadToEnd: true })).toBe(true);
    expect(isAllowDisarmed({ previewTruncated: false, subjectScrollable: false, subjectReadToEnd: true })).toBe(false);
    expect(isAllowDisarmed({ subjectScrollable: true, subjectReadToEnd: false })).toBe(true);
    expect(isAllowDisarmed({ subjectScrollable: true, subjectReadToEnd: true })).toBe(false);
    expect(isAllowDisarmed({ subjectScrollable: false, subjectReadToEnd: false })).toBe(false);

    expect(isVerticallyScrollable({ scrollTop: 0, clientHeight: 200, scrollHeight: 200 })).toBe(false);
    expect(isVerticallyScrollable({ scrollTop: 0, clientHeight: 200, scrollHeight: 400 })).toBe(true);
    expect(isScrolledToEnd({ scrollTop: 0, clientHeight: 200, scrollHeight: 200 })).toBe(true);
    expect(isScrolledToEnd({ scrollTop: 100, clientHeight: 200, scrollHeight: 400 })).toBe(false);
    expect(isScrolledToEnd({ scrollTop: 196, clientHeight: 200, scrollHeight: 400 })).toBe(true);
  });

  it("renders Deny before Allow, disables Allow on hiddenBytes, and displays metadata in MaviApproval header", () => {
    const hiddenTool: ToolItem = {
      kind: "tool",
      id: "tool-hidden",
      turn: 1,
      name: "Bash",
      input: {},
      partialInput: "",
      status: "running",
      result: "",
      patch: null,
      parentId: null,
      approval: {
        requestId: "req-hidden",
        state: "open",
        reason: "Large payload",
        hiddenBytes: 128_000,
        ruleId: "shell.oversized",
        severity: "high",
        requestedAtMs: Date.now() - 12_000,
      },
      background: false,
      startedAt: null,
    };

    const { body } = render(MaviApproval, {
      props: {
        tool: hiddenTool,
        root: "/repo",
        queuePosition: 2,
        queueTotal: 3,
        onAnswer: async () => {},
      },
    });

    expect(body).toContain('data-mavi-request-card="approval"');
    expect(body).toContain('data-request="req-hidden"');
    expect(body).toContain('data-rule-id="shell.oversized"');
    expect(body).toContain('data-severity="high"');
    expect(body).toContain("2 of 3");
    expect(body).toContain("data-wait-duration");
    expect(body).toContain("data-hidden-bytes-warning");

    // Deny appears before Allow (safe default) and Allow is disabled.
    const denyIdx = body.indexOf('data-testid="mavi-approval-deny"');
    const allowIdx = body.indexOf('data-testid="mavi-approval-allow"');
    expect(denyIdx).toBeGreaterThan(-1);
    expect(allowIdx).toBeGreaterThan(denyIdx);
    const allowBtn = body.slice(allowIdx - 120, allowIdx + 120);
    expect(allowBtn).toContain("disabled");
  });

  it("parses optional rule_id, severity, and requested_at_ms in reduce.ts with graceful fallback", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "req-meta",
        request: {
          subtype: "can_use_tool",
          tool_use_id: "tu-1",
          tool_name: "Bash",
          input: { command: "rm -rf /tmp/demo" },
          rule_id: "shell.rm_rf",
          severity: "critical",
          requested_at_ms: 1_700_000_000_000,
        },
      }),
      1,
      1_700_000_000_500,
    );
    const tool = state.items.find((i): i is ToolItem => i.kind === "tool");
    expect(tool?.approval?.ruleId).toBe("shell.rm_rf");
    expect(tool?.approval?.severity).toBe("critical");
    expect(tool?.approval?.requestedAtMs).toBe(1_700_000_000_000);

    expect(severityTone("critical")).toBe("danger");
    expect(severityTone("medium")).toBe("warn");
    expect(severityTone("low")).toBe("info");
    expect(severityTone(undefined)).toBe("neutral");

    expect(formatWaitDuration(null, 10_000)).toBe("");
    expect(formatWaitDuration(10_000, 15_000)).toBe("5s");
    expect(formatWaitDuration(0, 125_000)).toBe("2m 5s");
    expect(formatWaitDuration(0, 3_660_000)).toBe("1h 1m");
  });
});

describe("MaviQuestion keyboard triage and Review banner unification", () => {
  const sampleQuestionTool: ToolItem = {
    kind: "tool",
    id: "q-1",
    turn: 1,
    name: "AskUserQuestion",
    input: {
      questions: [
        {
          header: "Deploy",
          question: "Which environments should be updated?",
          multiSelect: true,
          options: [
            { label: "Staging", description: "Pre-prod" },
            { label: "Canary", description: "5% traffic" },
            { label: "Prod", description: "All traffic" },
          ],
        },
      ],
    },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-q-1",
      state: "open",
      reason: null,
      ruleId: "ask.deploy",
      severity: "medium",
      requestedAtMs: Date.now() - 8_000,
    },
    background: false,
    startedAt: null,
  };

  it("renders open MaviQuestion with shared request card marker, metadata, and digit keycaps, and omits marker when closed", () => {
    const openRender = render(MaviQuestion, {
      props: {
        tool: sampleQuestionTool,
        queuePosition: 1,
        queueTotal: 2,
        onSubmit: async () => {},
        onDecline: async () => {},
      },
    });
    expect(openRender.body).toContain('data-mavi-request-card="question"');
    expect(openRender.body).toContain('data-request="req-q-1"');
    expect(openRender.body).toContain('data-rule-id="ask.deploy"');
    expect(openRender.body).toContain('data-severity="medium"');
    expect(openRender.body).toContain("1 of 2");
    expect(openRender.body).toContain("data-wait-duration");
    expect(openRender.body).toContain(">1</span>");
    expect(openRender.body).toContain(">2</span>");
    expect(openRender.body).toContain(">Esc</span>");

    const closedTool: ToolItem = {
      ...sampleQuestionTool,
      status: "ok",
      approval: { requestId: "req-q-1", state: "allowed", reason: null },
    };
    const closedRender = render(MaviQuestion, { props: { tool: closedTool } });
    expect(closedRender.body).not.toContain("data-mavi-request-card");

    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("REQUEST_CARD_SELECTOR");
    expect(paneSource).not.toContain('.mavi-approval[data-request]');
  });

  it("resolves 1-9, Space, Arrows, CmdOrCtrl+Enter, and Esc with quiet gate and text-input guards", () => {
    let now = 0;
    const guard = createApprovalGuard(() => now);
    guard.markPainted();

    const base = {
      metaKey: false,
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      inTextInput: false,
      isButtonOrCheckbox: false,
      optionCount: 3,
      multiSelect: true,
    };

    // Blocked during 400 ms quiet window.
    expect(resolveQuestionKeyAction({ ...base, key: "1" }, guard)).toEqual({ kind: "blocked" });
    expect(resolveQuestionKeyAction({ ...base, key: "Escape" }, guard)).toEqual({ kind: "blocked" });
    expect(resolveQuestionKeyAction({ ...base, key: "Enter", metaKey: true }, guard)).toEqual({ kind: "blocked" });

    // Arm after 400 ms.
    now += APPROVAL_QUIET_MS;
    expect(resolveQuestionKeyAction({ ...base, key: "2" }, guard)).toEqual({ kind: "pick", optionIndex: 1 });
    expect(resolveQuestionKeyAction({ ...base, key: "9" }, guard)).toEqual({ kind: "none" });
    expect(resolveQuestionKeyAction({ ...base, key: " " }, guard)).toEqual({ kind: "toggle_highlighted" });
    expect(resolveQuestionKeyAction({ ...base, key: " ", isButtonOrCheckbox: true }, guard)).toEqual({ kind: "none" });
    expect(resolveQuestionKeyAction({ ...base, key: "ArrowDown" }, guard)).toEqual({ kind: "move_highlight", delta: 1 });
    expect(resolveQuestionKeyAction({ ...base, key: "ArrowUp" }, guard)).toEqual({ kind: "move_highlight", delta: -1 });
    expect(resolveQuestionKeyAction({ ...base, key: "Escape" }, guard)).toEqual({ kind: "decline" });
    expect(resolveQuestionKeyAction({ ...base, key: "Backspace", ctrlKey: true }, guard)).toEqual({ kind: "decline" });
    expect(resolveQuestionKeyAction({ ...base, key: "Enter", ctrlKey: true }, guard)).toEqual({ kind: "submit" });

    // Single-key shortcuts disabled inside text inputs; CmdOrCtrl+Enter still submits.
    expect(resolveQuestionKeyAction({ ...base, key: "1", inTextInput: true }, guard)).toEqual({ kind: "none" });
    expect(resolveQuestionKeyAction({ ...base, key: " ", inTextInput: true }, guard)).toEqual({ kind: "none" });
    expect(resolveQuestionKeyAction({ ...base, key: "Escape", inTextInput: true }, guard)).toEqual({ kind: "none" });
    expect(resolveQuestionKeyAction({ ...base, key: "Enter", metaKey: true, inTextInput: true }, guard)).toEqual({
      kind: "submit",
    });

    expect(isTextEntryTarget(null)).toBe(false);
    expect(isTextEntryTarget({ tagName: "BUTTON" } as unknown as EventTarget)).toBe(false);
    expect(isTextEntryTarget({ tagName: "TEXTAREA" } as unknown as EventTarget)).toBe(true);
    expect(isTextEntryTarget({ tagName: "INPUT", type: "text" } as unknown as EventTarget)).toBe(true);
    expect(isTextEntryTarget({ tagName: "INPUT", type: "checkbox" } as unknown as EventTarget)).toBe(false);
    expect(isTextEntryTarget({ tagName: "DIV", isContentEditable: true } as unknown as EventTarget)).toBe(true);
  });
});

describe("PolicyActivity scoped capability grant reason validation", () => {
  it("blocks blank or whitespace-only reasons and removes the fabricated default in PolicyActivity.svelte", () => {
    expect(
      validateCapabilityGrantForm({ reason: "   ", pathGlobs: [], argvPrefixes: ["git push"] }),
    ).toEqual({
      ok: false,
      error: "Provide a non-empty reason for this capability grant.",
    });

    expect(
      validateCapabilityGrantForm({ reason: "Release hotfix", pathGlobs: [], argvPrefixes: [] }),
    ).toEqual({
      ok: false,
      error: "Provide at least one path glob or argv prefix.",
    });

    expect(
      validateCapabilityGrantForm({ reason: "  Release hotfix  ", pathGlobs: [], argvPrefixes: ["git push"] }),
    ).toEqual({
      ok: true,
      reason: "Release hotfix",
    });

    const policySource = readFileSync(new URL("../PolicyActivity.svelte", import.meta.url), "utf8");
    expect(policySource).not.toContain("Scoped operator grant");
    expect(policySource).toContain("validateCapabilityGrantForm");
    expect(policySource).toContain('data-testid="policy-grant-reason-error"');
  });

  it("renders per-turn Restore turn, file-level Stage/Discard, and Commit footer for local turns", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t-edit",
          turn: 1,
          name: "Edit",
          input: {
            file_path: "/repo/src/app.ts",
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
        {
          kind: "turn_end",
          id: "end-1",
          turn: 1,
          subtype: "success",
          ok: true,
          interrupted: false,
          durationMs: 1200,
          costUsd: 0.01,
          summary: null,
          history: false,
        },
      ],
      turn: 1,
      conversationId: null,
      model: null,
      permissionMode: null,
      cwd: "/repo",
      agentVersion: null,
      activity: null,
      rateLimit: null,
      wait: null,
      turnStartedAt: null,
      lastEventAt: null,
      costUsd: 0.01,
      backgroundTasks: [],
      lineAt: null,
      turnFiles: {},
      turnCheckpoints: {
        1: {
          startRef: "refs/gitpulse/turns/repo/001-start",
          endRef: "refs/gitpulse/turns/repo/002-end",
        },
      },
      stderr: [],
      ended: null,
      lastSeq: 2,
    };

    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        threadKey: "thread-1",
        sessionId: "sess-1",
        focus: "src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-restore-turn"');
    expect(body).toContain("Restore turn");
    expect(body).toContain('data-testid="mavi-change-stage"');
    expect(body).toContain('data-testid="mavi-change-discard"');
    expect(body).toContain('data-testid="mavi-changes-commit-footer"');
    expect(body).toContain('data-testid="mavi-commit-input"');
    expect(body).toContain('data-testid="mavi-commit-submit"');

    const changesSource = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(changesSource).toContain("setDiffMaviOrigin(threadKey, root)");
    expect(changesSource).toContain("restoreTurnCheckpoint(root, refName");
    expect(changesSource).toContain('"cmd_undo_op_snapshot"');
    // The index and commit writes go through the store by path (the thread's
    // worktree is often not the open tab): repoStoreOutcome.contract forbids
    // a component from sending a mutating command itself.
    expect(changesSource).toContain("repoStore.stageFileAt(root, path)");
    expect(changesSource).toContain("repoStore.unstageFileAt(root, path)");
    expect(changesSource).toContain("repoStore.discardChangesAt(root, path)");
    expect(changesSource).toContain("repoStore.commitAt(root, message)");
    for (const command of ["cmd_stage_file", "cmd_unstage_file", "cmd_discard_changes", "cmd_commit"]) {
      expect(changesSource).not.toContain(`"${command}"`);
    }

    const diffSource = readFileSync(new URL("../DiffViewer.svelte", import.meta.url), "utf8");
    expect(diffSource).toContain('data-testid="diff-mavi-origin-banner"');
    expect(diffSource).toContain('data-testid="diff-return-to-mavi-thread"');
    expect(diffSource).toContain("sendToMaviThread(activeThread.key, text)");
    expect(diffSource).toContain("composeMaviThread(text)");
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
      reconnecting: false,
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
    expect(body).toContain('aria-label="Filter threads by title or agent"');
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
