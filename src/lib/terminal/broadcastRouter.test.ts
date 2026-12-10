import { describe, expect, it, vi } from "vitest";
import {
  applyBroadcastIntent,
  canBroadcastToPanes,
  dispatchBroadcastIntent,
  eligibleBroadcastPaneIds,
  isBroadcastEligibleLauncher,
  keyIntentFromOnData,
  normalizeBroadcastIntent,
  resolveBroadcastTargets,
  type BroadcastIntent,
  type BroadcastTargetSink,
} from "./broadcastRouter";
import { PASTE_END } from "./pasteGuard";
import { FRAME_PROBE_OSC } from "../diagnostics/frameProbe";
import type { SplitNode } from "./splitTree";

const twoPaneSplit: SplitNode = {
  kind: "branch",
  id: "split-1",
  direction: "row",
  ratio: 0.5,
  a: { kind: "leaf", paneId: "pane-a" },
  b: { kind: "leaf", paneId: "pane-b" },
};

const threePaneSplit: SplitNode = {
  kind: "branch",
  id: "split-2",
  direction: "row",
  ratio: 0.5,
  a: { kind: "leaf", paneId: "pane-a" },
  b: {
    kind: "branch",
    id: "split-3",
    direction: "col",
    ratio: 0.5,
    a: { kind: "leaf", paneId: "pane-b" },
    b: { kind: "leaf", paneId: "pane-c" },
  },
};

describe("broadcastRouter launcher & intent normalization", () => {
  it("excludes file and browser panes from broadcast eligibility", () => {
    expect(isBroadcastEligibleLauncher("shell")).toBe(true);
    expect(isBroadcastEligibleLauncher("claude")).toBe(true);
    expect(isBroadcastEligibleLauncher("codex")).toBe(true);
    expect(isBroadcastEligibleLauncher("file")).toBe(false);
    expect(isBroadcastEligibleLauncher("browser")).toBe(false);
  });

  it("drops pure terminal replies and FRAME_PROBE_OSC replies from onData", () => {
    const replies = [
      "",
      "\x1b[I",
      "\x1b[O",
      "\x1b[12;34R",
      "\x1b[?62;22c",
      "\x1b[?2004;1$y",
      "\x1b]10;rgb:ffff/ffff/ffff\x07",
      "\x1b]11;rgb:0000/0000/0000\x1b\\",
      `\x1b]${FRAME_PROBE_OSC};frames;n=3;dropped=0\x07`,
      "\x1b[<0;12;8M",
      "\x1b[<0;12;8m",
      "\x1b[M !#",
    ];
    for (const payload of replies) {
      expect(keyIntentFromOnData(payload)).toBeNull();
    }
  });

  it("strips terminal replies from mixed chunks while preserving typed characters", () => {
    expect(keyIntentFromOnData("\x1b[Igit status\x1b[1;1R\r")).toEqual({
      kind: "key",
      data: "git status\r",
    });
    expect(keyIntentFromOnData("\x1b[<0;10;5Ma\x1b[Ob")).toEqual({
      kind: "key",
      data: "ab",
    });
    expect(keyIntentFromOnData("\x1b[A")).toEqual({ kind: "key", data: "\x1b[A" });
    expect(keyIntentFromOnData("\x03")).toEqual({ kind: "key", data: "\x03" });
  });

  it("normalizes key, paste, and insert intents", () => {
    expect(normalizeBroadcastIntent({ kind: "key", data: "\x1b[Ihi" })).toEqual({
      kind: "key",
      data: "hi",
    });
    expect(normalizeBroadcastIntent({ kind: "key", data: "\x1b[I" })).toBeNull();
    expect(normalizeBroadcastIntent({ kind: "paste", text: "" })).toBeNull();
    expect(normalizeBroadcastIntent({ kind: "paste", text: "echo ok" })).toEqual({
      kind: "paste",
      text: "echo ok",
    });
    expect(normalizeBroadcastIntent({ kind: "insert", text: "" })).toBeNull();
    expect(normalizeBroadcastIntent({ kind: "insert", text: "@src/app.ts" })).toEqual({
      kind: "insert",
      text: "@src/app.ts",
    });
  });
});

