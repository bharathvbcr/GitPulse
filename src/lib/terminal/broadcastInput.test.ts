import { describe, expect, it } from "vitest";
import { PASTE_END, PASTE_START, planInsert } from "./pasteGuard";
import type { SplitNode } from "./splitTree";
import type { TabKind, TerminalTab } from "./tabs";
import {
  dispatchBroadcastSignal,
  dispatchBroadcastText,
  formatBroadcastFeedback,
  pruneExcludedBroadcastIds,
  resolveBroadcastState,
  toggleBroadcastPaneSelection,
  type BroadcastTargetSession,
} from "./broadcastInput";

function makeTab(id: string, launcher: TabKind = "shell", name?: string): TerminalTab {
  return {
    id,
    launcher,
    title: null,
    name,
    userNamed: Boolean(name),
  };
}

let branchSeq = 0;
function makeSplit(a: SplitNode, b: SplitNode, direction: "row" | "col" = "row"): SplitNode {
  return { kind: "branch", id: `b-${++branchSeq}`, direction, ratio: 0.5, a, b };
}

function leaf(paneId: string): SplitNode {
  return { kind: "leaf", paneId };
}

interface MockPaneHarness {
  session: BroadcastTargetSession;
  pasted: string[];
  typed: string[];
  raw: string[];
}

/**
 * Mirrors `TerminalSession.insertChecked` + `sendRawInput` using the real
 * `planInsert` guard and per-pane `bracketedPasteMode` state.
 */
function createMockSession(opts: {
  bracketedPasteMode: boolean;
  launcher?: TabKind;
  exited?: boolean;
}): MockPaneHarness {
  const pasted: string[] = [];
  const typed: string[] = [];
  const raw: string[] = [];
  const shell = (opts.launcher ?? "shell") === "shell";

  const session: BroadcastTargetSession = {
    insertChecked(text: string) {
      if (!text) return "There is nothing to insert.";
      if (opts.exited) return "That session has ended.";
      const plan = planInsert(text, { bracketed: opts.bracketedPasteMode, shell });
      if (plan.kind === "refuse") return plan.reason;
      if (plan.kind === "paste") {
        // Real xterm wraps in ESC[200~...ESC[201~ only when bracketedPasteMode is on.
        const wire = opts.bracketedPasteMode ? `${PASTE_START}${plan.text}${PASTE_END}` : plan.text;
        pasted.push(wire);
      } else {
        typed.push(plan.text);
      }
      return null;
    },
    sendRawInput(data: string) {
      if (opts.exited) return false;
      raw.push(data);
      return true;
    },
  };

  return { session, pasted, typed, raw };
}

describe("broadcastInput target resolution", () => {
  const tabs: TerminalTab[] = [
    makeTab("shell-1", "shell", "Shell 1"),
    makeTab("shell-2", "shell", "Shell 2"),
    makeTab("agent-1", "claude", "Claude"),
    makeTab("file-1", "file", "README.md"),
    makeTab("browser-1", "browser", "Preview"),
    makeTab("bg-tab", "shell", "Background Shell"),
    makeTab("floating-tab", "shell", "Floating Shell"),
  ];

  const splitRoot: SplitNode = makeSplit(
    makeSplit(leaf("shell-1"), leaf("shell-2")),
    makeSplit(leaf("agent-1"), makeSplit(leaf("file-1"), leaf("browser-1"))),
  );

  it("includes only visible split terminal panes and excludes file, browser, background, and floating panes", () => {
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: null,
      tabs,
      excludedIds: new Set(),
    });

    expect(state.canBroadcast).toBe(true);
    expect(state.pausedForZoom).toBe(false);
    expect(state.eligibleCount).toBe(3);
    expect(state.visibleTerminalIds).toEqual(["shell-1", "shell-2", "agent-1"]);
    expect(state.hiddenTerminalIds).toEqual([]);
    expect(state.dispatchTargetIds).toEqual(["shell-1", "shell-2", "agent-1"]);
    expect(state.panes.map((p) => p.id)).toEqual(["shell-1", "shell-2", "agent-1"]);
  });

  it("allows excluding an individual split pane such as an active AI agent", () => {
    const excluded = toggleBroadcastPaneSelection(new Set(), "agent-1");
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: null,
      tabs,
      excludedIds: excluded,
    });

    expect(state.dispatchTargetIds).toEqual(["shell-1", "shell-2"]);
    expect(state.panes.find((p) => p.id === "agent-1")?.selected).toBe(false);
    expect(state.panes.find((p) => p.id === "shell-1")?.selected).toBe(true);
    expect(state.panes.find((p) => p.id === "shell-2")?.selected).toBe(true);
  });

  it("excludes all hidden siblings and pauses dispatch immediately when a pane is zoomed", () => {
    const state = resolveBroadcastState({
      splitRoot,
      activeId: "shell-1",
      zoomedPaneId: "shell-1",
      tabs,
      excludedIds: new Set(["agent-1"]),
    });

    expect(state.canBroadcast).toBe(true);
    expect(state.pausedForZoom).toBe(true);
    expect(state.visibleTerminalIds).toEqual(["shell-1"]);
    expect(state.hiddenTerminalIds).toEqual(["shell-2", "agent-1"]);
    expect(state.dispatchTargetIds).toEqual([]);
    expect(state.panes.find((p) => p.id === "shell-1")).toMatchObject({ visible: true, slot: 1 });
    expect(state.panes.find((p) => p.id === "shell-2")).toMatchObject({ visible: false, selected: false, slot: null });
    expect(state.panes.find((p) => p.id === "agent-1")).toMatchObject({ visible: false, selected: false, slot: null });
  });

  it("disables broadcast when fewer than two terminal panes exist in the split group", () => {
    const oneTerminalSplit = makeSplit(leaf("shell-1"), leaf("file-1"));
    const state = resolveBroadcastState({
      splitRoot: oneTerminalSplit,
      activeId: "shell-1",
      zoomedPaneId: null,
      tabs,
      excludedIds: new Set(),
    });

    expect(state.canBroadcast).toBe(false);
    expect(state.eligibleCount).toBe(1);
  });

  it("prunes stale excluded IDs when panes close", () => {
    const pruned = pruneExcludedBroadcastIds(new Set(["shell-2", "closed-pane"]), ["shell-1", "shell-2"]);
    expect([...pruned]).toEqual(["shell-2"]);
  });
});

