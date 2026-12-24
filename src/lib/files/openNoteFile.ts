// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
 * True when the probe would read `path` as written: a plain name under the
 * note's repository.
 *
 * The probe is the explorer's path resolver, made for a path a person pastes,
 * and it reads more than plain names. A link is not a pasted path: only a name
 * inside the repository is looked up, and any other is never shown to it.
 */
export function probeReadsNameAsWritten(path: string): boolean {
  if (!path || path !== path.trim()) return false;
  if (/^["'~\\/]/.test(path) || /["']$/.test(path)) return false;
  if (/^[A-Za-z]:/.test(path) || /^file:\/\//i.test(path)) return false;
  return !path.split(/[\\/]/).includes("..");
}

/**
 * Opens what a link in the note's body names, after asking what it is.
 *
 * A link's text cannot say whether `docs` is a file or a folder, nor whether
 * `old/guide.md` still exists, and a viewer handed either shows a read error
 * in place of the note the reader was in. So the target is looked at first: a
 * folder and a missing file are answered where the click was made. A probe
 * that could not run decides nothing, and the file is opened as before, where
 * its own read reports what is wrong. So does a name the probe would read as
 * something other than a file of this repository (`probeReadsNameAsWritten`):
 * the read that opens it is confined to the repository, and the probe is not.
 *
 * The answer arrives after a wait. `wanted` is asked once it is in, and a
 * click that is no longer the reader's latest (another link was clicked, or
 * the note on screen changed) opens nothing and says nothing.
 */
export async function openLinkFromNote(
  note: MarkdownNote,
  target: LinkedFileTarget,
  host?: NoteFileHost | null,
  probe: (path: string, baseDir: string) => Promise<LinkedTargetProbe> = resolvePathTarget,
  wanted: () => boolean = () => true,
): Promise<string | null> {
  let found: LinkedTargetProbe | null = null;
  if (probeReadsNameAsWritten(target.path)) {
    try {
      found = await probe(target.path, note.repoPath);
    } catch {
      found = null;
    }
    if (!wanted()) return null;
  }
  if (found?.exists && found.targetKind === "directory") return `${target.path} is a folder; Waylode opens files.`;
  if (found && !found.exists) return `${target.path} isn't in this repository.`;
  return openFileFromNote(note, target, host);
}
