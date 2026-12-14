/**
 * Lightweight native-menu pick guard and prompt-blocking rules shared by
 * `App.svelte` and `menuState.ts` without pulling the full `menuState.ts` and
 * `menuContract.ts` into the startup preload graph.
 */
import type { RepoState } from "../stores/repoStore";
import type { MenuPickGuard } from "./menuCommandsLazy";

const REPO_TAB_JUMP_IDS = [
  "repo-tab-1",
  "repo-tab-2",
  "repo-tab-3",
  "repo-tab-4",
  "repo-tab-5",
  "repo-tab-6",
  "repo-tab-7",
  "repo-tab-8",
  "repo-tab-9",
] as const;

const HELD_WHILE_PROMPTING: ReadonlySet<string> = new Set([
  "activate-repo",
  "focus-agent",
  "open",
  "open-recent",
  "open-repo",
  "close-tab",
  "next-repo-tab",
  "prev-repo-tab",
  "reopen-repo-tab",
  "clone",
  "create-branch",
  "rename-branch",
  "quick-commit",
  "stash",
  "stash-pop",
  "operation-continue",
  "operation-abort",
  "operation-skip",
  ...REPO_TAB_JUMP_IDS,
]);

export function blockedWhilePrompting(eventId: string): boolean {
  return HELD_WHILE_PROMPTING.has(eventId);
}

export function blockedWhilePromptingCommand(name: string): boolean {
  return blockedWhilePrompting(name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`));
}

export function sameMenuContext(before: RepoState, after: RepoState): boolean {
  return (
    before.currentPath === after.currentPath &&
    before.generation === after.generation &&
    before.currentBranch === after.currentBranch &&
    before.activeTabId === after.activeTabId
  );
}

export function createMenuPickGuard(deps: {
  readRepo: () => RepoState;
  quitRequested: () => boolean;
  promptOpen: () => boolean;
}): MenuPickGuard {
  return (name) => {
    const picked = deps.readRepo();
    return () =>
      !deps.quitRequested() &&
      sameMenuContext(picked, deps.readRepo()) &&
      !(deps.promptOpen() && blockedWhilePromptingCommand(name));
  };
}
