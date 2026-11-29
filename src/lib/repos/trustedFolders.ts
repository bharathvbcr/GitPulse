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
 * What a trusted folder does, in the words the system dialog uses too. It is a
 * larger decision than trusting one repository and has to read like one.
 */
export const TRUSTED_FOLDER_TRADE =
  "Every repository inside a trusted folder, including ones added later, can run its hooks, scripts and tools, and agents are allowed to start in it. Trust a folder only if you trust everyone who can put a repository there.";

/**
 * What removing a folder does, as the backend defines it: repositories inside
 * fall back to whatever else admits them, and an "always ask" recorded for one
 * of them still holds.
 */
export function removedFolderMessage(folder: string): string {
  return `Stopped trusting ${folder}. Repositories inside it fall back to whatever else admits them, and may ask for approval again.`;
}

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
