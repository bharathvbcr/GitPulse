// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { adaptBroadcastInput, broadcastRecipients, broadcastLeavesOut, leftOutNote } from "./broadcastPanes";
import { PASTE_END, PASTE_START } from "./pasteGuard";

describe("broadcastRecipients", () => {
  const members = ["shell", "claude", "codex"];

  it("copies typing to every other pane when none waits for an answer", () => {
    expect(broadcastRecipients(members, new Set(), "shell")).toEqual(["claude", "codex"]);
  });

  it("never types into a pane that waits for an answer", () => {
    expect(broadcastRecipients(members, new Set(["claude"]), "shell")).toEqual(["codex"]);
    expect(broadcastRecipients(members, new Set(["claude", "codex"]), "shell")).toEqual([]);
  });

  it("keeps the answer typed into a waiting pane in that pane", () => {
    expect(broadcastRecipients(members, new Set(["claude"]), "claude")).toEqual([]);
  });

  it("copies nothing from a pane that is not part of the broadcast", () => {
    expect(broadcastRecipients(members, new Set(), "background")).toEqual([]);
  });
});

describe("adaptBroadcastInput", () => {
  const paste = `${PASTE_START}echo hi${PASTE_END}`;

  it("drops the paste markers for a pane without bracketed paste", () => {
    expect(adaptBroadcastInput(paste, false)).toBe("echo hi");
  });

  it("keeps them for a pane that asked for bracketed paste", () => {
    expect(adaptBroadcastInput(paste, true)).toBe(paste);
  });

  it("leaves keys and control sequences alone in either mode", () => {
    for (const input of ["a", "ls -la\r", "\x1b[A", "\x03"]) {
      expect(adaptBroadcastInput(input, false)).toBe(input);
      expect(adaptBroadcastInput(input, true)).toBe(input);
    }
  });
});

describe("a paste copied into a pane without bracketed paste", () => {
  // Both engines send a paste as one piece, its line breaks as Return.
  const paste = (body: string) => `\x1b[200~${body}\x1b[201~`;

  it("goes in whole or not at all: several lines are left out of that pane", () => {
    for (const body of ["a\rb", "a\rb\r", "a\r\r", "a\nb", "\ra"]) {
      expect(broadcastLeavesOut(paste(body), false), JSON.stringify(body)).toBe(true);
      expect(broadcastLeavesOut(paste(body), true)).toBe(false);
    }
  });

  it("goes in when it is one line, without its closing newline, so it waits there too", () => {
    expect(broadcastLeavesOut(paste("make test"), false)).toBe(false);
    // Where it was pasted the line waits for Enter. Sent on with its Return, it
    // would run here unseen; the Enter typed next reaches every pane at once.
    for (const closing of ["\r", "\n", "\r\n"]) {
      expect(broadcastLeavesOut(paste(`make test${closing}`), false)).toBe(false);
      expect(adaptBroadcastInput(paste(`make test${closing}`), false)).toBe("make test");
      expect(adaptBroadcastInput(paste(`make test${closing}`), true)).toBe(paste(`make test${closing}`));
    }
    // Only a paste is trimmed: what was typed goes as it is.
    expect(adaptBroadcastInput("ls\r", false)).toBe("ls\r");
  });

  it("leaves typing as it was", () => {
    for (const typed of ["a", "\r", "\x1b\r", "ls\r"]) expect(broadcastLeavesOut(typed, false), JSON.stringify(typed)).toBe(false);
  });

  it("says which panes were left out, and why", () => {
    expect(leftOutNote(["pane 2 (zsh)"])).toBe("Not pasted into pane 2 (zsh): it does not take a block of lines as one paste.");
    expect(leftOutNote(["pane 2 (zsh)", "pane 3 (sh)"])).toBe(
      "Not pasted into pane 2 (zsh), pane 3 (sh): they do not take a block of lines as one paste.",
    );
  });
});
