// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { formatBatchDiscardConfirm } from "./discardPreview";

describe("formatBatchDiscardConfirm", () => {
  it("displays exact count and sample paths with overflow summary", () => {
    const paths = Array.from({ length: 14 }, (_, i) => `file_${i + 1}.txt`);
    const dialog = formatBatchDiscardConfirm(paths, { mode: "clean" });
    expect(dialog.title).toBe("Clean untracked files");
    expect(dialog.confirmLabel).toBe("Clean 14 items");
    expect(dialog.destructive).toBe(true);
    expect(dialog.message).toContain("Remove 14 untracked paths?");
    expect(dialog.message).toContain("Ignored files are preserved.");
    expect(dialog.message).toContain("• file_1.txt");
    expect(dialog.message).toContain("• file_10.txt");
    expect(dialog.message).not.toContain("• file_11.txt");
    expect(dialog.message).toContain("…and 4 more");
  });

  it("warns when active Mavi agents are editing listed files", () => {
    const agentByPath = new Map([
      ["src/a.ts", { title: "Refactor auth", working: true }],
      ["src/b.ts", { title: "Refactor auth", working: true }],
      ["src/c.ts", { title: "Idle thread", working: false }],
    ]);
    const dialog = formatBatchDiscardConfirm(["src/a.ts", "src/b.ts", "src/c.ts"], {
      mode: "discard",
      agentByPath,
    });
    expect(dialog.title).toBe("Discard changes");
    expect(dialog.confirmLabel).toBe("Discard 3 files");
    expect(dialog.message).toContain('Warning: active Mavi thread "Refactor auth" (2 files)');
    expect(dialog.message).not.toContain("Idle thread");
  });

  it("warns when an active Mavi agent is editing a file inside a listed untracked directory", () => {
    const agentByPath = new Map([
      ["tmp/draft/notes.md", { title: "Draft specs", working: true }],
    ]);
    const dialog = formatBatchDiscardConfirm(["tmp/draft"], {
      mode: "clean",
      agentByPath,
    });
    expect(dialog.message).toContain('Warning: active Mavi thread "Draft specs" (1 file)');
  });
});
