// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { diagnostics } from "../diagnostics/diagnostics";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";
import type { checkUpdatesFromMenu, createMenuCommands } from "./menuCommands";

/**
 * The native menu's commands, with their implementation kept out of the entry
 * chunk.
 *
 * A menu command runs only after someone picks a menu item, so `menuCommands`
 * (prompts, clipboard, Git actions, the update check) is fetched on the first
 * pick rather than at startup. The handlers returned here have the same names
 * and arguments as the real ones; each loads the module once, builds ONE
 * command set from it (its in-flight guard is per set, so a second set would
 * let a repeated pick start the same action twice) and forwards the call.
 *
 * A chunk that will not load is shown to the person and written to Diagnostics,
 * and the next pick tries again. It never turns into a silent no-op.
 */
type MenuCommands = ReturnType<typeof createMenuCommands>;
type MenuModule = { createMenuCommands: typeof createMenuCommands; checkUpdatesFromMenu: typeof checkUpdatesFromMenu };

/** Every command `createMenuCommands` returns. Typed as a full record so adding a command there fails the build until it is listed here. */
const COMMAND_NAMES: Record<keyof MenuCommands, true> = {
  fetch: true,
  pull: true,
  push: true,
  stash: true,
  stashPop: true,
  stageAll: true,
  unstageAll: true,
  quickCommit: true,
  undoOp: true,
  redoOp: true,
  createBranch: true,
  renameBranch: true,
  operationContinue: true,
  operationAbort: true,
  operationSkip: true,
  copyRepoPath: true,
  copyBranch: true,
  copyCommit: true,
  revealRepo: true,
  openRemote: true,
  clearRecents: true,
  activateRepo: true,
};

/** Every menu command the lazy set forwards, `checkUpdates` included. */
export const LAZY_MENU_COMMAND_NAMES: readonly string[] = [...Object.keys(COMMAND_NAMES), "checkUpdates"];

export type LazyMenuCommands = { [K in keyof MenuCommands]: (...args: Parameters<MenuCommands[K]>) => void } & {
  checkUpdates: () => void;
};

/**
 * What a pick was allowed against when it was made. The guard runs at the pick,
 * right after the dispatcher's own checks, and returns the test to run once the
 * chunk has arrived: false means the context moved on (another tab, a quit
 * asked for, a prompt opened for a command that starts its own) during the
 * load, so the pick is dropped with a message rather than run against whatever
 * is current by then. It is given the handler's name so it can hold the same
 * rules the dispatcher applied per item. An eager command reads its context
 * at the pick; this keeps a first, lazily loaded one from reading it later.
 */
export type MenuPickGuard = (name: string) => () => boolean;

export function createLazyMenuCommands(
  load: () => Promise<MenuModule> = () => import("./menuCommands"),
  guard?: MenuPickGuard,
): LazyMenuCommands {
  type Ready = { module: MenuModule; commands: MenuCommands };
  // One attempt is shared by every pick that arrives while it runs, and it is
  // reported once, here, so several waiting picks give one toast, not one each.
  let loaded: Promise<Ready | null> | null = null;
  const attempt = async (): Promise<Ready | null> => {
    let module: MenuModule;
    try {
      module = await load();
    } catch (error) {
      diagnostics.error("desktop:menu-commands", error);
      toastStore.error(
        `That menu command couldn't be loaded. It ships as its own chunk, so this means the install is incomplete: ${formatError(error)}`,
      );
      return null;
    }
    try {
      return { module, commands: module.createMenuCommands() };
    } catch (error) {
      // The chunk loaded; building the command set is what failed.
      diagnostics.error("desktop:menu-commands", error);
      toastStore.error(`That menu command couldn't be started: ${formatError(error)}`);
      return null;
    }
  };
  const ready = (): Promise<Ready | null> => {
    if (loaded) return loaded;
    const current: Promise<Ready | null> = attempt().then((result) => {
      // A failed attempt is forgotten so the next pick tries again.
      if (!result && loaded === current) loaded = null;
      return result;
    });
    loaded = current;
    return current;
  };
  const allowed = (valid: (() => boolean) | undefined): boolean => {
    if (!valid || valid()) return true;
    toastStore.error("The workspace changed, a prompt opened or a quit was asked for while that menu command was loading, so it did not run. Run it again if you still want it.");
    return false;
  };
  const handlers: Record<string, (...args: never[]) => void> = {};
  for (const name of Object.keys(COMMAND_NAMES) as (keyof MenuCommands)[]) {
    handlers[name] = (...args: never[]) => {
      const valid = guard?.(name);
      void ready().then((set) => {
        if (!set || !allowed(valid)) return;
        return (set.commands[name] as (...inner: never[]) => unknown)(...args);
      });
    };
  }
  handlers.checkUpdates = () => {
    const valid = guard?.("checkUpdates");
    void ready().then((set) => {
      if (set && allowed(valid)) return set.module.checkUpdatesFromMenu();
    });
  };
  return handlers as LazyMenuCommands;
}
