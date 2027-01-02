import { get } from "svelte/store";
import { runFileDiscard, type FileDiscardFlow } from "../files/discardFlow";
import type { FileStatus, MutationOutcome, MutationTarget, SelectionKind } from "../repos/storeTypes";
import { dispatchKeymapSurfaceAction } from "../stores/keymapStore";
import { askConfirm, askText } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";

export type GitShortcutAction =
  | "git.stage_file"
  | "git.unstage_file"
  | "git.discard_changes"
  | "git.quick_commit"
  | "git.undo_op"
  | "git.redo_op"
  | "git.amend_commit"
  | "git.fetch"
  | "git.pull"
  | "git.push"
  | "git.stash_save"
  | "git.stash_pop"
  | "git.create_branch"
  | "git.checkout_branch";

const GIT_SHORTCUT_ACTIONS: ReadonlySet<string> = new Set<GitShortcutAction>([
  "git.stage_file",
  "git.unstage_file",
  "git.discard_changes",
  "git.quick_commit",
  "git.undo_op",
  "git.redo_op",
  "git.amend_commit",
  "git.fetch",
  "git.pull",
  "git.push",
  "git.stash_save",
  "git.stash_pop",
  "git.create_branch",
  "git.checkout_branch",
]);

export function isGitShortcutAction(action: string): action is GitShortcutAction {
  return GIT_SHORTCUT_ACTIONS.has(action);
}

export interface GitShortcutRepoState {
  currentPath: string | null;
  selectedFilePath: string | null;
  selectionKind: SelectionKind;
  statuses: readonly Pick<FileStatus, "path">[];
  isAmending: boolean;
}

export interface GitShortcutRepoApi extends Omit<FileDiscardFlow["store"], "discardChanges"> {
  captureTarget: () => MutationTarget | null;
  stageFile: (filePath: string) => Promise<MutationOutcome>;
  unstageFile: (filePath: string) => Promise<MutationOutcome>;
  discardChanges: (filePath: string, target?: MutationTarget | null) => Promise<MutationOutcome>;
  setAmending: (amending: boolean) => void;
  fetch: (remote?: string, target?: MutationTarget | null) => Promise<MutationOutcome>;
  pull: (
    remote?: string,
    branch?: string,
    rebase?: boolean,
    target?: MutationTarget | null,
  ) => Promise<MutationOutcome>;
  push: (
    remote?: string,
    branch?: string,
    force?: boolean,
    target?: MutationTarget | null,
  ) => Promise<MutationOutcome>;
  stashSave: (
    message?: string,
    stashOptions?: never,
    target?: MutationTarget | null,
  ) => Promise<MutationOutcome>;
  stashPop: (target?: MutationTarget | null) => Promise<MutationOutcome>;
  undoLastOp?: (target?: MutationTarget | null) => Promise<MutationOutcome>;
  redoLastOp?: (target?: MutationTarget | null) => Promise<MutationOutcome>;
  createBranch: (
    name: string,
    startPoint?: string,
    target?: MutationTarget | null,
  ) => Promise<MutationOutcome>;
}

export interface GitShortcutDeps {
  getRepoState?: () => GitShortcutRepoState;
  repo?: GitShortcutRepoApi;
  dispatchSurfaceAction?: (action: string) => boolean;
  askConfirm?: typeof askConfirm;
  askText?: typeof askText;
  toastInfo?: (message: string) => void;
  reportFailure?: (outcome: MutationOutcome, what: string) => boolean;
  promptQuickCommit?: () => Promise<unknown>;
  openCommandPalette: (initialQuery?: string) => void;
}

/**
 * Fallback file staging/unstaging/discard may only target a live working-tree
 * file selection whose path is currently present in `statuses`. Historical
 * commit, range, and branch-comparison views also populate `selectedFilePath`,
 * so `selectionKind === "file"` must hold before touching the working tree.
 */
export function canRunWorkingTreeFileShortcut(
  state: Pick<GitShortcutRepoState, "currentPath" | "selectedFilePath" | "selectionKind" | "statuses">,
): state is Pick<GitShortcutRepoState, "currentPath" | "selectionKind" | "statuses"> & {
  currentPath: string;
  selectedFilePath: string;
} {
  if (!state.currentPath || !state.selectedFilePath) return false;
  if (state.selectionKind !== "file") return false;
  return state.statuses.some((entry) => entry.path === state.selectedFilePath);
}

/**
 * Awaits a Git mutation and surfaces any unsurfaced failure or refused
 * tab-switch outcome through `reportFailure`.
 */
export async function runGitShortcutMutation(
  run: () => Promise<MutationOutcome>,
  what: string,
  report: (outcome: MutationOutcome, what: string) => boolean = reportFailure,
): Promise<boolean> {
  const outcome = await run();
  return report(outcome, what);
}

