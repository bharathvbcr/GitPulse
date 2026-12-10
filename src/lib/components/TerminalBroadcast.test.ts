import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  applyBroadcastIntent,
  canBroadcastToPanes,
  dispatchBroadcastIntent,
  eligibleBroadcastPaneIds,
  keyIntentFromOnData,
  type BroadcastIntent,
} from "../terminal/broadcastRouter";
import { PASTE_END, PASTE_START, planInsert, planPaste } from "../terminal/pasteGuard";
import { createFrameProbe, handleFrameProbeCommand } from "../diagnostics/frameProbe";
import type { SplitNode } from "../terminal/splitTree";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

/**
 * Behavioral harness modeling TerminalSession + TerminalPanel broadcast wiring
 * with synchronous xterm.js onData semantics for `.input()` and `.paste()`.
 */
class MockTerminalPane {
  readonly id: string;
  readonly launcher: string;
  bracketedPasteMode: boolean;
  readonly ptyWrites: Array<{ data: string; binary: boolean }> = [];
  readonly warnings: string[] = [];
  private suppressBroadcastDepth = 0;
  private readonly onBroadcastIntent: (intent: BroadcastIntent) => void;

  constructor(opts: {
    id: string;
    launcher?: string;
    bracketedPasteMode?: boolean;
    onBroadcastIntent: (intent: BroadcastIntent) => void;
  }) {
    this.id = opts.id;
    this.launcher = opts.launcher ?? "shell";
    this.bracketedPasteMode = opts.bracketedPasteMode ?? true;
    this.onBroadcastIntent = opts.onBroadcastIntent;
  }

  private withoutBroadcastEmission<T>(fn: () => T): T {
    this.suppressBroadcastDepth += 1;
    try {
      return fn();
    } finally {
      this.suppressBroadcastDepth -= 1;
    }
  }

  private emitOnData(data: string) {
    this.ptyWrites.push({ data, binary: false });
    if (this.suppressBroadcastDepth === 0) {
      const intent = keyIntentFromOnData(data);
      if (intent) this.onBroadcastIntent(intent);
    }
  }

  /** Simulates xterm.onData (typed keys and/or terminal replies). */
  simulateOnData(data: string) {
    this.emitOnData(data);
  }

  /** Simulates xterm.onBinary (binary mouse reports). */
  simulateOnBinary(data: string) {
    this.ptyWrites.push({ data, binary: true });
  }

  /** Simulates FRAME_PROBE_OSC handler reply via created.input(reply, false). */
  simulateFrameProbe(payload: string) {
    const probe = createFrameProbe({ raf: () => 1, cancel: () => {} });
    handleFrameProbeCommand(probe, "frames-start;period=16.67");
    const reply = handleFrameProbeCommand(probe, payload);
    if (reply) {
      this.withoutBroadcastEmission(() => this.emitOnData(reply));
    }
  }

  /** Simulates pastePlainText in TerminalSession.svelte. */
  pastePlainText(raw: string) {
    const plan = planPaste(raw, this.bracketedPasteMode);
    if (plan.question) return;
    this.withoutBroadcastEmission(() => this.xtermPaste(plan.text));
    if (plan.text) this.onBroadcastIntent({ kind: "paste", text: plan.text });
  }

  /** Simulates insertChecked in TerminalSession.svelte. */
  insertChecked(text: string): string | null {
    const plan = planInsert(text, {
      bracketed: this.bracketedPasteMode,
      shell: this.launcher === "shell",
    });
    if (plan.kind === "refuse") return plan.reason;
    this.withoutBroadcastEmission(() => {
      if (plan.kind === "paste") this.xtermPaste(plan.text);
      else this.emitOnData(plan.text);
    });
    this.onBroadcastIntent({ kind: "insert", text: plan.text });
    return null;
  }

  private xtermPaste(text: string) {
    const normalized = text.replace(/\r?\n/g, "\r");
    const payload = this.bracketedPasteMode ? `${PASTE_START}${normalized}${PASTE_END}` : normalized;
    this.emitOnData(payload);
  }

  receiveBroadcastIntent(intent: BroadcastIntent): boolean {
    return applyBroadcastIntent(
      {
        disposed: false,
        exited: false,
        launcher: this.launcher,
        term: {
          modes: { bracketedPasteMode: this.bracketedPasteMode },
          paste: (text) => this.xtermPaste(text),
          input: (data) => this.emitOnData(data),
        },
        lifecycle: {
          write: (data, binary = false) => {
            this.ptyWrites.push({ data, binary });
          },
        },
        withoutBroadcastEmission: (fn) => this.withoutBroadcastEmission(fn),
        onWarning: (msg) => this.warnings.push(msg),
      },
      intent,
    );
  }
}

