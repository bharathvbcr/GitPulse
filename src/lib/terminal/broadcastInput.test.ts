// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { broadcastRecipients } from "./broadcastInput";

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
});
