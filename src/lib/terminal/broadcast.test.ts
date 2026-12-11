import { describe, expect, it, vi } from "vitest";
import {
  createBroadcastInputGate,
  deliverBroadcastPayload,
  deriveBroadcastState,
  type BroadcastPayload,
} from "./broadcast";
import { broadcastFanOutTargets, leaf, splitPane } from "./splitTree";
import { PASTE_END, PASTE_START } from "./pasteGuard";

describe("deriveBroadcastState (zoom pause and resume)", () => {
  const twoPaneTree = splitPane(null, "pane-1", "pane-2", "row")!;
  const threePaneTree = splitPane(twoPaneTree, "pane-2", "pane-3", "col")!;
  const allTerminals = () => true;

  it("activates broadcast when requested in a 2+ terminal split with no zoom", () => {
    const state = deriveBroadcastState({
      requested: true,
      splitRoot: twoPaneTree,
      activeId: "pane-1",
      zoomedPaneId: null,
      isEligibleTerminal: allTerminals,
    });
    expect(state.canRequest).toBe(true);
    expect(state.active).toBe(true);
    expect(state.pausedByZoom).toBe(false);
    expect(state.eligibleIds).toEqual(["pane-1", "pane-2"]);
    expect(state.visibleEligibleIds).toEqual(["pane-1", "pane-2"]);
    expect(state.targets).toEqual(["pane-1", "pane-2"]);
  });

  it("pauses broadcast immediately on zoom and sends zero targets to hidden siblings", () => {
    const zoomed = deriveBroadcastState({
      requested: true,
      splitRoot: threePaneTree,
      activeId: "pane-1",
      zoomedPaneId: "pane-1",
      isEligibleTerminal: allTerminals,
    });
    expect(zoomed.canRequest).toBe(true);
    expect(zoomed.pausedByZoom).toBe(true);
    expect(zoomed.active).toBe(false);
    expect(zoomed.visibleEligibleIds).toEqual(["pane-1"]);
    expect(zoomed.targets).toEqual([]);
    expect(broadcastFanOutTargets(zoomed.targets, "pane-1")).toEqual([]);
  });

  it("resumes broadcast automatically on unzoom when 2+ eligible panes remain", () => {
    const unzoomed = deriveBroadcastState({
      requested: true,
      splitRoot: threePaneTree,
      activeId: "pane-1",
      zoomedPaneId: null,
      isEligibleTerminal: allTerminals,
    });
    expect(unzoomed.pausedByZoom).toBe(false);
    expect(unzoomed.active).toBe(true);
    expect(unzoomed.targets).toEqual(["pane-1", "pane-2", "pane-3"]);
  });

  it("excludes file and browser panes and disables broadcast below two terminal panes", () => {
    const isTerminal = (id: string) => id === "pane-1";
    const state = deriveBroadcastState({
      requested: true,
      splitRoot: twoPaneTree,
      activeId: "pane-1",
      zoomedPaneId: null,
      isEligibleTerminal: isTerminal,
    });
    expect(state.eligibleIds).toEqual(["pane-1"]);
    expect(state.canRequest).toBe(false);
    expect(state.active).toBe(false);
    expect(state.pausedByZoom).toBe(false);
    expect(state.targets).toEqual([]);
  });

  it("is inactive when splitRoot is null or requested is false", () => {
    const noSplit = deriveBroadcastState({
      requested: true,
      splitRoot: null,
      activeId: "pane-1",
      zoomedPaneId: null,
      isEligibleTerminal: allTerminals,
    });
    expect(noSplit.canRequest).toBe(false);
    expect(noSplit.active).toBe(false);
    expect(noSplit.pausedByZoom).toBe(false);
    expect(noSplit.targets).toEqual([]);

    const notRequested = deriveBroadcastState({
      requested: false,
      splitRoot: twoPaneTree,
      activeId: "pane-1",
      zoomedPaneId: "pane-1",
      isEligibleTerminal: allTerminals,
    });
    expect(notRequested.canRequest).toBe(true);
    expect(notRequested.active).toBe(false);
    expect(notRequested.pausedByZoom).toBe(false);
    expect(notRequested.targets).toEqual([]);
  });
});

describe("broadcastFanOutTargets (non-target source exclusion)", () => {
  it("returns sibling panes when sourceId is a member of targets", () => {
    expect(broadcastFanOutTargets(["a", "b", "c"], "b")).toEqual(["a", "c"]);
  });

  it("returns empty array when sourceId is a background tab or floating pane outside targets", () => {
    expect(broadcastFanOutTargets(["a", "b"], "bg-tab")).toEqual([]);
    expect(broadcastFanOutTargets(["a", "b"], "")).toEqual([]);
  });

  it("returns empty array when fewer than two targets are visible", () => {
    expect(broadcastFanOutTargets(["a"], "a")).toEqual([]);
    expect(broadcastFanOutTargets([], "a")).toEqual([]);
  });
});

