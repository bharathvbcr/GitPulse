import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  exportCommitPatch,
  exportDiffPatch,
  exportUnifiedPatchText,
  suggestedCommitPatchName,
  type PatchPickSummary,
} from "./patchActions";
import {
  applyPatchModal,
  closeApplyPatchDialog,
  openApplyPatchDialog,
} from "./applyPatchModalStore";
import { toastStore } from "../stores/toastStore";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const saveExportMock = vi.fn();
vi.mock("../desktop/saveFile", () => ({
  saveExport: (...args: unknown[]) => saveExportMock(...args),
}));

describe("patchActions", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    saveExportMock.mockReset();
    toastStore.clear();
    applyPatchModal.set(null);
  });

  it("builds sanitized suggested patch filenames from commit id and summary", () => {
    expect(suggestedCommitPatchName("abcdef1234567890", "feat: add direct patch actions!"))
      .toBe("abcdef12-feat-add-direct-patch-actions.patch");
    expect(suggestedCommitPatchName("abcdef1234567890")).toBe("abcdef12.patch");
  });

  it("exports a commit patch via cmd_export_commit_patch and shows a success toast", async () => {
    invokeMock.mockResolvedValueOnce("0001-feat.patch");
    const saved = await exportCommitPatch("/repo", "abcdef12", "0001-feat.patch");
    expect(saved).toBe("0001-feat.patch");
    expect(invokeMock).toHaveBeenCalledWith("cmd_export_commit_patch", {
      repoPath: "/repo",
      commitId: "abcdef12",
      suggestedName: "0001-feat.patch",
    });
    expect(get(toastStore).some((t) => t.kind === "success" && t.message.includes("0001-feat.patch"))).toBe(true);
  });

  it("handles cancelled commit or diff export dialogs quietly without error", async () => {
    invokeMock.mockResolvedValueOnce(null);
    expect(await exportCommitPatch("/repo", "abcdef12")).toBeNull();
    expect(get(toastStore)).toHaveLength(0);

    invokeMock.mockResolvedValueOnce(null);
    expect(await exportDiffPatch("/repo", "head")).toBeNull();
    expect(get(toastStore)).toHaveLength(0);
  });

  it("exports rendered unified diff text via ExportKind::Patch and handles cancellation", async () => {
    saveExportMock.mockResolvedValueOnce({ status: "saved", fileName: "pr.patch" });
    expect(await exportUnifiedPatchText("diff --git a/a b/a\n", "pr.patch")).toBe(true);
    expect(saveExportMock).toHaveBeenCalledWith({
      kind: "patch",
      fileName: "pr.patch",
      data: "diff --git a/a b/a\n",
    });
    expect(get(toastStore).some((t) => t.kind === "success" && t.message.includes("pr.patch"))).toBe(true);

    toastStore.clear();
    saveExportMock.mockResolvedValueOnce({ status: "cancelled" });
    expect(await exportUnifiedPatchText("diff --git a/a b/a\n", "pr.patch")).toBe(false);
    expect(get(toastStore)).toHaveLength(0);
  });

  it("opens the apply patch confirmation modal after picking a file and discards token on cancel", async () => {
    const summary: PatchPickSummary = {
      session_token: "patch-1234",
      file_name: "fix.patch",
      byte_size: 512,
      files_changed: 2,
      additions: 10,
      deletions: 3,
      clean: true,
      warnings: [],
      default_mode: "working_tree",
    };
    invokeMock.mockResolvedValueOnce(summary);

    const opened = await openApplyPatchDialog("/repo", "working_tree");
    expect(opened).toBe(true);
    expect(get(applyPatchModal)?.summary).toEqual(summary);

    invokeMock.mockResolvedValueOnce(undefined);
    closeApplyPatchDialog("patch-1234");
    expect(get(applyPatchModal)).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith("cmd_discard_patch_session", {
      sessionToken: "patch-1234",
    });
  });

  it("does not open modal when native file picker is cancelled", async () => {
    invokeMock.mockResolvedValueOnce(null);
    const opened = await openApplyPatchDialog("/repo", "mailbox");
    expect(opened).toBe(false);
    expect(get(applyPatchModal)).toBeNull();
  });
});