describe("broadcastInput safe dispatch", () => {
  it("respects each target pane's bracketedPasteMode on multi-line paste without injecting raw markers into unbracketed shells", () => {
    const bracketedPane = createMockSession({ bracketedPasteMode: true, launcher: "shell" });
    const unbracketedPane = createMockSession({ bracketedPasteMode: false, launcher: "shell" });
    const excludedAgent = createMockSession({ bracketedPasteMode: true, launcher: "claude" });

    const result = dispatchBroadcastText(
      "echo one\necho two",
      [
        { id: "shell-1", label: "Shell 1" },
        { id: "shell-2", label: "Shell 2" },
      ],
      {
        "shell-1": bracketedPane.session,
        "shell-2": unbracketedPane.session,
        "agent-1": excludedAgent.session,
      },
      { sendNewline: true },
    );

    // Bracketed pane received the bracketed paste + Enter.
    expect(result.sentIds).toEqual(["shell-1"]);
    expect(bracketedPane.pasted).toEqual([`${PASTE_START}echo one\necho two${PASTE_END}`]);
    expect(bracketedPane.raw).toEqual(["\r"]);

    // Unbracketed pane refused safely: zero bytes sent, no ESC[200~/ESC[201~, no Enter.
    expect(unbracketedPane.pasted).toEqual([]);
    expect(unbracketedPane.typed).toEqual([]);
    expect(unbracketedPane.raw).toEqual([]);
    expect(result.failures).toHaveLength(1);
    expect(result.failures[0].id).toBe("shell-2");
    expect(result.failures[0].reason).toContain("bracketed-paste mode");

    // Excluded agent received nothing.
    expect(excludedAgent.pasted).toEqual([]);
    expect(excludedAgent.typed).toEqual([]);
    expect(excludedAgent.raw).toEqual([]);

    const feedback = formatBroadcastFeedback(result);
    expect(feedback?.tone).toBe("warn");
    expect(feedback?.message).toContain("Sent to 1 pane");
    expect(feedback?.message).toContain("Shell 2");
  });

  it("strips injected bracketed-paste end markers and dispatches single-line commands cleanly", () => {
    const bracketedPane = createMockSession({ bracketedPasteMode: true, launcher: "shell" });
    const unbracketedPane = createMockSession({ bracketedPasteMode: false, launcher: "shell" });

    const result = dispatchBroadcastText(
      `git ${PASTE_END}status`,
      [
        { id: "shell-1", label: "Shell 1" },
        { id: "shell-2", label: "Shell 2" },
      ],
      {
        "shell-1": bracketedPane.session,
        "shell-2": unbracketedPane.session,
      },
      { sendNewline: false },
    );

    expect(result.failures).toEqual([]);
    expect(result.sentIds).toEqual(["shell-1", "shell-2"]);
    expect(bracketedPane.pasted).toEqual([`${PASTE_START}git status${PASTE_END}`]);
    expect(unbracketedPane.typed).toEqual(["git status"]);
    expect(unbracketedPane.typed[0]).not.toContain(PASTE_START);
    expect(unbracketedPane.typed[0]).not.toContain(PASTE_END);
    expect(bracketedPane.raw).toEqual([]);
    expect(unbracketedPane.raw).toEqual([]);
  });

  it("dispatches Ctrl+C and Enter control signals only to selected visible panes", () => {
    const shell1 = createMockSession({ bracketedPasteMode: true });
    const shell2 = createMockSession({ bracketedPasteMode: false });
    const hidden = createMockSession({ bracketedPasteMode: true });

    const ctrlC = dispatchBroadcastSignal(
      "ctrl-c",
      [
        { id: "shell-1", label: "Shell 1" },
        { id: "shell-2", label: "Shell 2" },
      ],
      { "shell-1": shell1.session, "shell-2": shell2.session, hidden: hidden.session },
    );

    expect(ctrlC.sentIds).toEqual(["shell-1", "shell-2"]);
    expect(ctrlC.failures).toEqual([]);
    expect(shell1.raw).toEqual(["\x03"]);
    expect(shell2.raw).toEqual(["\x03"]);
    expect(hidden.raw).toEqual([]);

    const enter = dispatchBroadcastSignal(
      "enter",
      [{ id: "shell-1", label: "Shell 1" }],
      { "shell-1": shell1.session, "shell-2": shell2.session },
    );
    expect(enter.sentIds).toEqual(["shell-1"]);
    expect(shell1.raw).toEqual(["\x03", "\r"]);
    expect(shell2.raw).toEqual(["\x03"]);
  });
});