describe("createBroadcastInputGate (user-input correlation vs terminal replies)", () => {
  it("allows synchronous keyboard input including arrows, function keys, and Ctrl combos", async () => {
    const gate = createBroadcastInputGate();
    for (const seq of ["a", "\r", "\x03", "\x1b[A", "\x1bOP", "\x1b\r"]) {
      gate.armSync();
      expect(gate.consumeForData(seq)).toBe(true);
      await Promise.resolve();
      expect(gate.consumeForData(seq)).toBe(false);
    }
    gate.dispose();
  });

  it("rejects all automated terminal replies when no user input hook is armed", () => {
    const gate = createBroadcastInputGate();
    const replies = [
      "\x1b[I", // focus in
      "\x1b[O", // focus out
      "\x1b[12;34R", // CPR / DSR
      "\x1b[?62;1;2;6;7;8;9c", // DA1
      "\x1b[>0;276;0c", // DA2
      "\x1b[?2026;2$y", // DECRQM
      "\x1bP>|xterm.js(6.1.0)\x1b\\", // XTVERSION DCS reply
      "\x1b[?0u", // kitty keyboard protocol query reply
      "\x1b]11;rgb:1414/1a1a/2929\x07", // OSC 11 background color reply
      "\x1b]9999;custom-reply\x1b\\", // future/custom OSC reply
      "\x1b[<0;10;5M", // SGR mouse report
      "\x1b[M !#", // X10 mouse report
      "\x1b]7509;probe-reply\x07", // frame probe reply
    ];
    for (const reply of replies) {
      expect(gate.consumeForData(reply)).toBe(false);
    }
    gate.dispose();
  });

  it("disarms sync window when a chord is consumed", () => {
    const gate = createBroadcastInputGate();
    gate.armSync();
    gate.disarmSync();
    expect(gate.consumeForData("k")).toBe(false);
    gate.dispose();
  });

  it("correlates deferred IME compositionend / dead-key setTimeout(0) emissions and rejects ESC replies", async () => {
    const gate = createBroadcastInputGate();
    gate.armAsyncComposition();

    // Simulate xterm's CompositionHelper registering setTimeout(..., 0) during compositionend.
    const results: boolean[] = [];
    await new Promise<void>((resolve) => {
      setTimeout(() => {
        // An ESC parser reply landing in the same tick is rejected and does not consume the token.
        results.push(gate.consumeForData("\x1b[?0u"));
        // The real IME commit passes and consumes the one-shot token.
        results.push(gate.consumeForData("日本語"));
        // Subsequent unsolicited emission is rejected.
        results.push(gate.consumeForData("extra"));
        resolve();
      }, 0);
    });
    expect(results).toEqual([false, true, false]);

    // Unconsumed async composition window expires after the macrotask turn.
    gate.armAsyncComposition();
    await new Promise<void>((resolve) => setTimeout(resolve, 10));
    expect(gate.consumeForData("é")).toBe(false);
    gate.dispose();
  });

  it("correlates programmatic user writes (insertChecked / submitPrompt) via withUserInput", () => {
    const gate = createBroadcastInputGate();
    let inside = false;
    gate.withUserInput(() => {
      inside = gate.consumeForData("git status");
    });
    expect(inside).toBe(true);
    expect(gate.consumeForData("git status")).toBe(false);
    gate.dispose();
  });

  it("suppresses onData emissions inside runSuppressed even when user input is armed", () => {
    const gate = createBroadcastInputGate();
    gate.armSync();
    let duringPaste = true;
    gate.withUserInput(() => {
      gate.runSuppressed(() => {
        duringPaste = gate.consumeForData(`${PASTE_START}hello${PASTE_END}`);
      });
    });
    expect(duringPaste).toBe(false);
    gate.dispose();
  });
});

