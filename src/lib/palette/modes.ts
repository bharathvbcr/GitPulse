/**
 * The palette's search modes and the prefixes that pick them.
 *
 * Its own module, with no imports, because the view bar's search field caps
 * its input with `MAX_QUERY_LENGTH`, and the view bar is in the entry chunk
 * while the palette (and its model's ranking helpers) loads on demand.
 * `model.ts` re-exports all of it: one owner.
 */

export type PaletteMode = "commands" | "files" | "repositories" | "commits" | "branches" | "symbols" | "workspace" | "help";
export type PaletteScope = "all" | "code" | "git" | "commands";

export const MAX_QUERY_LENGTH = 256;

/**
 * Plain-language top-level scopes shown as the command palette's four tabs.
 * Legacy punctuation prefixes (`>`, `/`, `%`, `#`, `@`, `:`, `::`, `?`) stay
 * supported as power-user shortcuts that auto-select the matching scope.
 */
export const PALETTE_SCOPES: ReadonlyArray<{ scope: PaletteScope; label: string; hint: string }> = [
  { scope: "all", label: "All", hint: "Search commands, files, symbols, branches and commits" },
  { scope: "code", label: "Code", hint: "Search repository files, code symbols and workspace symbols" },
  { scope: "git", label: "Git", hint: "Search branches, commits and Git actions" },
  { scope: "commands", label: "Commands", hint: "Search actions, views, settings and repositories" },
];

export function scopeForMode(mode: PaletteMode): PaletteScope {
  if (mode === "files" || mode === "symbols" || mode === "workspace") return "code";
  if (mode === "branches" || mode === "commits") return "git";
  return "commands";
}

/** Returns the leading legacy mode prefix if present, otherwise an empty string. */
export function detectPalettePrefix(query: string): string {
  const trimmed = query.trim().slice(0, MAX_QUERY_LENGTH);
  if (trimmed.startsWith("::")) return "::";
  if (trimmed.startsWith("#")) return "#";
  if (trimmed.startsWith("@")) return "@";
  if (trimmed.startsWith(":")) return ":";
  if (trimmed.startsWith("?")) return "?";
  if (trimmed.startsWith("/")) return "/";
  if (trimmed.startsWith("%")) return "%";
  if (trimmed.startsWith(">")) return ">";
  return "";
}

/** Strips any leading legacy mode prefix so switching scope tabs keeps the user's query text. */
export function stripPalettePrefix(query: string): string {
  const trimmed = query.trim().slice(0, MAX_QUERY_LENGTH);
  const prefix = detectPalettePrefix(trimmed);
  return prefix ? trimmed.slice(prefix.length).trimStart() : query;
}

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

export const PALETTE_MODES: ReadonlyArray<{ mode: PaletteMode; prefix: string; label: string; hint: string }> = [
  { mode: "commands", prefix: ">", label: "Commands", hint: "Search actions, settings and views" },
  { mode: "files", prefix: "/", label: "Files", hint: "Search repository file names and paths" },
  { mode: "repositories", prefix: "%", label: "Repositories", hint: "Switch tabs or open a recent repository" },
  { mode: "commits", prefix: "#", label: "Commits", hint: "Search loaded history by hash, message or author" },
  { mode: "branches", prefix: "@", label: "Branches", hint: "Search local and remote branches" },
  { mode: "symbols", prefix: ":", label: "Symbols", hint: "Search the active repository's code map" },
  { mode: "workspace", prefix: "::", label: "Workspace", hint: "Search registered repositories; append ~ for TF-IDF name ranking" },
  { mode: "help", prefix: "?", label: "Help", hint: "Discover search modes and keyboard shortcuts" },
];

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
