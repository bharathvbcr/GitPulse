/**
 * The palette's search modes and the prefixes that pick them.
 *
 * Its own module, with no imports, because the view bar's search field caps
 * its input with `MAX_QUERY_LENGTH`, and the view bar is in the entry chunk
 * while the palette (and its model's ranking helpers) loads on demand.
 * `model.ts` re-exports all of it: one owner.
 */

import {
  DEFAULT_TERMINOLOGY_MODE,
  productCopy,
  type TerminologyMode,
} from "../ui/copy/productCopy";

export type PaletteMode = "commands" | "files" | "repositories" | "commits" | "branches" | "symbols" | "workspace" | "help";

export const MAX_QUERY_LENGTH = 256;

/**
 * Modes whose results are things on the repository page: a file opens in
 * Explorer, a branch is checked out, a commit opens in History, a symbol opens
 * its file. Running one from Fleet, Agents or Tasks (the view bar's field is
 * on those surfaces too) has to bring the repository page back, or the result
 * lands behind the surface the user is looking at. Commands carry their own
 * destination, and the Repositories and Help modes stay where they are.
 */
export function modeLandsOnRepositoryPage(mode: PaletteMode): boolean {
  return mode === "files" || mode === "symbols" || mode === "workspace" || mode === "branches" || mode === "commits";
}

export interface PaletteModeEntry {
  readonly mode: PaletteMode;
  readonly prefix: string;
  readonly label: string;
  readonly hint: string;
}

export function paletteModes(
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): readonly PaletteModeEntry[] {
  const copy = productCopy(mode);
  return [
    { mode: "commands", prefix: ">", label: "Commands", hint: "Search actions, settings and views" },
    { mode: "files", prefix: "/", label: "Files", hint: "Search repository file names and paths" },
    { mode: "repositories", prefix: "%", label: "Repositories", hint: "Switch tabs or open a recent repository" },
    { mode: "commits", prefix: "#", label: "Commits", hint: "Search loaded history by hash, message or author" },
    { mode: "branches", prefix: "@", label: "Branches", hint: "Search local and remote branches" },
    { mode: "symbols", prefix: ":", label: "Symbols", hint: "Search the active repository's code map" },
    { mode: "workspace", prefix: "::", label: "Workspace", hint: copy.palette.workspaceHint },
    { mode: "help", prefix: "?", label: "Help", hint: "Discover search modes and keyboard shortcuts" },
  ];
}

export const PALETTE_MODES: ReadonlyArray<PaletteModeEntry> = paletteModes();

export function parsePaletteQuery(query: string) {
  const trimmed = query.trim().slice(0, MAX_QUERY_LENGTH);
  let mode: PaletteMode = "commands";
  let prefix = "";
  if (trimmed.startsWith("::")) { mode = "workspace"; prefix = "::"; }
  else if (trimmed.startsWith("#")) { mode = "commits"; prefix = "#"; }
  else if (trimmed.startsWith("@")) { mode = "branches"; prefix = "@"; }
  else if (trimmed.startsWith(":")) { mode = "symbols"; prefix = ":"; }
  else if (trimmed.startsWith("?")) { mode = "help"; prefix = "?"; }
  else if (trimmed.startsWith("/")) { mode = "files"; prefix = "/"; }
  else if (trimmed.startsWith("%")) { mode = "repositories"; prefix = "%"; }
  else if (trimmed.startsWith(">")) prefix = ">";
  let text = trimmed.slice(prefix.length).trim();
  const semantic = mode === "workspace" && text.endsWith("~");
  if (semantic) text = text.slice(0, -1).trim();
  return { mode, text, semantic };
}
