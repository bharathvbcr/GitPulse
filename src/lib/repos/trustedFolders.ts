// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// Trusted folders: one approval for every repository inside a folder.
// Mirrors `repository_trust::folder`.

/** A folder as the backend would trust it, read before the person is asked. */
export interface FolderPreview {
  /** The canonical folder. */
  path: string;
  /** Opaque snapshot returned to the grant unchanged. */
  identity: string;
  /** Why this folder cannot be trusted, when it cannot. */
  refused: string | null;
  /** Whether it already is. */
  trusted: boolean;
}

/** How a folder was trusted: the desktop dialog, a terminal, or `--yes`. */
export type GrantSource = "desktop" | "cli" | "cli_scripted" | "unknown";

/** One trusted folder in the store. */
export interface FolderListing {
  folder: string;
  granted_by: GrantSource;
  /** When it was trusted, in Unix seconds; null for a record that predates the field. */
  granted_at?: number | null;
  /** False when the directory at that path is no longer the one that was approved. */
  live: boolean;
}

/**
 * Every trusted folder, and how much of the store that is
 * (`cmd_list_trusted_folders`). A list that is cut or has records that could not
 * be read is not "every folder", and says so.
 */
export interface FolderList {
  folders: FolderListing[];
  /** More records exist than were read. */
  truncated: boolean;
  /** Trusted-folder records that could not be read: they trust nothing and cannot be removed here. */
  unreadable: number;
}

/** What the list says about itself when it is not the whole store; null when it is complete. */
export function folderListNotice(list: Pick<FolderList, "truncated" | "unreadable">): string | null {
  const parts: string[] = [];
  if (list.unreadable > 0) {
    parts.push(`${list.unreadable} trusted-folder record${list.unreadable === 1 ? " is" : "s are"} unreadable and ${list.unreadable === 1 ? "trusts" : "trust"} nothing.`);
  }
  if (list.truncated) parts.push("List incomplete: more trust records exist than were read.");
  return parts.length ? parts.join(" ") : null;
}

/** A refused folder, in the backend's words, with the path in front and one full stop at the end. */
export function refusedFolderMessage(path: string, refused: string): string {
  return `${path}: ${refused.trim().replace(/\.+$/, "")}.`;
}

/** What a trusted-folder row says about a folder whose directory is no longer the approved one. */
export const FOLDER_NOT_LIVE_NOTE =
  "Missing or replaced: trusts nothing. Remove it, and add the folder again if you still trust it.";

/**
 * What the status line says after a folder was removed. Repositories in it are
 * not left unprotected or unreachable: they fall back to whatever else admits
 * them (an approval of their own, or an inert Git setup).
 */
export function folderRemovedMessage(folder: string): string {
  return `Stopped trusting ${folder}. Repositories inside it are trusted only if something else admits them.`;
}

/** What a trusted-folder grant says when the native dialog was declined or could not be drawn: nothing was granted. */
export const FOLDER_NOT_CONFIRMED = "Not trusted: the approval was not confirmed.";

/**
 * What a trusted folder does, in the words the system dialog uses too. It is a
 * larger decision than trusting one repository and has to read like one.
 */
export const TRUSTED_FOLDER_TRADE =
  "Every repository inside a trusted folder, including ones added later, can run its hooks, scripts and tools, and agents are allowed to start in it. Trust a folder only if you trust everyone who can put a repository there.";

export function folderSource(grantedBy: string): string {
  switch (grantedBy) {
    case "cli":
      return "trusted from a terminal";
    case "cli_scripted":
      return "trusted by a script";
    case "unknown":
      return "trusted by a newer version of Waylode";
    default:
      return "trusted here";
  }
}
