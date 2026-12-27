import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { MutationOutcome, MutationTarget, SelectionKind } from "../repos/storeTypes";
import { reportFailure } from "../stores/mutationOutcome";
import { toastStore } from "../stores/toastStore";
import {
  canRunWorkingTreeFileShortcut,
  dispatchGitShortcutAction,
  isGitShortcutAction,
  runGitShortcutMutation,
  type GitShortcutDeps,
  type GitShortcutRepoApi,
  type GitShortcutRepoState,
} from "./gitShortcutActions";

const TARGET: MutationTarget = { tabId: "tab-1", path: "/tmp/example" };

function makeState(overrides: Partial<GitShortcutRepoState> = {}): GitShortcutRepoState {
  return {
    currentPath: "/tmp/example",
    selectedFilePath: "src/main.ts",
    selectionKind: "file",
    statuses: [{ path: "src/main.ts" }],
    isAmending: false,
    ...overrides,
  };
}

function makeRepo(overrides: Partial<GitShortcutRepoApi> = {}): GitShortcutRepoApi {
  return {
    captureTarget: vi.fn(() => TARGET),
    stageFile: vi.fn(async () => ({ ok: true })),
    unstageFile: vi.fn(async () => ({ ok: true })),
    // A file Git cannot stash, so the shortcut asks and discards it outright.
    previewDiscard: vi.fn(async (_newOnly: boolean, _target: MutationTarget, path: string) => ({
      checkout: TARGET.path,
      files: [],
      left: [{ path, reason: "it has staged changes as well" }],
    })),
    discardChangesBatch: vi.fn(async () => ({ ok: true })),
    discardChanges: vi.fn(async () => ({ ok: true })),
    undoDiscard: vi.fn(async () => ({ ok: true })),
    setError: vi.fn(),
    setAmending: vi.fn(),
    fetch: vi.fn(async () => ({ ok: true })),
    pull: vi.fn(async () => ({ ok: true })),
    push: vi.fn(async () => ({ ok: true })),
    stashSave: vi.fn(async () => ({ ok: true })),
    stashPop: vi.fn(async () => ({ ok: true })),
    createBranch: vi.fn(async () => ({ ok: true })),
    ...overrides,
  };
}

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("gitShortcutActions", () => {
  afterEach(() => {
    toastStore.clear();
  });

  it("recognizes all 12 global Git shortcut actions and returns null for unrelated actions", () => {
    for (const action of [
      "git.stage_file",
      "git.unstage_file",
      "git.discard_changes",
      "git.quick_commit",
      "git.amend_commit",
      "git.fetch",
      "git.pull",
      "git.push",
      "git.stash_save",
      "git.stash_pop",
      "git.create_branch",
      "git.checkout_branch",
    ]) {
      expect(isGitShortcutAction(action)).toBe(true);
    }
    expect(isGitShortcutAction("palette.open")).toBe(false);
    expect(
      dispatchGitShortcutAction("palette.open", false, {
        openCommandPalette: vi.fn(),
      }),
    ).toBeNull();
  });

  describe("working-tree selection guards", () => {
    it.each<SelectionKind>(["commit", "range", "compare"])(
      "refuses git.stage_file, git.unstage_file, and git.discard_changes when selectionKind is %s",
      (selectionKind) => {
        const repo = makeRepo();
        const askConfirm = vi.fn(async () => true);
        const deps: GitShortcutDeps = {
          getRepoState: () => makeState({ selectionKind }),
          repo,
          dispatchSurfaceAction: () => false,
          askConfirm,
          openCommandPalette: vi.fn(),
        };

        expect(canRunWorkingTreeFileShortcut(makeState({ selectionKind }))).toBe(false);
        expect(dispatchGitShortcutAction("git.stage_file", false, deps)).toBe(false);
        expect(dispatchGitShortcutAction("git.unstage_file", false, deps)).toBe(false);
        expect(dispatchGitShortcutAction("git.discard_changes", false, deps)).toBe(false);
        expect(dispatchGitShortcutAction("git.stage_file", true, deps)).toBe(true);

        expect(repo.stageFile).not.toHaveBeenCalled();
        expect(repo.unstageFile).not.toHaveBeenCalled();
        expect(repo.discardChanges).not.toHaveBeenCalled();
        expect(askConfirm).not.toHaveBeenCalled();
      },
    );

    it("refuses file shortcuts when currentPath is null, selectedFilePath is empty, or file is absent from statuses", () => {
      expect(canRunWorkingTreeFileShortcut(makeState({ currentPath: null }))).toBe(false);
      expect(canRunWorkingTreeFileShortcut(makeState({ selectedFilePath: null }))).toBe(false);
      expect(canRunWorkingTreeFileShortcut(makeState({ selectedFilePath: "" }))).toBe(false);
      expect(canRunWorkingTreeFileShortcut(makeState({ statuses: [{ path: "other.ts" }] }))).toBe(false);
      expect(canRunWorkingTreeFileShortcut(makeState())).toBe(true);
    });

    it("lets a visible surface handler consume file actions before fallback runs", () => {
      const repo = makeRepo();
      const askConfirm = vi.fn(async () => true);
      const dispatchSurfaceAction = vi.fn(() => true);
      const deps: GitShortcutDeps = {
        getRepoState: () => makeState(),
        repo,
        dispatchSurfaceAction,
        askConfirm,
        openCommandPalette: vi.fn(),
      };

      expect(dispatchGitShortcutAction("git.stage_file", false, deps)).toBe(true);
      expect(dispatchGitShortcutAction("git.unstage_file", false, deps)).toBe(true);
      expect(dispatchGitShortcutAction("git.discard_changes", false, deps)).toBe(true);

      expect(dispatchSurfaceAction).toHaveBeenCalledTimes(3);
      expect(repo.stageFile).not.toHaveBeenCalled();
      expect(repo.unstageFile).not.toHaveBeenCalled();
      expect(repo.discardChanges).not.toHaveBeenCalled();
      expect(askConfirm).not.toHaveBeenCalled();
    });
  });

  describe("MutationOutcome reporting across all 9 Git mutation shortcuts", () => {
    const mutationCases: Array<{
      action: string;
      method: keyof GitShortcutRepoApi;
      expectedWhat: string;
    }> = [
      { action: "git.stage_file", method: "stageFile", expectedWhat: "Couldn't stage the file" },
      { action: "git.unstage_file", method: "unstageFile", expectedWhat: "Couldn't unstage the file" },
      { action: "git.discard_changes", method: "discardChanges", expectedWhat: "Couldn't discard the changes" },
      { action: "git.fetch", method: "fetch", expectedWhat: "Couldn't fetch" },
      { action: "git.pull", method: "pull", expectedWhat: "Couldn't pull" },
      { action: "git.push", method: "push", expectedWhat: "Couldn't push" },
      { action: "git.stash_save", method: "stashSave", expectedWhat: "Couldn't save the stash" },
      { action: "git.stash_pop", method: "stashPop", expectedWhat: "Couldn't pop the stash" },
      { action: "git.create_branch", method: "createBranch", expectedWhat: "Couldn't create the branch" },
    ];

    it.each(mutationCases)(
      "passes unsurfaced failure and refused tab-switch outcomes to reportFailure for $action",
      async ({ action, method, expectedWhat }) => {
        const unsurfacedFailure: MutationOutcome = {
          ok: false,
          error: "network unreachable",
          surfaced: false,
        };
        const refusedOutcome: MutationOutcome = {
          ok: false,
          error: "The active repository changed before the action ran.",
          refused: true,
          surfaced: false,
        };

        for (const outcome of [unsurfacedFailure, refusedOutcome]) {
          const report = vi.fn((o: MutationOutcome, what: string) => reportFailure(o, what));
          const repo = makeRepo({
            [method]: vi.fn(async () => outcome),
          });
          toastStore.clear();

          const handled = dispatchGitShortcutAction(action, false, {
            getRepoState: () => makeState(),
            repo,
            dispatchSurfaceAction: () => false,
            askConfirm: vi.fn(async () => true),
            askText: vi.fn(async () => "  feat/new-branch  "),
            reportFailure: report,
            openCommandPalette: vi.fn(),
          });

          expect(handled).toBe(true);
          await flushMicrotasks();

          expect(report).toHaveBeenCalledTimes(1);
          expect(report).toHaveBeenCalledWith(outcome, expectedWhat);
          const toasts = get(toastStore);
          expect(toasts).toHaveLength(1);
          expect(toasts[0].kind).toBe("error");
        }
      },
    );

    it("does not double-toast already-surfaced failures", async () => {
      const surfaced: MutationOutcome = { ok: false, error: "already shown", surfaced: true };
      const ok = await runGitShortcutMutation(async () => surfaced, "Couldn't push");
      expect(ok).toBe(false);
      expect(get(toastStore)).toHaveLength(0);
    });

    it("surfaces empty-stash and stashFailed errors from stashPop", async () => {
      for (const error of [
        "Nothing is stashed.",
        "The stash list couldn't be read, so popping it would target the wrong entry.",
      ]) {
        toastStore.clear();
        const repo = makeRepo({
          stashPop: vi.fn(async () => ({ ok: false, error })),
        });
        const handled = dispatchGitShortcutAction("git.stash_pop", false, {
          getRepoState: () => makeState(),
          repo,
          openCommandPalette: vi.fn(),
        });
        expect(handled).toBe(true);
        await flushMicrotasks();

        const toasts = get(toastStore);
        expect(toasts).toHaveLength(1);
        expect(toasts[0].kind).toBe("error");
        expect(toasts[0].message).toContain("Couldn't pop the stash");
        expect(toasts[0].message).toContain(error);
      }
    });

    it("discards the selected file into a stash entry when Git can hold it", async () => {
      const files = [{ path: "src/main.ts", kind: "modified" as const, token: "t" }];
      const repo = makeRepo({
        previewDiscard: vi.fn(async () => ({ checkout: TARGET.path, files, left: [] })),
      });
      dispatchGitShortcutAction("git.discard_changes", false, {
        getRepoState: () => makeState(),
        repo,
        dispatchSurfaceAction: () => false,
        askConfirm: vi.fn(async () => true),
        openCommandPalette: vi.fn(),
      });
      await flushMicrotasks();
      expect(repo.previewDiscard).toHaveBeenCalledWith(false, TARGET, "src/main.ts");
      expect(repo.discardChangesBatch).toHaveBeenCalledWith(files, TARGET);
      expect(repo.discardChanges).not.toHaveBeenCalled();
    });

    it("skips discardChanges and createBranch when the user cancels or enters whitespace", async () => {
      const repo = makeRepo();
      const report = vi.fn(() => true);
      const deps: GitShortcutDeps = {
        getRepoState: () => makeState(),
        repo,
        dispatchSurfaceAction: () => false,
        askConfirm: vi.fn(async () => false),
        askText: vi.fn(async () => "   "),
        reportFailure: report,
        openCommandPalette: vi.fn(),
      };

      expect(dispatchGitShortcutAction("git.discard_changes", false, deps)).toBe(true);
      expect(dispatchGitShortcutAction("git.create_branch", false, deps)).toBe(true);
      await flushMicrotasks();

      expect(repo.discardChanges).not.toHaveBeenCalled();
      expect(repo.createBranch).not.toHaveBeenCalled();
      expect(report).not.toHaveBeenCalled();
    });
  });

  describe("quick commit, amend commit, and branch checkout", () => {
    it("opens CommandPalette directly with '@' for git.checkout_branch", () => {
      const openCommandPalette = vi.fn();
      const handled = dispatchGitShortcutAction("git.checkout_branch", false, {
        getRepoState: () => makeState(),
        dispatchSurfaceAction: () => false,
        openCommandPalette,
      });

      expect(handled).toBe(true);
      expect(openCommandPalette).toHaveBeenCalledTimes(1);
      expect(openCommandPalette).toHaveBeenCalledWith("@");
    });

    it("lets a visible surface consume git.checkout_branch before opening the palette", () => {
      const openCommandPalette = vi.fn();
      const handled = dispatchGitShortcutAction("git.checkout_branch", false, {
        getRepoState: () => makeState(),
        dispatchSurfaceAction: () => true,
        openCommandPalette,
      });

      expect(handled).toBe(true);
      expect(openCommandPalette).not.toHaveBeenCalled();
    });

    it("toggles amend mode and triggers quick commit when a repository is open", async () => {
      const repo = makeRepo();
      const toastInfo = vi.fn();
      const promptQuickCommit = vi.fn(async () => undefined);
      const deps: GitShortcutDeps = {
        getRepoState: () => makeState({ isAmending: false }),
        repo,
        toastInfo,
        promptQuickCommit,
        openCommandPalette: vi.fn(),
      };

      expect(dispatchGitShortcutAction("git.amend_commit", false, deps)).toBe(true);
      expect(repo.setAmending).toHaveBeenCalledWith(true);
      expect(toastInfo).toHaveBeenCalledWith("Amend commit mode enabled.");

      expect(
        dispatchGitShortcutAction("git.amend_commit", false, {
          getRepoState: () => makeState({ isAmending: true }),
          repo,
          openCommandPalette: vi.fn(),
        }),
      ).toBe(true);
      expect(repo.setAmending).toHaveBeenCalledWith(false);
      expect(get(toastStore).at(-1)?.message).toBe("Amend commit mode disabled.");

      // Default getRepoState reads repoStore (no repository open in fresh test state).
      expect(dispatchGitShortcutAction("git.fetch", false, { openCommandPalette: vi.fn() })).toBe(false);

      expect(dispatchGitShortcutAction("git.quick_commit", false, deps)).toBe(true);
      await flushMicrotasks();
      expect(promptQuickCommit).toHaveBeenCalledTimes(1);
    });

    it("returns fromLeader without running actions when no repository is open", () => {
      const repo = makeRepo();
      const openCommandPalette = vi.fn();
      const promptQuickCommit = vi.fn(async () => undefined);
      const deps: GitShortcutDeps = {
        getRepoState: () => makeState({ currentPath: null }),
        repo,
        promptQuickCommit,
        openCommandPalette,
      };

      for (const action of [
        "git.quick_commit",
        "git.amend_commit",
        "git.fetch",
        "git.pull",
        "git.push",
        "git.stash_save",
        "git.stash_pop",
        "git.create_branch",
        "git.checkout_branch",
      ]) {
        expect(dispatchGitShortcutAction(action, false, deps)).toBe(false);
        expect(dispatchGitShortcutAction(action, true, deps)).toBe(true);
      }

      expect(repo.fetch).not.toHaveBeenCalled();
      expect(openCommandPalette).not.toHaveBeenCalled();
      expect(promptQuickCommit).not.toHaveBeenCalled();
    });
  });
});