describe("broadcastRouter visibility and target resolution", () => {
  const tabs = [
    { id: "pane-a", launcher: "shell" },
    { id: "pane-b", launcher: "claude" },
    { id: "pane-c", launcher: "file" },
    { id: "bg-tab", launcher: "shell" },
  ];

  it("returns no eligible panes outside a split group", () => {
    const eligible = eligibleBroadcastPaneIds({
      splitRoot: null,
      activeId: "pane-a",
      zoomedPaneId: null,
      tabs,
    });
    expect(eligible).toEqual([]);
    expect(canBroadcastToPanes(eligible)).toBe(false);
  });

  it("filters out file and browser panes from eligible split targets", () => {
    const eligible = eligibleBroadcastPaneIds({
      splitRoot: threePaneSplit,
      activeId: "pane-a",
      zoomedPaneId: null,
      tabs: [
        { id: "pane-a", launcher: "shell" },
        { id: "pane-b", launcher: "browser" },
        { id: "pane-c", launcher: "file" },
      ],
    });
    expect(eligible).toEqual(["pane-a"]);
    expect(canBroadcastToPanes(eligible)).toBe(false);
  });

  it("returns fewer than two targets when a split pane is zoomed", () => {
    const unzoomed = eligibleBroadcastPaneIds({
      splitRoot: twoPaneSplit,
      activeId: "pane-a",
      zoomedPaneId: null,
      tabs,
    });
    expect(unzoomed).toEqual(["pane-a", "pane-b"]);
    expect(canBroadcastToPanes(unzoomed)).toBe(true);

    const zoomed = eligibleBroadcastPaneIds({
      splitRoot: twoPaneSplit,
      activeId: "pane-a",
      zoomedPaneId: "pane-a",
      tabs,
    });
    expect(zoomed).toEqual(["pane-a"]);
    expect(canBroadcastToPanes(zoomed)).toBe(false);
  });

  it("rejects events from non-member background tabs or hidden zoomed-out panes", () => {
    const intent: BroadcastIntent = { kind: "key", data: "ls\r" };
    expect(
      resolveBroadcastTargets({
        enabled: true,
        sourceTabId: "bg-tab",
        eligibleIds: ["pane-a", "pane-b"],
        intent,
      }),
    ).toEqual([]);

    expect(
      resolveBroadcastTargets({
        enabled: true,
        sourceTabId: "pane-b",
        eligibleIds: ["pane-a"],
        intent,
      }),
    ).toEqual([]);
  });

  it("rejects dispatch when disabled and excludes the origin pane when enabled", () => {
    const deliver = vi.fn();
    expect(
      dispatchBroadcastIntent({
        enabled: false,
        sourceTabId: "pane-a",
        eligibleIds: ["pane-a", "pane-b"],
        intent: { kind: "key", data: "ls\r" },
        deliver,
      }),
    ).toEqual([]);
    expect(deliver).not.toHaveBeenCalled();

    const dispatched = dispatchBroadcastIntent({
      enabled: true,
      sourceTabId: "pane-a",
      eligibleIds: ["pane-a", "pane-b", "pane-d"],
      intent: { kind: "key", data: "\x1b[Iecho hi\r" },
      deliver,
    });
    expect(dispatched).toEqual(["pane-b", "pane-d"]);
    expect(deliver).toHaveBeenCalledTimes(2);
    expect(deliver).toHaveBeenNthCalledWith(1, "pane-b", { kind: "key", data: "echo hi\r" });
    expect(deliver).toHaveBeenNthCalledWith(2, "pane-d", { kind: "key", data: "echo hi\r" });
  });

  it("does not dispatch when a key intent contains only terminal replies", () => {
    const deliver = vi.fn();
    const dispatched = dispatchBroadcastIntent({
      enabled: true,
      sourceTabId: "pane-a",
      eligibleIds: ["pane-a", "pane-b"],
      intent: { kind: "key", data: "\x1b[I\x1b[1;1R" },
      deliver,
    });
    expect(dispatched).toEqual([]);
    expect(deliver).not.toHaveBeenCalled();
  });
});

