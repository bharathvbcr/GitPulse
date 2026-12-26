// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The conflict commands the views send, and the stored-draft checks that reject a damaged record. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  autoResolveAllConflicts,
  autoResolveConflict,
  bulkResolveConflicts,
  createConflictSessions,
  getMergetoolConfig,
  initialResolution,
  launchMergetool,
  type ConflictSnapshot,
} from "./conflictSession";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

afterEach(() => { vi.useRealTimers(); });
beforeEach(() => { vi.mocked(invoke).mockReset(); });

describe("conflict commands", () => {
  const request = { apply: true };
  it.each([
    ["cmd_auto_resolve_conflict", () => autoResolveConflict("/repo", "a.ts"), { repoPath: "/repo", filePath: "a.ts" }],
    ["cmd_auto_resolve_all_conflicts", () => autoResolveAllConflicts("/repo", request as never), { repoPath: "/repo", request }],
    ["cmd_get_mergetool_config", () => getMergetoolConfig("/repo"), { repoPath: "/repo" }],
    ["cmd_launch_mergetool", () => launchMergetool("/repo", "a.ts"), { repoPath: "/repo", filePath: "a.ts" }],
    ["cmd_bulk_resolve_conflicts", () => bulkResolveConflicts("/repo", ["a", "b"], "Theirs"), { repoPath: "/repo", paths: ["a", "b"], side: "Theirs" }],
  ] as const)("%s sends its arguments, returns the answer and surfaces a refusal", async (command, call, args) => {
    const answer = { from: command };
    vi.mocked(invoke).mockResolvedValueOnce(answer);
    await expect(call()).resolves.toBe(answer);
    expect(vi.mocked(invoke).mock.calls[0]?.slice(0, 2)).toEqual([command, args]);
    vi.mocked(invoke).mockRejectedValueOnce("repository is locked");
    await expect(call()).rejects.toThrow("repository is locked");
  });
});

function richSnapshot(): ConflictSnapshot {
  return {
    file_path: "file", revision: "r", operation: "merge", worktree_mode: "100644", reason: null,
    stages: [{ stage: 1, mode: "100644", oid: "abc", size: 3, text: "old" }],
    document: {
      file_path: "file", diagnostics: ["mixed endings"], marker_size: 7, total_conflicts: 1, crlf: true,
      trailing_newline: true, final_crlf: false, normal_crlf_flags: [[true, false]],
      segments: [{ Conflict: { chunk_index: 0, start_line: 1, end_line: 5, ours_label: "main", theirs_label: "topic", ours_content: "ours", theirs_content: "theirs", base_content: "base", resolution: "Unresolved", ours_crlf: [true], theirs_crlf: [false], base_crlf: [true], local_crlf: false } }],
    },
  };
}

/** A stored file written by the real store: one edit, one undo, so both history stacks hold a state. */
function persisted(): string {
  let value = "";
  const sessions = createConflictSessions({ getItem: () => null, setItem: (_: string, next: string) => { value = next; }, removeItem: () => {} });
  const snapshot = richSnapshot();
  sessions.open("/repo", snapshot);
  sessions.edit("/repo", "file", { ...initialResolution(snapshot), choices: ["AcceptOurs"] });
  sessions.edit("/repo", "file", { ...initialResolution(snapshot), choices: ["AcceptTheirs"] });
  sessions.travel("/repo", "file", "undo");
  sessions.flush();
  const written = value;
  sessions.clear();
  return written;
}

function reload(raw: string) {
  return createConflictSessions({ getItem: () => raw, setItem: () => {}, removeItem: () => {} });
}

interface StoredDraft {
  snapshot: { document: { diagnostics: unknown[]; normal_crlf_flags: unknown[][]; segments: { Conflict: Record<string, unknown[]> }[] } };
  redo: { choices: unknown[] }[];
}

describe("stored draft validation", () => {
  it("restores a record with stages, line endings and redo history", () => {
    vi.useFakeTimers();
    const restored = reload(persisted());
    expect(restored.warning).toBeNull();
    expect(restored.get("/repo", "file")?.redo).toHaveLength(1);
  });

  it.each<[string, (draft: StoredDraft) => void]>([
    ["a non-string diagnostic", (d) => { d.snapshot.document.diagnostics[0] = 4; }],
    ["a non-boolean line-ending flag", (d) => { d.snapshot.document.normal_crlf_flags[0]![0] = "yes"; }],
    ["a non-boolean ours flag", (d) => { d.snapshot.document.segments[0]!.Conflict.ours_crlf![0] = 1; }],
    ["a non-boolean theirs flag", (d) => { d.snapshot.document.segments[0]!.Conflict.theirs_crlf![0] = 1; }],
    ["a non-boolean base flag", (d) => { d.snapshot.document.segments[0]!.Conflict.base_crlf![0] = 1; }],
    ["an ancestor that is not text", (d) => { d.snapshot.document.segments[0]!.Conflict.stage_base = [1]; }],
    ["a redo state for a different number of conflicts", (d) => { d.redo[0]!.choices = []; }],
  ])("warns and loads nothing when storage holds %s", (_name, damage) => {
    vi.useFakeTimers();
    const file = JSON.parse(persisted()) as { drafts: StoredDraft[] };
    damage(file.drafts[0]!);
    const restored = reload(JSON.stringify(file));
    expect(restored.warning).toContain("couldn't be read");
    expect(restored.get("/repo", "file")).toBeNull();
  });
});
