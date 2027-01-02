// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { RestoreNeedsConfirmation } from "../repos/storeTypes";
import type { ResetPreview } from "./types";

/**
 * The commit actions the details pane and the graph's row menu share. Driven
 * through mocked prompts and IPC: what is asked, in what order, and what
 * happens on each answer.
 */

const state = {
  currentPath: "/r/a" as string | null,
  branches: [
    { name: "main", is_current: true, is_remote: false },
    { name: "feat/old", is_current: false, is_remote: false },
    { name: "origin/main", is_current: false, is_remote: true },
  ],
};
const order: string[] = [];
const createBranch = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const forceMoveBranch = vi.fn(async (..._args: unknown[]) => ({
  ok: true,
  surfaced: false,
  output: "9".repeat(40),
}));
const resetTo = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const cherryPick = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const revertCommits = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const bisectStart = vi.fn(async (..._args: unknown[]): Promise<{ ok: boolean; surfaced: boolean; output?: string; error?: string }> => ({
  ok: true,
  surfaced: false,
  output: "Bisecting: 2 revisions left to test after this (roughly 1 step)\n[abc] c3\n",
}));
const restoreFileFromCommit = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const setCommitNote = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const removeCommitNoteStore = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const notifyCommitNoteChanged = vi.fn((..._args: unknown[]) => {
  order.push("invalidateNote");
});
const captureTarget = vi.fn(() => {
  order.push("capture");
  return { tabId: "tab-a", path: "/r/a" };
});
let textAnswer: string | null = "recovered/work";
let confirmAnswer = true;
const askText = vi.fn(async (_opts: unknown) => {
  order.push("askText");
  return textAnswer;
});
const askConfirm = vi.fn(async (_opts: unknown) => {
  order.push("askConfirm");
  return confirmAnswer;
});
let preview: ResetPreview;
let previewError: Error | null = null;
let parents: string[] | null = [];
let preloadedNote: string | null = null;
let preloadNoteError: Error | null = null;
let archiveResult: string | null = "a-aaaaaaa.zip";
let archiveError: Error | null = null;
const invoke = vi.fn(async (cmd: string, _args: unknown): Promise<unknown> => {
  order.push(cmd);
  if (cmd === "cmd_get_commit_details") {
    if (!parents) throw new Error("git is busy");
    return { parent_ids: parents };
  }
  if (cmd === "cmd_get_commit_notes") {
    if (preloadNoteError) throw preloadNoteError;
    return [{ commit_id: OID, note: preloadedNote }];
  }
  if (cmd === "cmd_export_archive") {
    if (archiveError) throw archiveError;
    return archiveResult;
  }
  if (previewError) throw previewError;
  return preview;
});
const toasts: string[] = [];
const dismissedToasts: string[] = [];
const actionCallbacks: Array<() => void | boolean | Promise<void | boolean>> = [];

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: (run: (value: typeof state) => void) => {
      run(state);
      return () => {};
    },
    captureTarget: () => captureTarget(),
    createBranch: (...args: unknown[]) => createBranch(...args),
    forceMoveBranch: (...args: unknown[]) => forceMoveBranch(...args),
    resetTo: (...args: unknown[]) => resetTo(...args),
    cherryPick: (...args: unknown[]) => cherryPick(...args),
    revertCommits: (...args: unknown[]) => revertCommits(...args),
    bisectStart: (...args: unknown[]) => bisectStart(...args),
    restoreFileFromCommit: (...args: unknown[]) => restoreFileFromCommit(...args),
    setCommitNote: (...args: unknown[]) => setCommitNote(...args),
    removeCommitNote: (...args: unknown[]) => removeCommitNoteStore(...args),
  },
}));
vi.mock("../diff/commitHover", () => ({
  notifyCommitNoteChanged: (...args: unknown[]) => notifyCommitNoteChanged(...args),
}));
vi.mock("../stores/modalStore", () => ({
  askText: (opts: unknown) => askText(opts),
  askConfirm: (opts: unknown) => askConfirm(opts),
}));
vi.mock("../ipc/invoke", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("../stores/toastStore", () => ({
  toastStore: {
    success: (m: string) => {
      toasts.push(`ok:${m}`);
      return `toast-ok-${toasts.length}`;
    },
    info: (m: string) => {
      toasts.push(`info:${m}`);
      return `toast-info-${toasts.length}`;
    },
    error: (m: string) => {
      toasts.push(`err:${m}`);
      return `toast-err-${toasts.length}`;
    },
    dismiss: (id: string) => {
      dismissedToasts.push(id);
    },
    action: (m: string, label: string, onClick: () => void | boolean | Promise<void | boolean>) => {
      toasts.push(`action:${label}:${m}`);
      actionCallbacks.push(onClick);
      return "toast-1";
    },
    restart: vi.fn(),
  },
}));

const {
  createBranchAt,
  editCommitNote,
  exportArchiveAction,
  forceMoveBranchTo,
  removeCommitNote,
  replayCommit,
  resetKeepTo,
  restoreFileFromCommitAction,
  restoreLossMessage,
  startBisectFrom,
  suggestedArchiveName,
} = await import("./commitActions");

const OID = "a".repeat(40);
const TARGET = "b".repeat(40);

beforeEach(() => {
  state.currentPath = "/r/a";
  state.branches = [
    { name: "main", is_current: true, is_remote: false },
    { name: "feat/old", is_current: false, is_remote: false },
    { name: "origin/main", is_current: false, is_remote: true },
  ];
  order.length = 0;
  toasts.length = 0;
  dismissedToasts.length = 0;
  actionCallbacks.length = 0;
  textAnswer = "recovered/work";
  confirmAnswer = true;
  previewError = null;
  archiveResult = "a-aaaaaaa.zip";
  archiveError = null;
  preview = {
    head: "c".repeat(40),
    target: TARGET,
    branch: "main",
    leaving: [{ commit_id: "d".repeat(40), summary: "lost work" }],
    leaving_total: 1,
    unreachable_total: 1,
    gaining_total: 0,
  } as unknown as ResetPreview;
  for (const fn of [
    createBranch,
    forceMoveBranch,
    resetTo,
    restoreFileFromCommit,
    askText,
    askConfirm,
    invoke,
    captureTarget,
  ]) fn.mockClear();
});

describe("createBranchAt", () => {
  it("names the repository before asking, then creates the branch there", async () => {
    expect(await createBranchAt(OID, "HEAD@{1}")).toBe(true);
    expect(order.slice(0, 2)).toEqual(["capture", "askText"]);
    expect(createBranch).toHaveBeenCalledWith("recovered/work", OID, { tabId: "tab-a", path: "/r/a" });
    expect(String((askText.mock.calls[0]![0] as { message: string }).message)).toContain("HEAD@{1}");
  });

  it("does nothing when the prompt is cancelled or blank", async () => {
    textAnswer = null;
    expect(await createBranchAt(OID)).toBe(false);
    textAnswer = "   ";
    expect(await createBranchAt(OID)).toBe(false);
    expect(createBranch).not.toHaveBeenCalled();
  });

  it("reports a failure the store did not surface", async () => {
    createBranch.mockResolvedValueOnce({ ok: false, surfaced: false, error: "exists" } as never);
    expect(await createBranchAt(OID)).toBe(false);
    expect(toasts.some((t) => t.startsWith("err:Couldn't create the branch"))).toBe(true);
  });
});

describe("resetKeepTo", () => {
  it("previews, then confirms, then resets with --keep to the oid it previewed", async () => {
    expect(await resetKeepTo(OID, "HEAD@{2}")).toBe(true);
    expect(order).toEqual(["capture", "cmd_reset_preview", "askConfirm"]);
    expect(invoke).toHaveBeenCalledWith("cmd_reset_preview", { repoPath: "/r/a", target: OID });
    // The previewed oid, not the one asked about: what was shown is what moves.
    expect(resetTo).toHaveBeenCalledWith("keep", TARGET, { tabId: "tab-a", path: "/r/a" });
    const confirm = askConfirm.mock.calls[0]![0] as { message: string; destructive: boolean };
    expect(confirm.destructive).toBe(true);
    expect(confirm.message).toContain("(HEAD@{2})");
    // `resetTo` says it, with the Undo.
    expect(toasts).toEqual([]);
  });

  it("is not destructive when no commit leaves the branch", async () => {
    preview = { ...preview, leaving: [], leaving_total: 0, unreachable_total: 0 };
    await resetKeepTo(OID);
    const confirm = askConfirm.mock.calls[0]![0] as { message: string; destructive: boolean };
    expect(confirm.destructive).toBe(false);
    expect(confirm.message).not.toContain("()");
  });

  it("does not reset when the confirmation is declined", async () => {
    confirmAnswer = false;
    expect(await resetKeepTo(OID)).toBe(false);
    expect(resetTo).not.toHaveBeenCalled();
  });

  it("drops a preview read for a repository that is no longer current", async () => {
    invoke.mockImplementationOnce(async (cmd: string) => {
      order.push(cmd);
      state.currentPath = "/r/other";
      return preview;
    });
    expect(await resetKeepTo(OID)).toBe(false);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(resetTo).not.toHaveBeenCalled();
  });

  it("says the preview failed rather than resetting blind", async () => {
    previewError = new Error("not a commit");
    expect(await resetKeepTo(OID)).toBe(false);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(toasts.some((t) => t.includes("Couldn't preview the reset"))).toBe(true);
  });

  it("refuses without a repository", async () => {
    state.currentPath = null;
    expect(await resetKeepTo(OID)).toBe(false);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("forgets the reflog label once HEAD has moved", async () => {
    // Selectors shift on every HEAD move; a stale HEAD@{2} in the next prompt
    // would name a different entry than the one on screen.
    const { historySelectionLabel } = await import("../views/historyList");
    const { get } = await import("svelte/store");
    historySelectionLabel.set({ commitId: OID, label: "HEAD@{2}" });
    confirmAnswer = false;
    await resetKeepTo(OID, "HEAD@{2}");
    expect(get(historySelectionLabel)).not.toBeNull();
    confirmAnswer = true;
    await resetKeepTo(OID, "HEAD@{2}");
    expect(get(historySelectionLabel)).toBeNull();
  });

  it("never resets hard", async () => {
    await resetKeepTo(OID);
    expect(resetTo.mock.calls.every((call) => call[0] === "keep")).toBe(true);
  });
});

describe("restoreFileFromCommitAction", () => {
  const TAB = { tabId: "tab-a", path: "/r/a" };
  const LOSS = { path: "src/app.ts", saved: false, tracked: true, ignored: false, token: "file 1 src/app.ts" };
  const refused = (loss = LOSS) =>
    ({ ok: false, surfaced: false, cause: new RestoreNeedsConfirmation(loss) }) as never;

  it("restores without a prompt when the backend finds nothing to lose", async () => {
    expect(await restoreFileFromCommitAction(OID, "src/app.ts", false)).toBe(true);
    expect(order).toEqual(["capture"]);
    expect(restoreFileFromCommit.mock.calls).toEqual([[OID, "src/app.ts", false, TAB]]);
    expect(toasts.some((t) => t.startsWith("ok:Restored src/app.ts from "))).toBe(true);
  });

  it("prompts before overwriting and holds the captured target across confirm", async () => {
    restoreFileFromCommit.mockResolvedValueOnce(refused());
    expect(await restoreFileFromCommitAction(OID, "src/app.ts", true)).toBe(true);
    expect(order).toEqual(["capture", "askConfirm"]);
    const confirm = askConfirm.mock.calls[0]![0] as { message: string; destructive: boolean };
    expect(confirm.destructive).toBe(true);
    expect(confirm.message).toContain("src/app.ts has uncommitted changes");
    expect(confirm.message).toContain("before");
    expect(restoreFileFromCommit).toHaveBeenLastCalledWith(OID, "src/app.ts", true, TAB, LOSS.token);
    expect(toasts.some((t) => t.includes("from before"))).toBe(true);
  });

  it("restores nothing when the confirmation is declined", async () => {
    restoreFileFromCommit.mockResolvedValueOnce(refused());
    confirmAnswer = false;
    expect(await restoreFileFromCommitAction(OID, "src/app.ts", false)).toBe(false);
    expect(restoreFileFromCommit).toHaveBeenCalledTimes(1);
  });

  it("says when Git has no copy, and which file is meant", () => {
    const say = (over: Partial<typeof LOSS>) => restoreLossMessage("a.env", { ...LOSS, path: "a.env", ...over }, "at 1");
    expect(say({ ignored: true, tracked: false })).toContain("Git ignores a.env and has no copy of the current version.");
    expect(say({ tracked: false })).toContain("isn't tracked, so Git has no copy");
    expect(say({ path: "A.env", saved: true })).toBe(
      "On this disk, a.env is the file A.env. Restoring the version at 1 overwrites it. This cannot be undone.",
    );
  });

  it("surfaces unsurfaced failures through reportFailure", async () => {
    restoreFileFromCommit.mockResolvedValueOnce({
      ok: false,
      surfaced: false,
      error: "root commit has no parent",
    } as never);
    expect(await restoreFileFromCommitAction(OID, "src/app.ts", true)).toBe(false);
    expect(toasts.some((t) => t.startsWith("err:Couldn't restore the file"))).toBe(true);
  });
});

describe("forceMoveBranchTo", () => {
  it("captures target, prompts for a non-current local branch, confirms, moves, and restores previous tip on Undo", async () => {
    textAnswer = "feat/old";
    expect(await forceMoveBranchTo(OID, "HEAD~1")).toBe(true);
    expect(order).toEqual(["capture", "askText", "askConfirm"]);

    const promptOpts = askText.mock.calls[0]![0] as {
      validate: (value: string) => string | null;
    };
    expect(promptOpts.validate("main")).toContain("Reset Branch Here");
    expect(promptOpts.validate("origin/main")).toContain("not an unchecked-out local branch");
    expect(promptOpts.validate("feat/old")).toBeNull();

    expect(forceMoveBranch).toHaveBeenCalledWith("feat/old", OID, { tabId: "tab-a", path: "/r/a" });
    expect(toasts.some((t) => t.startsWith("action:Undo:Moved branch"))).toBe(true);
    expect(actionCallbacks).toHaveLength(1);

    const undone = await actionCallbacks[0]!();
    expect(undone).toBe(true);
    expect(forceMoveBranch).toHaveBeenLastCalledWith("feat/old", "9".repeat(40), {
      tabId: "tab-a",
      path: "/r/a",
    });
  });

  it("reports info and does not prompt when no unchecked-out local branches exist", async () => {
    state.branches = [{ name: "main", is_current: true, is_remote: false }];
    expect(await forceMoveBranchTo(OID)).toBe(false);
    expect(askText).not.toHaveBeenCalled();
    expect(forceMoveBranch).not.toHaveBeenCalled();
    expect(toasts.some((t) => t.startsWith("info:No unchecked-out local branches"))).toBe(true);
  });

  it("aborts when confirmation is declined", async () => {
    textAnswer = "feat/old";
    confirmAnswer = false;
    expect(await forceMoveBranchTo(OID)).toBe(false);
    expect(forceMoveBranch).not.toHaveBeenCalled();
  });
});

describe("startBisectFrom", () => {
  it("asks for the bad commit, takes the clicked one as good, and shows what Git said", async () => {
    textAnswer = " HEAD ";
    expect(await startBisectFrom(OID, "HEAD@{2}")).toBe(true);
    expect(order).toEqual(["capture", "askText"]);
    expect(askText.mock.lastCall![0]).toMatchObject({ initialValue: "HEAD" });
    expect(bisectStart).toHaveBeenLastCalledWith("HEAD", OID, { tabId: "tab-a", path: "/r/a" });
    expect(toasts).toEqual(["info:Bisecting: 2 revisions left to test after this (roughly 1 step)"]);
  });

  it("starts nothing when the question is dismissed", async () => {
    bisectStart.mockClear();
    textAnswer = null;
    expect(await startBisectFrom(OID)).toBe(false);
    expect(bisectStart).not.toHaveBeenCalled();
  });

  it("reports a refusal and claims no bisect", async () => {
    bisectStart.mockResolvedValueOnce({ ok: false, surfaced: false, error: "bad pair" });
    expect(await startBisectFrom(OID)).toBe(false);
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatch(/^err:Couldn't start the bisect/);
  });
});

describe("replayCommit", () => {
  const FROM = { tabId: "tab-a", path: "/r/a" };

  beforeEach(() => {
    parents = ["1".repeat(40)];
    cherryPick.mockClear();
    revertCommits.mockClear();
    askText.mockClear();
  });

  it("replays an ordinary commit without a question or a parent", async () => {
    expect(await replayCommit("cherry-pick", OID, true)).toBe(true);
    expect(await replayCommit("revert", OID)).toBe(true);
    expect(askText).not.toHaveBeenCalled();
    expect(cherryPick).toHaveBeenCalledWith([OID], false, true, undefined, FROM);
    expect(revertCommits).toHaveBeenCalledWith([OID], false, undefined, FROM);
  });

  it("asks which parent of a merge, listing them, and accepts only one it has", async () => {
    parents = ["1".repeat(40), "2".repeat(40), "3".repeat(40)];
    textAnswer = " 2 ";
    expect(await replayCommit("revert", OID)).toBe(true);
    expect(order).toEqual(["capture", "cmd_get_commit_details", "askText"]);
    const asked = askText.mock.lastCall![0] as {
      message: string;
      initialValue: string;
      validate: (value: string) => string | null;
    };
    expect(asked.initialValue).toBe("1");
    expect(asked.message).toContain("1. 11111111 (the branch it was merged into)");
    expect(asked.message).toContain("3. 33333333");
    expect(asked.validate(" 3 ")).toBeNull();
    for (const wrong of ["0", "4", "1.0", "", "x"]) expect(asked.validate(wrong), wrong).not.toBeNull();
    expect(revertCommits).toHaveBeenCalledWith([OID], false, 2, FROM);
  });

  it("changes nothing when the question is dismissed", async () => {
    parents = ["1".repeat(40), "2".repeat(40)];
    textAnswer = null;
    expect(await replayCommit("cherry-pick", OID)).toBe(false);
    expect(cherryPick).not.toHaveBeenCalled();
  });

  it("lets Git judge the commit when its parents can't be read", async () => {
    parents = null;
    expect(await replayCommit("cherry-pick", OID)).toBe(true);
    expect(cherryPick).toHaveBeenCalledWith([OID], false, false, undefined, FROM);
  });
});

describe("editCommitNote & removeCommitNote", () => {
  const FROM = { tabId: "tab-a", path: "/r/a" };

  beforeEach(() => {
    preloadedNote = null;
    preloadNoteError = null;
    setCommitNote.mockClear();
    removeCommitNoteStore.mockClear();
    notifyCommitNoteChanged.mockClear();
    askText.mockClear();
    askConfirm.mockClear();
    invoke.mockClear();
    order.length = 0;
    toasts.length = 0;
  });

  it("preloads an existing note, opens a multiline prompt, saves, and invalidates hover cache", async () => {
    preloadedNote = "Initial note";
    textAnswer = "Updated line 1\nUpdated line 2";
    expect(await editCommitNote(OID, "HEAD@{1}")).toBe(true);
    expect(order).toEqual(["capture", "cmd_get_commit_notes", "askText", "invalidateNote"]);
    expect(invoke).toHaveBeenCalledWith("cmd_get_commit_notes", {
      repoPath: "/r/a",
      commitIds: [OID],
    });
    const asked = askText.mock.lastCall![0] as {
      title: string;
      initialValue: string;
      multiline: boolean;
    };
    expect(asked.title).toBe("Edit Commit Note");
    expect(asked.initialValue).toBe("Initial note");
    expect(asked.multiline).toBe(true);
    expect(setCommitNote).toHaveBeenCalledWith(OID, "Updated line 1\nUpdated line 2", FROM);
    expect(notifyCommitNoteChanged).toHaveBeenCalledWith("/r/a", OID);
    expect(toasts[0]).toMatch(/^ok:Saved note on /);
  });

  it("removes the note when empty or whitespace-only text is submitted", async () => {
    preloadedNote = "Old note";
    textAnswer = "   \n\t  ";
    expect(await editCommitNote(OID)).toBe(true);
    expect(setCommitNote).not.toHaveBeenCalled();
    expect(removeCommitNoteStore).toHaveBeenCalledWith(OID, FROM);
    expect(notifyCommitNoteChanged).toHaveBeenCalledWith("/r/a", OID);
    expect(toasts[0]).toMatch(/^ok:Removed note from /);
  });

  it("does nothing when the note edit prompt is cancelled", async () => {
    textAnswer = null;
    expect(await editCommitNote(OID)).toBe(false);
    expect(setCommitNote).not.toHaveBeenCalled();
    expect(removeCommitNoteStore).not.toHaveBeenCalled();
    expect(notifyCommitNoteChanged).not.toHaveBeenCalled();
  });

  it("reports an error and aborts when preloading the note fails", async () => {
    preloadNoteError = new Error("notes ref unreadable");
    expect(await editCommitNote(OID)).toBe(false);
    expect(askText).not.toHaveBeenCalled();
    expect(toasts[0]).toContain("Couldn't read the commit note");
  });

  it("confirms and removes a note via removeCommitNote and invalidates hover cache", async () => {
    confirmAnswer = true;
    expect(await removeCommitNote(OID, "HEAD@{2}")).toBe(true);
    expect(order).toEqual(["capture", "askConfirm", "invalidateNote"]);
    expect(removeCommitNoteStore).toHaveBeenCalledWith(OID, FROM);
    expect(notifyCommitNoteChanged).toHaveBeenCalledWith("/r/a", OID);
    expect(toasts[0]).toMatch(/^ok:Removed note from /);
  });

  it("aborts removeCommitNote when confirmation is cancelled", async () => {
    confirmAnswer = false;
    expect(await removeCommitNote(OID)).toBe(false);
    expect(removeCommitNoteStore).not.toHaveBeenCalled();
    expect(notifyCommitNoteChanged).not.toHaveBeenCalled();
  });
});

describe("suggestedArchiveName", () => {
  it("joins repo folder name and ref with slashes sanitized to dashes", () => {
    expect(suggestedArchiveName("/work/my-repo", "feat/login")).toBe("my-repo-feat-login");
    expect(suggestedArchiveName("/work/my-repo/", "abc1234")).toBe("my-repo-abc1234");
    expect(suggestedArchiveName("C:\\src\\waylode", "release/v1.0")).toBe("waylode-release-v1.0");
    expect(suggestedArchiveName(null, "feat/login")).toBe("feat-login");
  });
});

describe("exportArchiveAction", () => {
  it("captures the active repo, invokes cmd_export_archive, and reports success", async () => {
    archiveResult = "a-feat-login.tar.gz";
    expect(await exportArchiveAction("feat/login", "a-feat/login")).toBe(true);
    expect(order).toEqual(["capture", "cmd_export_archive"]);
    expect(invoke).toHaveBeenCalledWith("cmd_export_archive", {
      repoPath: "/r/a",
      rev: "feat/login",
      suggestedName: "a-feat-login",
    });
    expect(toasts).toEqual([
      "info:Exporting archive…",
      "ok:Exported archive a-feat-login.tar.gz",
    ]);
    expect(dismissedToasts).toEqual(["toast-info-1"]);
  });

  it("treats a cancelled native save dialog as a silent no-op", async () => {
    archiveResult = null;
    expect(await exportArchiveAction(OID, "a-aaaaaaa")).toBe(false);
    expect(invoke).toHaveBeenCalledWith("cmd_export_archive", {
      repoPath: "/r/a",
      rev: OID,
      suggestedName: "a-aaaaaaa",
    });
    expect(toasts).toEqual(["info:Exporting archive…"]);
    expect(dismissedToasts).toEqual(["toast-info-1"]);
  });

  it("reports an error toast and dismisses progress when IPC fails", async () => {
    archiveError = new Error("destination folder is read-only");
    expect(await exportArchiveAction("v1.0.0", "a-v1.0.0")).toBe(false);
    expect(toasts).toEqual([
      "info:Exporting archive…",
      "err:Couldn't export archive: destination folder is read-only",
    ]);
    expect(dismissedToasts).toEqual(["toast-info-1"]);
  });

  it("does nothing when rev is empty or no repository is active", async () => {
    expect(await exportArchiveAction("   ")).toBe(false);
    expect(invoke).not.toHaveBeenCalled();

    state.currentPath = null;
    captureTarget.mockReturnValueOnce(null as unknown as { tabId: string; path: string });
    expect(await exportArchiveAction(OID)).toBe(false);
    expect(invoke).not.toHaveBeenCalled();
  });
});