describe("Terminal broadcast-intent wiring contracts", () => {
  const sessionSrc = read("TerminalSession.svelte");
  const panelSrc = read("TerminalPanel.svelte");

  it("replaces raw onPtyInput/sendRawInput with typed onBroadcastIntent/receiveBroadcastIntent", () => {
    expect(sessionSrc).not.toContain("onPtyInput");
    expect(sessionSrc).not.toContain("export function sendRawInput");
    expect(sessionSrc).toContain("onBroadcastIntent?: (intent: BroadcastIntent) => void;");
    expect(sessionSrc).toContain("export function receiveBroadcastIntent(intent: BroadcastIntent): boolean");

    expect(panelSrc).not.toContain("onPtyInput");
    expect(panelSrc).not.toContain("sendRawInput");
    expect(panelSrc).toContain("eligibleBroadcastPaneIds");
    expect(panelSrc).toContain("dispatchBroadcastIntent");
    expect(panelSrc).toContain("receiveBroadcastIntent");
    expect(panelSrc).toContain("onBroadcastIntent={(intent) => handlePaneBroadcastIntent(tab.id, intent)}");
  });

  it("never emits broadcast intents from onBinary or FRAME_PROBE_OSC replies", () => {
    const onBinaryBlock = sessionSrc.slice(
      sessionSrc.indexOf("created.onBinary("),
      sessionSrc.indexOf("created.parser.registerOscHandler(FRAME_PROBE_OSC"),
    );
    expect(onBinaryBlock).toContain("lifecycle?.write(data, true);");
    expect(onBinaryBlock).not.toContain("onBroadcastIntent");

    const probeBlock = sessionSrc.slice(
      sessionSrc.indexOf("created.parser.registerOscHandler(FRAME_PROBE_OSC"),
      sessionSrc.indexOf("created.parser.registerOscHandler(7,"),
    );
    expect(probeBlock).toContain("withoutBroadcastEmission(() => created.input(reply, false))");
  });

  it("synchronizes terminal-broadcast-toggle disabled state and banner with visible eligible panes", () => {
    const toggleIdx = panelSrc.indexOf('data-testid="terminal-broadcast-toggle"');
    const toggleBlock = panelSrc.slice(toggleIdx, panelSrc.indexOf("</button>", toggleIdx));
    expect(toggleBlock).toContain("disabled={!canBroadcast}");
    expect(panelSrc).toContain('{#if broadcastInput && broadcastTargets.length >= 2 && mode === "shell"}');
  });
});

