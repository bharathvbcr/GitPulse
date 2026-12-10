import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ResetPreview } from "./types";

/**
 * The commit actions the details pane and the graph's row menu share. Driven
 * through mocked prompts and IPC: what is asked, in what order, and what
 * happens on each answer.
 */

const state = { currentPath: "/r/a" as string | null };
const graphState = {
  rows: [] as Array<{ id: string; summary: string }>,
};
const order: string[] = [];
const createBranch = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const resetTo = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const cherryPick = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const revertCommits = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const captureTarget = vi.fn(() => {
  order.push("capture");
  return { tabId: "tab-a", path: "/r/a" };
});
let textAnswer: string | null = "recovered/work";
let confirmAnswer = true;
let selectAnswer: string | null = "keep";
let replayAnswer: { mainline: number; noCommit: boolean } | null = {
  mainline: 1,
  noCommit: false,
};
const askText = vi.fn(async (_opts: unknown) => {
  order.push("askText");
  return textAnswer;
});
const askConfirm = vi.fn(async (_opts: unknown) => {
  order.push("askConfirm");
  return confirmAnswer;
});
const askSelect = vi.fn(async (_opts: unknown) => {
  order.push("askSelect");
  return selectAnswer;
});
const askReplayOptions = vi.fn(async (_opts: unknown) => {
  order.push("askReplayOptions");
  return replayAnswer;
});
let preview: ResetPreview;
let previewError: Error | null = null;
const invoke = vi.fn(async (cmd: string, _args: unknown) => {
  order.push(cmd);
  if (previewError) throw previewError;
  return preview;
});
const toasts: string[] = [];

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: (run: (value: typeof state) => void) => {
      run(state);
      return () => {};
    },
    captureTarget: () => captureTarget(),
    createBranch: (...args: unknown[]) => createBranch(...args),
    resetTo: (...args: unknown[]) => resetTo(...args),
    cherryPick: (...args: unknown[]) => cherryPick(...args),
    revertCommits: (...args: unknown[]) => revertCommits(...args),
  },
}));
vi.mock("../stores/graphStore", () => ({
  graphStore: {
    subscribe: (run: (value: typeof graphState) => void) => {
      run(graphState);
      return () => {};
    },
  },
}));
vi.mock("../stores/modalStore", () => ({
  askText: (opts: unknown) => askText(opts),
  askConfirm: (opts: unknown) => askConfirm(opts),
  askSelect: (opts: unknown) => askSelect(opts),
  askReplayOptions: (opts: unknown) => askReplayOptions(opts),
}));
vi.mock("../ipc/invoke", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("../stores/toastStore", () => ({
  toastStore: {
    success: (m: string) => toasts.push(`ok:${m}`),
    error: (m: string) => toasts.push(`err:${m}`),
  },
}));

const { cherryPickCommit, createBranchAt, resetToCommit, revertCommit } = await import(
  "./commitActions"
);

const OID = "a".repeat(40);
const TARGET = "b".repeat(40);
const PARENT_1 = "1".repeat(40);
const PARENT_2 = "2".repeat(40);
const PARENT_3 = "3".repeat(40);

beforeEach(() => {
  state.currentPath = "/r/a";
  graphState.rows = [];
  order.length = 0;
  toasts.length = 0;
  textAnswer = "recovered/work";
  confirmAnswer = true;
  selectAnswer = "keep";
  replayAnswer = { mainline: 1, noCommit: false };
  previewError = null;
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
    resetTo,
    cherryPick,
    revertCommits,
    askText,
    askConfirm,
    askSelect,
    askReplayOptions,
    invoke,
    captureTarget,
  ]) {
    fn.mockClear();
  }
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

describe("resetToCommit", () => {
  it("previews, asks for mode with keep default, then resets to the previewed oid", async () => {
    expect(await resetToCommit(OID, "HEAD@{2}")).toBe(true);
    expect(order).toEqual(["capture", "cmd_reset_preview", "askSelect"]);
    expect(invoke).toHaveBeenCalledWith("cmd_reset_preview", { repoPath: "/r/a", target: OID });
    // The previewed oid, not the one asked about: what was shown is what moves.
    expect(resetTo).toHaveBeenCalledWith("keep", TARGET, { tabId: "tab-a", path: "/r/a" });
    const select = askSelect.mock.calls[0]![0] as {
      message: string;
      destructive: boolean;
      initialValue: string;
      options: { value: string }[];
    };
    expect(select.destructive).toBe(true);
    expect(select.initialValue).toBe("keep");
    expect(select.options.map((o) => o.value)).toEqual(["soft", "mixed", "keep", "hard"]);
    expect(select.message).toContain("(HEAD@{2})");
    expect(askConfirm).not.toHaveBeenCalled();
  });

  it("supports soft and mixed modes without a second destructive confirmation", async () => {
    selectAnswer = "soft";
    expect(await resetToCommit(OID)).toBe(true);
    expect(resetTo).toHaveBeenLastCalledWith("soft", TARGET, { tabId: "tab-a", path: "/r/a" });
    expect(askConfirm).not.toHaveBeenCalled();

    selectAnswer = "mixed";
    expect(await resetToCommit(OID)).toBe(true);
    expect(resetTo).toHaveBeenLastCalledWith("mixed", TARGET, { tabId: "tab-a", path: "/r/a" });
    expect(askConfirm).not.toHaveBeenCalled();
  });

  it("requires an explicit destructive askConfirm before executing a hard reset", async () => {
    selectAnswer = "hard";
    confirmAnswer = false;
    expect(await resetToCommit(OID, "HEAD@{2}")).toBe(false);
    expect(order).toEqual(["capture", "cmd_reset_preview", "askSelect", "askConfirm"]);
    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        destructive: true,
        confirmLabel: "Discard changes & reset",
      }),
    );
    expect(resetTo).not.toHaveBeenCalled();

    order.length = 0;
    confirmAnswer = true;
    expect(await resetToCommit(OID, "HEAD@{2}")).toBe(true);
    expect(order).toEqual(["capture", "cmd_reset_preview", "askSelect", "askConfirm"]);
    expect(resetTo).toHaveBeenCalledWith("hard", TARGET, { tabId: "tab-a", path: "/r/a" });
  });

  it("is not destructive when no commit leaves the branch", async () => {
    preview = { ...preview, leaving: [], leaving_total: 0, unreachable_total: 0 };
    await resetToCommit(OID);
    const select = askSelect.mock.calls[0]![0] as { message: string; destructive: boolean };
    expect(select.destructive).toBe(false);
    expect(select.message).not.toContain("()");
  });

  it("does not reset when the mode selection is cancelled", async () => {
    selectAnswer = null;
    expect(await resetToCommit(OID)).toBe(false);
    expect(resetTo).not.toHaveBeenCalled();
  });

  it("drops a preview read for a repository that is no longer current", async () => {
    invoke.mockImplementationOnce(async (cmd: string) => {
      order.push(cmd);
      state.currentPath = "/r/other";
      return preview;
    });
    expect(await resetToCommit(OID)).toBe(false);
    expect(askSelect).not.toHaveBeenCalled();
    expect(resetTo).not.toHaveBeenCalled();
  });

  it("says the preview failed rather than resetting blind", async () => {
    previewError = new Error("not a commit");
    expect(await resetToCommit(OID)).toBe(false);
    expect(askSelect).not.toHaveBeenCalled();
    expect(toasts.some((t) => t.includes("Couldn't preview the reset"))).toBe(true);
  });

  it("refuses without a repository", async () => {
    state.currentPath = null;
    expect(await resetToCommit(OID)).toBe(false);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("forgets the reflog label once HEAD has moved", async () => {
    // Selectors shift on every HEAD move; a stale HEAD@{2} in the next prompt
    // would name a different entry than the one on screen.
    const { historySelectionLabel } = await import("../views/historyList");
    const { get } = await import("svelte/store");
    historySelectionLabel.set({ commitId: OID, label: "HEAD@{2}" });
    selectAnswer = null;
    await resetToCommit(OID, "HEAD@{2}");
    expect(get(historySelectionLabel)).not.toBeNull();
    selectAnswer = "keep";
    await resetToCommit(OID, "HEAD@{2}");
    expect(get(historySelectionLabel)).toBeNull();
  });
});

