// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What dropping files on a dock pane does. One decision for the highlight and
 * for the drop, so the words over a pane are what happens on release.
 */

import { relativeToRepo } from "./dropFormatting";
import type { DropRegion } from "./dropZoneRegistry";
import { isPromptLauncher } from "./launchRequests";
import type { TabKind } from "./tabs";

export type FileDropPlan =
  /** Open the file in a pane of its own at that edge. */
  | { kind: "split"; path: string; checkout: string; direction: "row" | "col"; position: "before" | "after" }
  /** Show the file in this file pane. */
  | { kind: "open"; path: string; checkout: string }
  /** Type the paths into this pane's session. */
  | { kind: "insert" }
  /** This pane takes no text: type them into the session a send goes to. */
  | { kind: "send" };

export interface FileDropInput {
  launcher: TabKind;
  paths: readonly string[];
  filesOnly: boolean;
  region: DropRegion;
  /** The checkouts the dock knows, the pane's own first. */
  checkouts: readonly string[];
}

/** The one dropped path as a file of `checkout`, or null when it is not one. */
export function soleFileIn(paths: readonly string[], filesOnly: boolean, checkout: string): string | null {
  if (!filesOnly || paths.length !== 1) return null;
  const relative = relativeToRepo(paths[0], checkout);
  return relative && relative !== "." ? relative : null;
}

/**
 * The checkout the one dropped file is in, and its path there. A worktree can
 * lie inside the repository it belongs to, so the innermost one wins.
 */
export function locateSoleFile(
  paths: readonly string[],
  filesOnly: boolean,
  checkouts: readonly string[],
): { checkout: string; path: string } | null {
  let found: { checkout: string; path: string } | null = null;
  for (const checkout of checkouts) {
    const path = soleFileIn(paths, filesOnly, checkout);
    if (path && (!found || path.length < found.path.length)) found = { checkout, path };
  }
  return found;
}

export function planFileDrop(input: FileDropInput): FileDropPlan {
  const { launcher, region } = input;
  const file = locateSoleFile(input.paths, input.filesOnly, input.checkouts);
  if (file && region !== "center") {
    return {
      kind: "split",
      ...file,
      direction: region === "left" || region === "right" ? "row" : "col",
      position: region === "left" || region === "top" ? "before" : "after",
    };
  }
  if (launcher === "file") return file ? { kind: "open", ...file } : { kind: "send" };
  return launcher === "browser" ? { kind: "send" } : { kind: "insert" };
}

/** The words shown over the pane while the files are held there. */
export function describeFileDrop(plan: FileDropPlan, count: number, session: { launcher: TabKind; label: string }): string {
  const paths = count > 1 ? `${count} paths` : "path";
  switch (plan.kind) {
    case "split":
      return "Split & open file";
    case "open":
      return "Open file in pane";
    case "send":
      return `Send ${paths} to a session`;
    case "insert":
      return isPromptLauncher(session.launcher)
        ? `Attach ${count > 1 ? `${count} files` : "@path"} to ${session.label}`
        : `Insert ${paths} into shell`;
  }
}
