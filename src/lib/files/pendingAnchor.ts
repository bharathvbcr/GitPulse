// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The `#section` of a cross-file Markdown link, carried across the file
 * switch it causes.
 *
 * `repoStore.selectFilePath` records which file is open and nothing else, and
 * the viewer that renders it mounts later, so the fragment has nowhere to
 * ride. A single pending slot, keyed by repository and path and expiring on
 * its own, lets the viewer that renders exactly that file scroll to it once:
 * a request for a file that never shows a document (an image, a binary) must
 * not scroll the next note the user happens to open.
 */

import type { MarkdownNote } from "./markdownLinks";

/** Long enough for the file read and render; short enough to be gone after. */
export const PENDING_ANCHOR_TTL_MS = 5000;

interface Pending {
  repoPath: string;
  path: string;
  fragment: string;
  expiresAt: number;
}

let pending: Pending | null = null;

export function requestAnchor(
  repoPath: string,
  path: string,
  fragment: string | null,
  now: number = Date.now(),
): void {
  pending = fragment ? { repoPath, path, fragment, expiresAt: now + PENDING_ANCHOR_TTL_MS } : null;
}

/** The fragment waiting for this file, consumed; otherwise `null`. */
export function takeAnchor(repoPath: string, path: string, now: number = Date.now()): string | null {
  const wanted = pending;
  if (!wanted || wanted.repoPath !== repoPath || wanted.path !== path) return null;
  pending = null;
  return now <= wanted.expiresAt ? wanted.fragment : null;
}

/**
 * Opens `path` and remembers where in it to land. The anchor is recorded
 * first, so a viewer that renders synchronously on selection still finds it.
 */
export function openFileAtAnchor(
  select: (path: string) => void,
  repoPath: string,
  path: string,
  fragment: string | null,
): void {
  requestAnchor(repoPath, path, fragment);
  select(path);
}

/** What a link in a note names: a file, and a section or a line in it. */
export interface LinkedFileTarget {
  path: string;
  /** A section of the target note; null when the link named none, or named a line. */
  fragment: string | null;
  /** 1-based line, for a `#L10` link. */
  line?: number | null;
  column?: number | null;
}

/**
 * How a pane opens a file itself (the Code page, a terminal file pane, a
 * detached preview). It returns why it left the file shut, when it did.
 */
export type NoteFileHost = (path: string, line: number | null, column: number | null) => string | void;

/** Where a file link in a rendered note may open. */
export interface LinkedFileRoutes {
  /** The pane showing the note, when it opens files itself. */
  host?: NoteFileHost | null;
  /** The repository the Code page is on: the route for a note no pane hosts. */
  codeRepoPath: string;
  openInCode: (path: string, line: number | null, column: number | null) => void;
}

/**
 * Opens the file a link in `note` names, in the pane that shows the note.
 *
 * A note is read in several panes, and each holds its own file: the Code page
 * through `repoStore`, a terminal file pane through its tab, a detached
 * preview through its window. A link that always selected the file on the
 * Code page changed a page the reader was not looking at and left the pane
 * they clicked in where it was, so the host comes first. Without one the Code
 * page is the route, and only for its own repository: `selectFilePath` acts
 * on the active tab, and a note from another checkout must not open a
 * same-named file there.
 *
 * A link to a line carries no section, so no anchor waits for it.
 *
 * Returns what to tell the reader when nothing opened, otherwise `null`.
 */
export function openLinkedFile(note: MarkdownNote, target: LinkedFileTarget, routes: LinkedFileRoutes): string | null {
  const line = target.line ?? null;
  const column = line === null ? null : (target.column ?? null);
  const fragment = line === null ? target.fragment : null;
  if (routes.host) {
    requestAnchor(note.repoPath, target.path, fragment);
    const refusal = routes.host(target.path, line, column) || null;
    // Nothing will render this file, so nothing may scroll for it.
    if (refusal) requestAnchor(note.repoPath, target.path, null);
    return refusal;
  }
  if (routes.codeRepoPath !== note.repoPath) return "Switch to this note's repository to open its files.";
  openFileAtAnchor((path) => routes.openInCode(path, line, column), note.repoPath, target.path, fragment);
  return null;
}
