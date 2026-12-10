import { describe, expect, it } from "vitest";
import {
  adaptBroadcastPaste,
  eligibleBroadcastPaneIds,
  resolveBroadcastRecipients,
  shouldBroadcastPtyInput,
  type BroadcastTabLike,
} from "./broadcastInput";
import { PASTE_END, PASTE_START } from "./pasteGuard";
import { splitPane, visiblePaneIds } from "./splitTree";

describe("broadcast input reply and binary filtering", () => {
  it("blocks automated terminal replies from broadcasting to sibling panes", () => {
    const replies = [
      "\x1b[I", // focus in
      "\x1b[O", // focus out
      "\x1b[12;34R", // cursor position report (CPR)
      "\x1b[?62;1;2;6;7;8;9c", // primary device attributes (DA1)
      "\x1b[>0;276;0c", // secondary device attributes (DA2)
      "\x1b[?2004;1$y", // DECRPM mode report
      "\x1b]10;rgb:ffff/ffff/ffff\x07", // OSC foreground color reply (BEL)
      "\x1b]11;rgb:0000/0000/0000\x1b\\", // OSC background color reply (ST)
      "\x1b[<0;10;20M", // SGR mouse press
      "\x1b[<0;10;20m", // SGR mouse release
      "\x1b[M !#", // X10 mouse report
      "\x1b[I\x1b[1;1R\x1b[<35;4;8M", // concatenated replies
      "", // empty payload
    ];
    for (const payload of replies) {
      expect(shouldBroadcastPtyInput(payload, false), JSON.stringify(payload)).toBe(false);
    }
  });

  it("blocks binary payloads from onBinary from broadcasting", () => {
    expect(shouldBroadcastPtyInput("\x1b[M !#", true)).toBe(false);
    expect(shouldBroadcastPtyInput("ls\r", true)).toBe(false);
    expect(shouldBroadcastPtyInput("\x00\x01\x02", true)).toBe(false);
  });

  it("allows user keystrokes, control keys, navigation keys, and pastes to broadcast", () => {
    const userInputs = [
      "a",
      "git status\r",
      "\x03", // Ctrl+C
      "\x04", // Ctrl+D
      "\x1b[A", // Up arrow
      "\x1bOA", // Application cursor up
      `${PASTE_START}echo hello${PASTE_END}`,
    ];
    for (const payload of userInputs) {
      expect(shouldBroadcastPtyInput(payload, false), JSON.stringify(payload)).toBe(true);
    }
  });
});

describe("broadcast visibility gating and zoom auto-disable", () => {
  const tabs: BroadcastTabLike[] = [
    { id: "shell-1", launcher: "shell" },
    { id: "claude-2", launcher: "claude" },
    { id: "file-3", launcher: "file" },
    { id: "browser-4", launcher: "browser" },
    { id: "bg-5", launcher: "shell" },
  ];

  it("includes all visible terminal panes in an unzoomed split and excludes file/browser panes", () => {
    let root = splitPane(null, "shell-1", "claude-2", "row");
    root = splitPane(root, "claude-2", "file-3", "col");
    root = splitPane(root, "file-3", "browser-4", "row");

    const visible = visiblePaneIds(root, "shell-1", null);
    expect(visible).toEqual(["shell-1", "claude-2", "file-3", "browser-4"]);

    const eligible = eligibleBroadcastPaneIds(root, visible, tabs);
    expect(eligible).toEqual(["shell-1", "claude-2"]);
  });

  it("shrinks eligible panes below 2 when zooming any split pane", () => {
    const root = splitPane(null, "shell-1", "claude-2", "row");

    // Unzoomed: 2 eligible terminal panes -> broadcast can be enabled.
    const unzoomedVisible = visiblePaneIds(root, "shell-1", null);
    const unzoomedEligible = eligibleBroadcastPaneIds(root, unzoomedVisible, tabs);
    expect(unzoomedEligible).toEqual(["shell-1", "claude-2"]);
    expect(unzoomedEligible.length).toBeGreaterThanOrEqual(2);

    // Zoomed: visiblePaneIds shrinks to [zoomedPaneId], so eligible < 2 ->
    // TerminalPanel's $effect disables broadcastInput and disables the toggle.
    const zoomedVisible = visiblePaneIds(root, "shell-1", "shell-1");
    expect(zoomedVisible).toEqual(["shell-1"]);
    const zoomedEligible = eligibleBroadcastPaneIds(root, zoomedVisible, tabs);
    expect(zoomedEligible).toEqual(["shell-1"]);
    expect(zoomedEligible.length).toBeLessThan(2);
  });

  it("disables broadcast when a 2-pane split contains only one terminal and one file or browser pane", () => {
    const fileSplit = splitPane(null, "shell-1", "file-3", "row");
    const fileVisible = visiblePaneIds(fileSplit, "shell-1", null);
    expect(eligibleBroadcastPaneIds(fileSplit, fileVisible, tabs)).toEqual(["shell-1"]);

    const browserSplit = splitPane(null, "shell-1", "browser-4", "row");
    const browserVisible = visiblePaneIds(browserSplit, "shell-1", null);
    expect(eligibleBroadcastPaneIds(browserSplit, browserVisible, tabs)).toEqual(["shell-1"]);
  });

  it("returns no eligible panes when there is no active split group", () => {
    expect(eligibleBroadcastPaneIds(null, ["shell-1"], tabs)).toEqual([]);
  });
});