describe("applyBroadcastIntent per-target pasteGuard and echo suppression", () => {
  function makeSink(opts: {
    bracketed?: boolean;
    launcher?: string;
    hasTerm?: boolean;
    hasLifecycle?: boolean;
    disposed?: boolean;
    exited?: boolean;
  } = {}) {
    const pasted: string[] = [];
    const inputted: Array<{ data: string; wasUserInput?: boolean }> = [];
    const written: string[] = [];
    const warnings: string[] = [];
    let suppressDepth = 0;
    let suppressedCalls = 0;

    const sink: BroadcastTargetSink = {
      disposed: opts.disposed ?? false,
      exited: opts.exited ?? false,
      launcher: opts.launcher ?? "shell",
      term:
        opts.hasTerm === false
          ? null
          : {
              modes: { bracketedPasteMode: opts.bracketed ?? true },
              paste(text: string) {
                if (suppressDepth > 0) suppressedCalls += 1;
                pasted.push(text);
              },
              input(data: string, wasUserInput?: boolean) {
                if (suppressDepth > 0) suppressedCalls += 1;
                inputted.push({ data, wasUserInput });
              },
            },
      lifecycle:
        opts.hasLifecycle === false
          ? null
          : {
              write(data: string) {
                written.push(data);
              },
            },
      withoutBroadcastEmission<T>(fn: () => T): T {
        suppressDepth += 1;
        try {
          return fn();
        } finally {
          suppressDepth -= 1;
        }
      },
      onWarning: (msg) => warnings.push(msg),
    };

    return {
      sink,
      pasted,
      inputted,
      written,
      warnings,
      getSuppressDepth: () => suppressDepth,
      getSuppressedCalls: () => suppressedCalls,
    };
  }

  it("delivers key intents inside withoutBroadcastEmission and guards disposed/exited/no-lifecycle", () => {
    const live = makeSink();
    expect(applyBroadcastIntent(live.sink, { kind: "key", data: "pwd\r" })).toBe(true);
    expect(live.inputted).toEqual([{ data: "pwd\r", wasUserInput: true }]);
    expect(live.getSuppressedCalls()).toBe(1);
    expect(live.getSuppressDepth()).toBe(0);

    const headless = makeSink({ hasTerm: false });
    expect(applyBroadcastIntent(headless.sink, { kind: "key", data: "pwd\r" })).toBe(true);
    expect(headless.written).toEqual(["pwd\r"]);

    expect(applyBroadcastIntent(makeSink({ disposed: true }).sink, { kind: "key", data: "a" })).toBe(false);
    expect(applyBroadcastIntent(makeSink({ exited: true }).sink, { kind: "key", data: "a" })).toBe(false);
    expect(applyBroadcastIntent(makeSink({ hasLifecycle: false }).sink, { kind: "key", data: "a" })).toBe(false);
    expect(applyBroadcastIntent(live.sink, { kind: "key", data: "\x1b[I" })).toBe(false);
  });

  it("applies planPaste per target bracketedPasteMode", () => {
    const bracketed = makeSink({ bracketed: true });
    expect(applyBroadcastIntent(bracketed.sink, { kind: "paste", text: "echo 1\necho 2\n" })).toBe(true);
    expect(bracketed.pasted).toEqual(["echo 1\necho 2\n"]);
    expect(bracketed.getSuppressedCalls()).toBe(1);

    const unbracketed = makeSink({ bracketed: false });
    expect(applyBroadcastIntent(unbracketed.sink, { kind: "paste", text: "echo 1\necho 2\n" })).toBe(false);
    expect(unbracketed.pasted).toEqual([]);
    expect(unbracketed.warnings[0]).toContain("not in bracketed-paste mode");

    // Single-line paste is safe even without bracketed paste mode.
    expect(applyBroadcastIntent(unbracketed.sink, { kind: "paste", text: "git status\n" })).toBe(true);
    expect(unbracketed.pasted).toEqual(["git status\n"]);

    // Embedded bracketed-paste terminator or control characters are blocked on targets.
    const injected = makeSink({ bracketed: true });
    expect(applyBroadcastIntent(injected.sink, { kind: "paste", text: `safe${PASTE_END}rm -rf /` })).toBe(false);
    expect(injected.pasted).toEqual([]);
    expect(injected.warnings[0]).toContain("ends a paste early");

    // Headless fallback (no term mounted)
    const headless = makeSink({ hasTerm: false });
    expect(applyBroadcastIntent(headless.sink, { kind: "paste", text: "ls -la" })).toBe(true);
    expect(headless.written).toEqual(["ls -la"]);
    expect(applyBroadcastIntent(headless.sink, { kind: "paste", text: "a\nb\n" })).toBe(false);
    expect(headless.warnings.length).toBe(1);
    expect(applyBroadcastIntent(makeSink({ hasTerm: false, hasLifecycle: false }).sink, { kind: "paste", text: "ls" })).toBe(false);
  });

  it("applies planInsert per target bracketedPasteMode and launcher", () => {
    const shellBracketed = makeSink({ bracketed: true, launcher: "shell" });
    expect(applyBroadcastIntent(shellBracketed.sink, { kind: "insert", text: "@src/index.ts" })).toBe(true);
    expect(shellBracketed.pasted).toEqual(["@src/index.ts"]);
    expect(shellBracketed.inputted).toEqual([]);

    const agentBracketed = makeSink({ bracketed: true, launcher: "claude" });
    expect(applyBroadcastIntent(agentBracketed.sink, { kind: "insert", text: "@src/index.ts" })).toBe(true);
    expect(agentBracketed.inputted).toEqual([{ data: "@src/index.ts", wasUserInput: true }]);

    expect(applyBroadcastIntent(agentBracketed.sink, { kind: "insert", text: "line 1\nline 2" })).toBe(true);
    expect(agentBracketed.pasted).toEqual(["line 1\nline 2"]);

    const unbracketed = makeSink({ bracketed: false, launcher: "shell" });
    expect(applyBroadcastIntent(unbracketed.sink, { kind: "insert", text: "line 1\nline 2" })).toBe(false);
    expect(unbracketed.pasted).toEqual([]);
    expect(unbracketed.warnings[0]).toContain("not in bracketed-paste mode");

    const headless = makeSink({ hasTerm: false, launcher: "shell" });
    expect(applyBroadcastIntent(headless.sink, { kind: "insert", text: "@README.md" })).toBe(true);
    expect(headless.written).toEqual(["@README.md"]);
    expect(applyBroadcastIntent(headless.sink, { kind: "insert", text: "a\nb" })).toBe(false);
    expect(headless.warnings.length).toBe(1);
    expect(applyBroadcastIntent(makeSink({ hasTerm: false, hasLifecycle: false }).sink, { kind: "insert", text: "x" })).toBe(false);
  });
});
