import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { KEYBINDING_SPECS, resolveKeymap } from "../keyboard/keymap";
import type { OpSnapshotSummary } from "./model";
import { resolveUndoRedoStacks } from "./undoStore";

const reflogSource = readFileSync(
  new URL("../components/ReflogViewer.svelte", import.meta.url),
  "utf8",
);

function mockSnap(
  seq: number,
  command: string,
  origin: "ui" | "agent" = "ui",
  kind: "op" | "undo" = "op",
  target_seq: number | null = null,
): OpSnapshotSummary {
  return {
    seq,
    op_ref: `refs/gitpulse/ops/${seq}`,
    snapshot_oid: `oid-${seq}`,
    created_at: 1_700_000_000 + seq,
    command,
    origin,
    kind,
    target_seq,
    head_ref: "refs/heads/main",
    head_oid: `head-${seq}`,
    stash_oid: null,
    refs: [],
  };
}

describe("Git undo and redo keybindings and unified undo history", () => {
  it("defines git.undo and git.redo in keymap.ts with Cmd/Ctrl+Z and Cmd/Ctrl+Shift+Z", () => {
    const ids = KEYBINDING_SPECS.map((spec) => spec.id);
    expect(ids).toContain("git.undo");
    expect(ids).toContain("git.redo");

    const mac = resolveKeymap({}, "macos");
    const macUndo = mac.find((b) => b.id === "git.undo");
    const macRedo = mac.find((b) => b.id === "git.redo");
    expect(macUndo?.chord).toBe("⌘Z");
    expect(macUndo?.allowInInput).toBeFalsy();
    expect(macRedo?.chord).toBe("⌘⇧Z");
    expect(macRedo?.allowInInput).toBeFalsy();

    const linux = resolveKeymap({}, "linux");
    const linuxUndo = linux.find((b) => b.id === "git.undo");
    const linuxRedo = linux.find((b) => b.id === "git.redo");
    expect(linuxUndo?.chord).toBe("Ctrl+Z");
    expect(linuxRedo?.chord).toBe("Ctrl+Shift+Z");
  });

  it("renders unified Undo history in ReflogViewer.svelte with UI, Agent, and Undo badges and source filtering", () => {
    expect(reflogSource).toContain('label: "Undo history"');
    expect(reflogSource).not.toContain('label: "Agent ops"');
    expect(reflogSource).toContain("UI");
    expect(reflogSource).toContain("Agent");
    expect(reflogSource).toContain("Undo");
    expect(reflogSource).toContain("sourceFilter");
  });

  it("resolves multi-step undo and redo stacks and clears redo on fresh forward op", () => {
    const op1 = mockSnap(1, "git commit -m first", "ui", "op", null);
    const op2 = mockSnap(2, "git branch feat", "agent", "op", null);
    const undo2 = mockSnap(3, "undo #2", "ui", "undo", 2);
    const undo1 = mockSnap(4, "undo #1", "ui", "undo", 1);

    // After op1, op2: nextUndo=op2, nextRedo=null
    expect(resolveUndoRedoStacks([op2, op1])).toEqual({ nextUndo: op2, nextRedo: null });

    // After Undo -> Undo: nextUndo=null, nextRedo=undo1
    expect(resolveUndoRedoStacks([undo1, undo2, op2, op1])).toEqual({ nextUndo: null, nextRedo: undo1 });

    // After Redo(undo1): creates op seq=5 targeting seq=4 -> nextUndo=redo1, nextRedo=undo2
    const redo1 = mockSnap(5, "redo #4", "ui", "op", 4);
    expect(resolveUndoRedoStacks([redo1, undo1, undo2, op2, op1])).toEqual({
      nextUndo: redo1,
      nextRedo: undo2,
    });

    // After a fresh forward op seq=6: redo stack clears
    const op3 = mockSnap(6, "git tag v1", "ui", "op", null);
    expect(resolveUndoRedoStacks([op3, redo1, undo1, undo2, op2, op1])).toEqual({
      nextUndo: op3,
      nextRedo: null,
    });
  });
});
