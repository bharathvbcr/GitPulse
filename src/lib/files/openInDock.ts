// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Sends files and folders from the page to the dock, opening it if it is closed. */

import { get } from "svelte/store";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { soleFileIn } from "../terminal/fileDropPlan";
import { TERMINAL_SESSION_CANCELED, terminalLaunchRequests } from "../terminal/launchRequests";
import { formatError } from "../ui/formatError";

/** Opens `path` of `checkout` in the dock. False after saying why it did not. */
export async function openFileInDock(path: string, checkout: string, mode: "tab" | "split"): Promise<boolean> {
  const repo = get(currentRepoPath);
  if (!repo) return false;
  const own = sameRepo(repo, checkout, { caseInsensitive: isCaseInsensitiveFs() });
  try {
    // Request first, then show the dock: the request waits for a panel that may still be loading.
    const opened = terminalLaunchRequests.requestFile(repo, path, null, null, undefined, {
      mode,
      focus: true,
      keep: true,
      ...(own ? {} : { checkout }),
    });
    repoStore.setTerminalOpen(true);
    await opened;
    return true;
  } catch (cause) {
    const reason = formatError(cause);
    if (reason !== TERMINAL_SESSION_CANCELED) toastStore.error(reason);
    return false;
  }
}

/** Files dropped where the closed dock would be: one file opens, anything else goes to a session. */
export async function dropOnClosedDock(paths: readonly string[], filesOnly: boolean): Promise<void> {
  const repo = get(currentRepoPath);
  if (!repo || paths.length === 0) return;
  const file = soleFileIn(paths, filesOnly, repo);
  if (file) {
    await openFileInDock(file, repo, "tab");
    return;
  }
  try {
    const sent = terminalLaunchRequests.requestPaths(repo, paths, repo);
    repoStore.setTerminalOpen(true);
    await sent;
  } catch (cause) {
    toastStore.error(formatError(cause));
  }
}