describe("cherryPickCommit and revertCommit", () => {
  it("executes non-merge commits immediately without opening the mainline dialog", async () => {
    expect(await cherryPickCommit(OID, { parentIds: [PARENT_1] })).toBe(true);
    expect(askReplayOptions).not.toHaveBeenCalled();
    expect(cherryPick).toHaveBeenCalledWith([OID], false, undefined, {
      tabId: "tab-a",
      path: "/r/a",
    });

    expect(await revertCommit(OID, { parentIds: [PARENT_1], noCommit: true })).toBe(true);
    expect(askReplayOptions).not.toHaveBeenCalled();
    expect(revertCommits).toHaveBeenCalledWith([OID], true, undefined, {
      tabId: "tab-a",
      path: "/r/a",
    });
  });

  it("captures the target before prompting on merge commits and forwards mainline + noCommit", async () => {
    graphState.rows = [
      { id: PARENT_1, summary: "Mainline tip" },
      // PARENT_2 intentionally absent from graph rows to verify fallback without summary.
      { id: PARENT_3, summary: "Third octopus parent" },
    ];
    replayAnswer = { mainline: 2, noCommit: true };

    expect(
      await cherryPickCommit(OID, {
        parentIds: [PARENT_1, PARENT_2, PARENT_3],
        summary: "Octopus merge",
        noCommit: false,
      }),
    ).toBe(true);

    expect(order).toEqual(["capture", "askReplayOptions"]);
    expect(askReplayOptions).toHaveBeenCalledWith({
      action: "cherry-pick",
      commitId: OID,
      summary: "Octopus merge",
      initialNoCommit: false,
      parents: [
        { index: 1, id: PARENT_1, summary: "Mainline tip" },
        { index: 2, id: PARENT_2 },
        { index: 3, id: PARENT_3, summary: "Third octopus parent" },
      ],
    });
    expect(cherryPick).toHaveBeenCalledWith([OID], true, 2, {
      tabId: "tab-a",
      path: "/r/a",
    });
  });

  it("does nothing when the merge replay dialog is cancelled", async () => {
    replayAnswer = null;
    expect(await revertCommit(OID, { parentIds: [PARENT_1, PARENT_2] })).toBe(false);
    expect(revertCommits).not.toHaveBeenCalled();
  });

  it("reports a failure when the replay store call fails", async () => {
    revertCommits.mockResolvedValueOnce({ ok: false, surfaced: false, error: "conflict" } as never);
    expect(await revertCommit(OID, { parentIds: [PARENT_1] })).toBe(false);
    expect(toasts.some((t) => t.startsWith("err:Couldn't revert the commit"))).toBe(true);
  });
});