describe("Terminal broadcast-intent behavioral routing", () => {
  const splitRoot: SplitNode = {
    kind: "branch",
    id: "split-1",
    direction: "row",
    ratio: 0.5,
    a: { kind: "leaf", paneId: "shell-1" },
    b: {
      kind: "branch",
      id: "split-2",
      direction: "col",
      ratio: 0.5,
      a: { kind: "leaf", paneId: "agent-2" },
      b: { kind: "leaf", paneId: "shell-3" },
    },
  };
  const tabs = [
    { id: "shell-1", launcher: "shell" },
    { id: "agent-2", launcher: "claude" },
    { id: "shell-3", launcher: "shell" },
    { id: "bg-4", launcher: "shell" },
  ];

  function createHarness(opts: { zoomedPaneId?: string | null; enabled?: boolean } = {}) {
    let broadcastEnabled = opts.enabled ?? true;
    let zoomedPaneId = opts.zoomedPaneId ?? null;
    const panes = new Map<string, MockTerminalPane>();

    const eligible = () =>
      eligibleBroadcastPaneIds({
        splitRoot,
        activeId: "shell-1",
        zoomedPaneId,
        tabs,
      });

    const route = (sourceTabId: string, intent: BroadcastIntent) => {
      const currentEligible = eligible();
      if (!canBroadcastToPanes(currentEligible)) {
        broadcastEnabled = false;
        return;
      }
      dispatchBroadcastIntent({
        enabled: broadcastEnabled,
        sourceTabId,
        eligibleIds: currentEligible,
        intent,
        deliver: (targetId, normalized) => panes.get(targetId)?.receiveBroadcastIntent(normalized),
      });
    };

    const shell1 = new MockTerminalPane({ id: "shell-1", launcher: "shell", bracketedPasteMode: true, onBroadcastIntent: (i) => route("shell-1", i) });
    const agent2 = new MockTerminalPane({ id: "agent-2", launcher: "claude", bracketedPasteMode: true, onBroadcastIntent: (i) => route("agent-2", i) });
    const shell3 = new MockTerminalPane({ id: "shell-3", launcher: "shell", bracketedPasteMode: false, onBroadcastIntent: (i) => route("shell-3", i) });
    const bg4 = new MockTerminalPane({ id: "bg-4", launcher: "shell", bracketedPasteMode: true, onBroadcastIntent: (i) => route("bg-4", i) });

    for (const p of [shell1, agent2, shell3, bg4]) panes.set(p.id, p);

    return {
      shell1,
      agent2,
      shell3,
      bg4,
      setZoomed: (id: string | null) => {
        zoomedPaneId = id;
        if (!canBroadcastToPanes(eligible())) broadcastEnabled = false;
      },
      isBroadcastEnabled: () => broadcastEnabled,
      canBroadcast: () => canBroadcastToPanes(eligible()),
    };
  }

  it("strips terminal replies from mixed onData chunks while preserving local PTY delivery", () => {
    const h = createHarness();
    h.shell1.simulateOnData("\x1b[Igit status\x1b[1;1R\r");

    // Origin receives the full raw chunk locally, once.
    expect(h.shell1.ptyWrites).toEqual([{ data: "\x1b[Igit status\x1b[1;1R\r", binary: false }]);
    // Sibling panes receive only the typed characters without terminal replies.
    expect(h.agent2.ptyWrites).toEqual([{ data: "git status\r", binary: false }]);
    expect(h.shell3.ptyWrites).toEqual([{ data: "git status\r", binary: false }]);
    // Background tab receives nothing.
    expect(h.bg4.ptyWrites).toEqual([]);
  });

  it("never broadcasts onBinary reports or FRAME_PROBE_OSC replies", () => {
    const h = createHarness();
    h.shell1.simulateOnBinary("\x1b[M !#");
    h.shell1.simulateFrameProbe("frames-stop");

    expect(h.shell1.ptyWrites).toHaveLength(2);
    expect(h.shell1.ptyWrites[0]).toEqual({ data: "\x1b[M !#", binary: true });
    expect(h.shell1.ptyWrites[1].data).toContain("7700;frames;");
    expect(h.agent2.ptyWrites).toEqual([]);
    expect(h.shell3.ptyWrites).toEqual([]);
  });

  it("applies each target pane's bracketedPasteMode during broadcast paste without duplicating origin input or echoing", () => {
    const h = createHarness();
    h.shell1.pastePlainText("make build\nmake test\n");

    // Origin received its paste exactly once (no duplicate from onData or echo loop).
    expect(h.shell1.ptyWrites).toEqual([
      { data: `${PASTE_START}make build\rmake test\r${PASTE_END}`, binary: false },
    ]);
    // Bracketed sibling received a bracketed paste once.
    expect(h.agent2.ptyWrites).toEqual([
      { data: `${PASTE_START}make build\rmake test\r${PASTE_END}`, binary: false },
    ]);
    // Unbracketed sibling refused multiline paste safely with a warning.
    expect(h.shell3.ptyWrites).toEqual([]);
    expect(h.shell3.warnings[0]).toContain("not in bracketed-paste mode");
  });

  it("routes insertChecked as a typed insert intent honoring each target's pasteGuard rules", () => {
    const h = createHarness();
    expect(h.shell1.insertChecked("@src/app.ts")).toBeNull();

    // Origin shell (bracketed) pasted once; agent2 (bracketed non-shell) inserted as input; shell3 (unbracketed) inserted as input.
    expect(h.shell1.ptyWrites).toEqual([{ data: `${PASTE_START}@src/app.ts${PASTE_END}`, binary: false }]);
    expect(h.agent2.ptyWrites).toEqual([{ data: "@src/app.ts", binary: false }]);
    expect(h.shell3.ptyWrites).toEqual([{ data: "@src/app.ts", binary: false }]);
  });

  it("turns off broadcast when zoomed and drops events from background tabs", () => {
    const h = createHarness();
    // Background tab cannot inject into visible split panes.
    h.bg4.simulateOnData("rm -rf /\r");
    expect(h.shell1.ptyWrites).toEqual([]);
    expect(h.agent2.ptyWrites).toEqual([]);
    expect(h.shell3.ptyWrites).toEqual([]);

    // Zooming shell-1 disables broadcast automatically.
    h.setZoomed("shell-1");
    expect(h.canBroadcast()).toBe(false);
    expect(h.isBroadcastEnabled()).toBe(false);

    h.shell1.simulateOnData("local-only\r");
    expect(h.shell1.ptyWrites).toEqual([{ data: "local-only\r", binary: false }]);
    expect(h.agent2.ptyWrites).toEqual([]);
    expect(h.shell3.ptyWrites).toEqual([]);
  });
});
