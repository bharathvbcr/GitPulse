/**
 * Opens a file named from a rendered note: a link in its body, or one of its
 * backlinks. One route for both, so every way of leaving a note lands in the
 * pane that shows it (`openLinkedFile`), with the Code page as the route for
 * a note no pane hosts.
 */

import { get } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import { resolvePathTarget } from "./explorerFolder";
import type { MarkdownNote } from "./markdownLinks";
import { openLinkedFile, type LinkedFileTarget, type NoteFileHost } from "./pendingAnchor";
import { requestReveal } from "./revealRequests";

/** Returns what to tell the reader when nothing opened, otherwise `null`. */
export function openFileFromNote(
  note: MarkdownNote,
  target: LinkedFileTarget,
  host?: NoteFileHost | null,
): string | null {
  const state = get(repoStore);
  return openLinkedFile(note, target, {
    host,
    codeRepoPath: state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? "",
    openInCode: (path, line, column) => {
      if (line !== null) requestReveal(path, line, column);
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code");
    },
  });
}

/** What the link's target is on disk, as far as the click needs to know. */
export interface LinkedTargetProbe {
  exists: boolean;
  targetKind?: string | null;
}

/**
 * Opens what a link in the note's body names, after asking what it is.
 *
 * A link's text cannot say whether `docs` is a file or a folder, nor whether
 * `old/guide.md` still exists, and a viewer handed either shows a read error
 * in place of the note the reader was in. So the target is looked at first: a
 * folder and a missing file are answered where the click was made. A probe
 * that could not run decides nothing, and the file is opened as before, where
 * its own read reports what is wrong.
 */
export async function openLinkFromNote(
  note: MarkdownNote,
  target: LinkedFileTarget,
  host?: NoteFileHost | null,
  probe: (path: string, baseDir: string) => Promise<LinkedTargetProbe> = resolvePathTarget,
): Promise<string | null> {
  let found: LinkedTargetProbe | null;
  try {
    found = await probe(target.path, note.repoPath);
  } catch {
    found = null;
  }
  if (found?.exists && found.targetKind === "directory") return `${target.path} is a folder; Waylode opens files.`;
  if (found && !found.exists) return `${target.path} isn't in this repository.`;
  return openFileFromNote(note, target, host);
}