function readDefaultRepoState(): GitShortcutRepoState {
  return get(repoStore);
}

function defaultToastInfo(message: string): void {
  toastStore.info(message);
}

async function defaultPromptQuickCommit(): Promise<unknown> {
  const { promptQuickCommit } = await import("../commit/quickCommit");
  return promptQuickCommit();
}

/**
 * Dispatches fallback execution for all global Git workflow shortcuts.
 * Returns `null` when `action` is not a global Git shortcut, or a boolean
 * indicating whether the shortcut was consumed.
 */
export function dispatchGitShortcutAction(
  action: string,
  fromLeader: boolean,
  deps: GitShortcutDeps,
): boolean | null {
  if (!isGitShortcutAction(action)) return null;

  const getState = deps.getRepoState ?? readDefaultRepoState;
  const repo = deps.repo ?? repoStore;
  const dispatchSurface = deps.dispatchSurfaceAction ?? dispatchKeymapSurfaceAction;
  const confirm = deps.askConfirm ?? askConfirm;
  const promptText = deps.askText ?? askText;
  const notifyInfo = deps.toastInfo ?? defaultToastInfo;
  const report = deps.reportFailure ?? reportFailure;
  const quickCommit = deps.promptQuickCommit ?? defaultPromptQuickCommit;
  const state = getState();

  switch (action) {
    case "git.stage_file": {
      if (dispatchSurface(action)) return true;
      if (canRunWorkingTreeFileShortcut(state)) {
        const filePath = state.selectedFilePath;
        void runGitShortcutMutation(() => repo.stageFile(filePath), "Couldn't stage the file", report);
        return true;
      }
      return fromLeader;
    }
    case "git.unstage_file": {
      if (dispatchSurface(action)) return true;
      if (canRunWorkingTreeFileShortcut(state)) {
        const filePath = state.selectedFilePath;
        void runGitShortcutMutation(() => repo.unstageFile(filePath), "Couldn't unstage the file", report);
        return true;
      }
      return fromLeader;
    }
    case "git.discard_changes": {
      if (dispatchSurface(action)) return true;
      if (canRunWorkingTreeFileShortcut(state)) {
        const filePath = state.selectedFilePath;
        void runFileDiscard({ store: repo, ask: confirm, say: toastStore.add, report, path: filePath });
        return true;
      }
      return fromLeader;
    }
    case "git.quick_commit":
      if (!state.currentPath) return fromLeader;
      void quickCommit();
      return true;
    case "git.undo_op":
      if (!state.currentPath || !repo.undoLastOp) return fromLeader;
      void runGitShortcutMutation(() => repo.undoLastOp!(), "Couldn't undo the Git operation", report);
      return true;
    case "git.redo_op":
      if (!state.currentPath || !repo.redoLastOp) return fromLeader;
      void runGitShortcutMutation(() => repo.redoLastOp!(), "Couldn't redo the Git operation", report);
      return true;
    case "git.amend_commit": {
      if (!state.currentPath) return fromLeader;
      const nextAmending = !state.isAmending;
      repo.setAmending(nextAmending);
      notifyInfo(nextAmending ? "Amend commit mode enabled." : "Amend commit mode disabled.");
      return true;
    }
    case "git.fetch":
      if (!state.currentPath) return fromLeader;
      void runGitShortcutMutation(() => repo.fetch(), "Couldn't fetch", report);
      return true;
    case "git.pull":
      if (!state.currentPath) return fromLeader;
      void runGitShortcutMutation(() => repo.pull(), "Couldn't pull", report);
      return true;
    case "git.push":
      if (!state.currentPath) return fromLeader;
      void runGitShortcutMutation(() => repo.push(), "Couldn't push", report);
      return true;
    case "git.stash_save":
      if (!state.currentPath) return fromLeader;
      void runGitShortcutMutation(() => repo.stashSave(), "Couldn't save the stash", report);
      return true;
    case "git.stash_pop":
      if (!state.currentPath) return fromLeader;
      void runGitShortcutMutation(() => repo.stashPop(), "Couldn't pop the stash", report);
      return true;
    case "git.create_branch": {
      if (!state.currentPath) return fromLeader;
      const target = repo.captureTarget();
      void promptText({
        title: "Create branch",
        message: "New branch name",
        placeholder: "feat/name",
        confirmLabel: "Create",
      }).then((name) => {
        const trimmed = name?.trim();
        if (trimmed) {
          return runGitShortcutMutation(
            () => repo.createBranch(trimmed, undefined, target),
            "Couldn't create the branch",
            report,
          );
        }
        return false;
      });
      return true;
    }
    case "git.checkout_branch":
      if (!state.currentPath) return fromLeader;
      if (dispatchSurface(action)) return true;
      deps.openCommandPalette("@");
      return true;
  }
}