describe("broadcast source membership gating", () => {
  const root = splitPane(null, "shell-1", "claude-2", "row");
  const targets = ["shell-1", "claude-2"];

  it("fans out to sibling panes only when the source tab is in broadcastTargets", () => {
    expect(resolveBroadcastRecipients(true, root, targets, "shell-1")).toEqual(["claude-2"]);
    expect(resolveBroadcastRecipients(true, root, targets, "claude-2")).toEqual(["shell-1"]);
  });

  it("ignores input from mounted background tabs outside broadcastTargets", () => {
    expect(resolveBroadcastRecipients(true, root, targets, "bg-5")).toEqual([]);
  });

  it("ignores input when broadcast is inactive or there is no split root", () => {
    expect(resolveBroadcastRecipients(false, root, targets, "shell-1")).toEqual([]);
    expect(resolveBroadcastRecipients(true, null, targets, "shell-1")).toEqual([]);
  });
});

describe("sendRawInput bracketed paste adaptation", () => {
  it("strips bracketed paste markers when the target pane has bracketedPasteMode disabled", () => {
    const bracketed = `${PASTE_START}echo "hello world"${PASTE_END}`;
    expect(adaptBroadcastPaste(bracketed, false)).toBe('echo "hello world"');
  });

  it("preserves bracketed paste markers when the target pane has bracketedPasteMode enabled", () => {
    const bracketed = `${PASTE_START}echo "hello world"${PASTE_END}`;
    expect(adaptBroadcastPaste(bracketed, true)).toBe(bracketed);
  });

  it("strips multiline and nested bracketed paste markers when bracketedPasteMode is disabled", () => {
    const multiline = `${PASTE_START}line 1\nline 2${PASTE_END}`;
    expect(adaptBroadcastPaste(multiline, false)).toBe("line 1\nline 2");

    const nested = `${PASTE_START}safe \x1b[20${PASTE_END}1~injected${PASTE_END}`;
    expect(adaptBroadcastPaste(nested, false)).toBe("safe injected");
  });

  it("leaves regular keystrokes and control sequences untouched regardless of target mode", () => {
    for (const input of ["a", "ls -la\r", "\x1b[A", "\x03"]) {
      expect(adaptBroadcastPaste(input, false)).toBe(input);
      expect(adaptBroadcastPaste(input, true)).toBe(input);
    }
  });

  it("leaves binary payloads untouched regardless of target mode", () => {
    const rawBinary = `${PASTE_START}\x00\xff${PASTE_END}`;
    expect(adaptBroadcastPaste(rawBinary, false, true)).toBe(rawBinary);
    expect(adaptBroadcastPaste(rawBinary, true, true)).toBe(rawBinary);
  });
});
