import { describe, expect, it, vi, beforeEach } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>());
vi.mock("../ipc/invoke", () => ({ invoke: invokeMock }));

import {
  applyPatchSession,
  closePatchSession,
  dryRunBadgeLabel,
  dryRunBadgeTone,
  exportPatchSeriesToFolder,
  openPatchSession,
  previewExportPatch,
  selectedPatchIndices,
  summarizePatchQueue,
} from "./client";
import type { PatchQueueItemSummary } from "./types";

function makePatchItem(index: number, status: "clean" | "three_way" | "conflict"): PatchQueueItemSummary {
  return {
    index,
    source_name: "series.mbox",
    author_name: "Alice Example",
    author_email: "alice@example.com",
    date: "Mon, 1 Jan 2026 10:00:00 +0000",
    subject: `[PATCH ${index + 1}/3] change ${index + 1}`,
    message_id: `<${index}@example.com>`,
    has_mailbox_headers: true,
    dry_run_status: status,
    dry_run_message: status === "conflict" ? "patch does not apply" : "clean",
    files_changed: 1,
    additions: 3,
    deletions: 1,
    file_stats: [{ path: "src/app.ts", additions: 3, deletions: 1, binary: false }],
    diff_preview: "diff --git a/src/app.ts b/src/app.ts\n",
    truncated: false,
    total_bytes: 120,
  };
}

describe("patch drawer helpers", () => {
  it("formats dry-run badges and tones for every status", () => {
    expect(dryRunBadgeLabel("clean")).toBe("Clean");
    expect(dryRunBadgeTone("clean")).toBe("ok");
    expect(dryRunBadgeLabel("three_way")).toBe("3-way");
    expect(dryRunBadgeTone("three_way")).toBe("warn");
    expect(dryRunBadgeLabel("conflict")).toBe("Conflict");
    expect(dryRunBadgeTone("conflict")).toBe("danger");
  });

  it("excludes unchecked patches from selectedPatchIndices without mutating source list", () => {
    const patches = [
      makePatchItem(0, "clean"),
      makePatchItem(1, "conflict"),
      makePatchItem(2, "three_way"),
    ];
    expect(selectedPatchIndices(patches, { 0: true, 1: false, 2: true })).toEqual([0, 2]);
    expect(selectedPatchIndices(patches, {})).toEqual([0, 1, 2]);
    expect(summarizePatchQueue(patches)).toEqual({
      total: 3,
      clean: 1,
      threeWay: 1,
      conflicts: 1,
    });
  });
});

describe("patch IPC client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("invokes cmd_patch_preview_export and cmd_patch_export_folder with validated options", async () => {
    const options = {
      source: "commit_range" as const,
      commit_id: null,
      base_ref: "HEAD~2",
      head_ref: "HEAD",
      subject_prefix: "PATCH",
      reroll_count: 2,
      cover_letter: true,
    };
    invokeMock.mockResolvedValueOnce({ files: [], combined_patch: "", truncated: false, total_bytes: 0, total_additions: 0, total_deletions: 0, suggested_name: "v2-series.mbox" });
    await previewExportPatch("/repo", options);
    expect(invokeMock).toHaveBeenCalledWith("cmd_patch_preview_export", { repoPath: "/repo", options });

    invokeMock.mockResolvedValueOnce({ folder_name: "patches", files: ["v2-0000-cover-letter.patch", "v2-0001-a.patch"] });
    const folder = await exportPatchSeriesToFolder("/repo", options);
    expect(invokeMock).toHaveBeenCalledWith("cmd_patch_export_folder", { repoPath: "/repo", options });
    expect(folder?.files).toEqual(["v2-0000-cover-letter.patch", "v2-0001-a.patch"]);
  });

  it("invokes session open, apply, and close commands with opaque session IDs", async () => {
    invokeMock.mockResolvedValueOnce({ session_id: "patch-session-1", repo_path: "/repo", patches: [], total_bytes: 0 });
    const snap = await openPatchSession("/repo");
    expect(invokeMock).toHaveBeenCalledWith("cmd_patch_open_session", { repoPath: "/repo" });
    expect(snap?.session_id).toBe("patch-session-1");

    invokeMock.mockResolvedValueOnce({
      policy: { action: "allow" },
      output: { applied_count: 2, mode: "mailbox", stopped_on_conflict: false, message: "Applied 2 mailbox commits." },
    });
    const res = await applyPatchSession({
      repoPath: "/repo",
      sessionId: "patch-session-1",
      selectedIndices: [0, 2],
      mode: "mailbox",
      threeWay: true,
      reject: false,
      signoff: true,
    });
    expect(invokeMock).toHaveBeenCalledWith("cmd_patch_apply_session", {
      repoPath: "/repo",
      sessionId: "patch-session-1",
      selectedIndices: [0, 2],
      mode: "mailbox",
      threeWay: true,
      reject: false,
      signoff: true,
    });
    expect(res.output.applied_count).toBe(2);

    invokeMock.mockResolvedValueOnce(undefined);
    await closePatchSession("patch-session-1");
    expect(invokeMock).toHaveBeenCalledWith("cmd_patch_close_session", { sessionId: "patch-session-1" });
  });
});
