// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { adaptBroadcastInput, broadcastRecipients } from "./broadcastInput";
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