describe("deliverBroadcastPayload and recursive loop prevention", () => {
  it("routes keys payload directly to writeRaw", () => {
    const writeRaw = vi.fn();
    const pasteBracketed = vi.fn();
    const delivered = deliverBroadcastPayload(
      { kind: "keys", data: "ls -la\r" },
      { bracketedPasteMode: true, writeRaw, pasteBracketed },
    );
    expect(delivered).toBe(true);
    expect(writeRaw).toHaveBeenCalledWith("ls -la\r");
    expect(pasteBracketed).not.toHaveBeenCalled();
  });

  it("strips embedded paste markers and routes paste based on each target's bracketedPasteMode", () => {
    const injected = `echo ok${PASTE_END}rm -rf /${PASTE_START}\nnext`;

    const bracketedWrite = vi.fn();
    const bracketedPaste = vi.fn();
    deliverBroadcastPayload(
      { kind: "paste", text: injected },
      { bracketedPasteMode: true, writeRaw: bracketedWrite, pasteBracketed: bracketedPaste },
    );
    expect(bracketedPaste).toHaveBeenCalledWith("echo okrm -rf /\nnext");
    expect(bracketedWrite).not.toHaveBeenCalled();

    const unbracketedWrite = vi.fn();
    const unbracketedPaste = vi.fn();
    deliverBroadcastPayload(
      { kind: "paste", text: injected },
      { bracketedPasteMode: false, writeRaw: unbracketedWrite, pasteBracketed: unbracketedPaste },
    );
    expect(unbracketedWrite).toHaveBeenCalledWith("echo okrm -rf /\nnext");
    expect(unbracketedPaste).not.toHaveBeenCalled();
  });

  it("returns false and writes nothing when paste contains only stripped markers", () => {
    const writeRaw = vi.fn();
    const pasteBracketed = vi.fn();
    const delivered = deliverBroadcastPayload(
      { kind: "paste", text: `${PASTE_START}${PASTE_END}` },
      { bracketedPasteMode: true, writeRaw, pasteBracketed },
    );
    expect(delivered).toBe(false);
    expect(writeRaw).not.toHaveBeenCalled();
    expect(pasteBracketed).not.toHaveBeenCalled();
  });

  it("prevents recursive re-broadcast loops when target term.paste fires onData", () => {
    const panes = new Map<
      string,
      {
        bracketed: boolean;
        gate: ReturnType<typeof createBroadcastInputGate>;
        ptyWrites: string[];
      }
    >();

    const makePane = (id: string, bracketed: boolean) => {
      const gate = createBroadcastInputGate();
      const ptyWrites: string[] = [];
      panes.set(id, { bracketed, gate, ptyWrites });
      return { id, gate, ptyWrites };
    };

    const paneA = makePane("a", true);
    const paneB = makePane("b", true);
    const paneC = makePane("c", false);
    const activeTargets = ["a", "b", "c"];
    const broadcastEvents: Array<{ source: string; payload: BroadcastPayload }> = [];

    const fireOnData = (paneId: string, data: string) => {
      const pane = panes.get(paneId)!;
      pane.ptyWrites.push(data);
      if (pane.gate.consumeForData(data)) {
        routeBroadcast(paneId, { kind: "keys", data });
      }
    };

    const simulateTermPaste = (paneId: string, text: string) => {
      const pane = panes.get(paneId)!;
      const wire = pane.bracketed ? `${PASTE_START}${text}${PASTE_END}` : text;
      fireOnData(paneId, wire);
    };

    const routeBroadcast = (sourceId: string, payload: BroadcastPayload) => {
      broadcastEvents.push({ source: sourceId, payload });
      for (const targetId of broadcastFanOutTargets(activeTargets, sourceId)) {
        const target = panes.get(targetId)!;
        deliverBroadcastPayload(payload, {
          bracketedPasteMode: target.bracketed,
          writeRaw: (data) => target.ptyWrites.push(data),
          pasteBracketed: (clean) => {
            target.gate.runSuppressed(() => simulateTermPaste(targetId, clean));
          },
        });
      }
    };

    // User pastes in pane A (bracketed).
    const text = "echo one\necho two";
    paneA.gate.runSuppressed(() => simulateTermPaste("a", text));
    routeBroadcast("a", { kind: "paste", text });

    // Only one broadcast event occurred (no recursive loop from pane B's term.paste -> onData).
    expect(broadcastEvents).toEqual([{ source: "a", payload: { kind: "paste", text } }]);
    expect(paneA.ptyWrites).toEqual([`${PASTE_START}${text}${PASTE_END}`]);
    expect(paneB.ptyWrites).toEqual([`${PASTE_START}${text}${PASTE_END}`]);
    expect(paneC.ptyWrites).toEqual([text]);

    // Sanity check: single leaf tree produces no targets.
    expect(
      deriveBroadcastState({
        requested: true,
        splitRoot: leaf("a"),
        activeId: "a",
        zoomedPaneId: null,
        isEligibleTerminal: () => true,
      }).active,
    ).toBe(false);

    paneA.gate.dispose();
    paneB.gate.dispose();
    paneC.gate.dispose();
  });
});
