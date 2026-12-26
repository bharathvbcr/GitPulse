// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Turns each provider's answer into palette rows, and composes the mixed list
 * the palette opens on.
 */
import { get } from "svelte/store";
import FileCode from "@lucide/svelte/icons/file-code";
import GitBranch from "@lucide/svelte/icons/git-branch";
import GitCommit from "@lucide/svelte/icons/git-commit";
import Search from "@lucide/svelte/icons/search";
import TextSearch from "@lucide/svelte/icons/text-search";
import type { BranchInfo } from "../branches/types";
import { checkoutNameFor } from "../branches/groupBranches";
import type { CodeintelSymbolHit } from "../codeintel/types";
import { openInPreferredEditor } from "../desktop/openInEditor";
import { clearExplorerBrowseFolder } from "../files/explorerFolder";
import { stripLocationSuffix } from "../files/fileQuery";
import { requestReveal } from "../files/revealRequests";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import type { ContentMatch } from "../search/types";
import { repoStore, type RepoState } from "../stores/repoStore";
import { worktreeUnavailable } from "./catalog";
import type { PaletteFileReport } from "./files";
import { DETAIL, SCATTERED_CEILING, SCATTERED_NOISE } from "./match";
import { rankScored, type Frecency, type PaletteItem, type PaletteMode, type Ranking } from "./model";
import { workspaceRoot, type SearchResult } from "./search";

export interface FileTarget {
  text: string;
  line: number | null;
  column: number | null;
}

/** Splits `model.ts:42:7`, `model.ts#L42` or `model.ts(42,7)` into a name and a place in it. */
export function parseFileTarget(text: string): FileTarget {
  const other = /^(\S.*?)(?:#L(\d+)(?:-L?\d+)?|\((\d+)(?:,\s*(\d+))?\):?)$/.exec(text);
  // `model.ts:` and `model.ts:42:` are a number about to be typed, or how a compiler ends a place.
  const open = text.replace(/(?<=[^:\s]):$/, "");
  const target = stripLocationSuffix(other ? `${other[1]}:${other[2] ?? other[3]}${other[4] ? `:${other[4]}` : ""}` : open, false);
  return target.line !== null ? target : { text: open, line: null, column: null };
}

/** Opens a file of the repository on screen in Explorer, at a line when one is named. */
export function openFile(path: string, line: number | null = null, column: number | null = null) {
  clearExplorerBrowseFolder();
  if (line !== null) requestReveal(path, line, column);
  repoStore.selectFilePath(path);
  repoStore.setActiveTab("code", "explorer");
}

/** What a file row of any kind shares: its logo, ⌘↵ and ⇧↵. */
function fileRow(repoPath: string, path: string, line: number | null, column: number | null) {
  return {
    filePath: path,
    icon: FileCode,
    copy: { text: line === null ? path : `${path}:${line}`, what: "path" },
    openInEditor: () => openInPreferredEditor(repoPath, path, { line: line ?? undefined, column: column ?? undefined }),
    action: () => openFile(path, line, column),
  };
}

const FILE_REASONS: Readonly<Record<string, string>> = { recent: "Recent", changed: "Changed", nearby: "Nearby" };

export function fileItems(repoPath: string, report: PaletteFileReport | null, target: FileTarget): PaletteItem[] {
  return (report?.hits ?? []).map((hit) => {
    const name = hit.path.lastIndexOf("/") + 1;
    return {
      ...fileRow(repoPath, hit.path, target.line, target.column),
      id: `file:${repoPath}:${hit.path}`,
      label: hit.path.slice(name),
      labelMarks: hit.positions.filter((at) => at >= name).map((at) => at - name),
      description: target.line === null ? hit.path : `${hit.path}:${target.line}`,
      descriptionMarks: hit.positions,
      category: FILE_REASONS[hit.reason ?? ""] ?? "File",
      source: "files" as const,
    };
  });
}

/** Files opened from the palette before, for the index to rank by: usage ids carry the path. */
export function filesFromHistory(history: Frecency, repoPath: string): string[] {
  const prefix = `file:${repoPath}:`;
  return [...history]
    .filter(([id]) => id.startsWith(prefix))
    .sort((a, b) => b[1].lastUsed - a[1].lastUsed)
    .map(([id]) => id.slice(prefix.length));
}

export function symbolItems(repoPath: string, hits: readonly CodeintelSymbolHit[]): PaletteItem[] {
  return hits.map((hit) => ({
    ...fileRow(repoPath, hit.file_path, hit.span_start_line || null, null),
    id: `symbol:${repoPath}:${hit.file_path}:${hit.symbol_name}:${hit.span_start_line}`,
    label: hit.symbol_name,
    description: `${hit.kind} · ${hit.file_path}:${hit.span_start_line}`,
    category: "Code Intelligence",
    source: "symbols",
  }));
}

export function textItems(repoPath: string, matches: readonly ContentMatch[]): PaletteItem[] {
  return matches.map((match) => ({
    ...fileRow(repoPath, match.path, match.line, match.column),
    id: `text:${repoPath}:${match.path}:${match.line}:${match.column}`,
    label: match.text.trim() || "(blank)",
    description: `${match.path}:${match.line}`,
    category: "Text",
    icon: TextSearch,
    source: "text",
  }));
}

async function openWorkspaceHit(root: string, filePath: string, line: number | null) {
  const opened = await repoStore.openRepo(root);
  const current = get(repoStore);
  if (!opened || !current.currentPath || !sameRepo(root, current.currentPath, { caseInsensitive: isCaseInsensitiveFs() })) {
    throw Error(current.error || "The target repository couldn't be opened. No file was selected.");
  }
  openFile(filePath, line);
}

export function workspaceItems({ workspace, repos }: Pick<SearchResult, "workspace" | "repos">): PaletteItem[] {
  return workspace.map((hit) => {
    const root = workspaceRoot(hit.repo, repos);
    return {
      id: `ws:${hit.repo}:${hit.file_path}:${hit.symbol_name}:${hit.span_start_line}`,
      label: hit.symbol_name,
      description: `${hit.repo} · ${hit.kind} · ${hit.file_path}:${hit.span_start_line}`,
      filePath: hit.file_path,
      category: "Workspace symbols",
      icon: FileCode,
      source: "workspace",
      copy: { text: `${hit.file_path}:${hit.span_start_line}`, what: "path" },
      disabledReason: root ? undefined : `The workspace registry cannot uniquely resolve ${hit.repo}. Open Map to repair its registration.`,
      action: () => { if (root) return openWorkspaceHit(root, hit.file_path, hit.span_start_line || null); },
    };
  });
}

function branchDetail(branch: BranchInfo, pr: { number: number; title: string } | null | undefined) {
  const detail = branch.is_current ? "Current branch" : `${branch.last_author} · ${branch.last_summary}`;
  return pr ? { description: `#${pr.number} · ${detail}`, keywords: pr.title } : { description: detail };
}

/** `headOf` names the pull request a branch is the head of: its row says so, and its title finds it too. */
export function branchItems(
  state: RepoState,
  headOf: (branch: BranchInfo) => { number: number; title: string } | null | undefined = () => null,
): PaletteItem[] {
  const unavailable = worktreeUnavailable(state);
  return state.branches.map((branch: BranchInfo) => ({
    id: `branch:${state.currentPath}:${branch.name}`,
    label: branch.name,
    ...branchDetail(branch, headOf(branch)),
    category: branch.is_remote ? "Remote branches" : "Local branches",
    icon: GitBranch,
    source: "branches",
    copy: { text: branch.name, what: "branch name" },
    disabledReason: branch.is_current ? "This branch is already checked out." : unavailable,
    action: () => repoStore.checkoutBranch(checkoutNameFor(branch)),
  }));
}

export function commitItems(repoPath: string, commits: ReadonlyArray<{ id: string; summary: string; author_name: string; author_email: string }>): PaletteItem[] {
  return commits.map((commit) => ({
    id: `commit:${repoPath}:${commit.id}`,
    label: commit.summary,
    description: `${commit.id.slice(0, 8)} · ${commit.author_name}`,
    keywords: `${commit.id} ${commit.author_email}`,
    category: "Loaded commits",
    icon: GitCommit,
    source: "commits",
    copy: { text: commit.id, what: "commit hash" },
    action: async () => {
      await repoStore.selectCommitDiff(commit.id);
      repoStore.setActiveTab("history", "diff");
    },
  }));
}

/** Rows each kind may take in the mixed list; the rest are one step away. */
export const MIXED_LIMITS = { commands: 6, files: 8, branches: 4, commits: 4, symbols: 5, text: 5 } as const;
/** A symbol is a single identifier; anything else is not worth asking the index about. */
export const looksLikeSymbol = (text: string) => /^[\p{L}_$][\p{L}\p{N}_$.:]{2,}$/u.test(text);
export const looksLikePath = (text: string) => /[\\/]|\.\w+/.test(text);

export interface MixedSources {
  text: string;
  commands: Ranking<PaletteItem>;
  files: { items: PaletteItem[]; total: number; best: number };
  branches: Ranking<PaletteItem>;
  commits: Ranking<PaletteItem>;
  symbols: PaletteItem[];
  matches: PaletteItem[];
  /** Switches to one mode, keeping what was typed. */
  more: (mode: PaletteMode) => void;
}

/** Whether a file, branch or commit has what was typed in one piece, which leaves guesses at a command as noise. */
export function namesSomething({ files, branches, commits }: Pick<MixedSources, "branches" | "commits"> & { files: { best: number } }): boolean {
  return Math.max(files.best, branches.rows[0]?.score ?? 0, commits.rows[0]?.score ?? 0) >= SCATTERED_CEILING;
}

/**
 * The mixed list: a few rows of every kind under headings, the kind with the
 * best match first. Symbols and text come from slower searches, so they are
 * always last: an answer arriving late never moves a row above it.
 */
export function composeMixed(sources: MixedSources): PaletteItem[] {
  const ranked = (mode: "commands" | "branches" | "commits", group: string, ranking: Ranking<PaletteItem>) => ({
    mode,
    group,
    items: ranking.rows.map(({ item }) => item),
    total: ranking.rows.length,
    best: ranking.rows[0]?.score ?? -1,
  });
  const commands = !namesSomething(sources) ? sources.commands
    : { ...sources.commands, rows: sources.commands.corrected ? [] : sources.commands.rows.filter(({ score }) => score >= SCATTERED_NOISE) };
  const files = { mode: "files" as const, group: "Files", ...sources.files };
  // A name with a dot or a slash in it is a file's, whatever else it resembles.
  if (looksLikePath(sources.text)) files.best += 3 * DETAIL;
  const sections = [
    ranked("commands", "Commands", commands),
    files,
    ranked("branches", "Branches", sources.branches),
    ranked("commits", "Commits", sources.commits),
  ]
    .filter(({ items }) => items.length > 0)
    // Within half a tier the order above decides, so near ties do not flicker.
    .sort((a, b) => Math.round(b.best / 50) - Math.round(a.best / 50));
  const late = [
    { mode: "symbols" as const, group: "Symbols", items: sources.symbols, total: sources.symbols.length },
    { mode: "text" as const, group: "Text in files", items: sources.matches, total: sources.matches.length },
  ];
  return [...sections, ...late].flatMap(({ mode, group, items, total }) => {
    const limit = MIXED_LIMITS[mode];
    const rows: PaletteItem[] = items.slice(0, limit).map((item) => ({ ...item, group, source: item.source ?? mode }));
    // Symbols and text were asked for only as many rows as are shown.
    const partial = mode === "symbols" || mode === "text" ? total >= limit : total > limit;
    if (partial) {
      rows.push({
        id: `more:${mode}`,
        label: mode === "symbols" || mode === "text" ? `More ${group.toLowerCase()}…` : `All ${total.toLocaleString("en-US")} matching ${group.toLowerCase()}…`,
        category: "Show all",
        icon: Search,
        group,
        source: "help",
        keepOpen: true,
        action: () => sources.more(mode),
      });
    }
    return rows;
  });
}

/** What the palette shows before anything is typed. */
export function composeStart(suggested: PaletteItem[], files: PaletteItem[], commands: PaletteItem[], history: Frecency): PaletteItem[] {
  const shown = new Set(suggested.map(({ id }) => id));
  const ranked = rankScored(commands.filter(({ id }) => !shown.has(id)), "", history).rows.map(({ item }) => item);
  const recent = ranked.filter((item) => history.has(item.id) && !item.disabledReason).slice(0, 5);
  const recentIds = new Set(recent.map(({ id }) => id));
  return [
    ...suggested.map((item) => ({ ...item, group: "Suggested now" })),
    ...recent.map((item) => ({ ...item, group: "Recently used" })),
    ...files.slice(0, 6).map((item) => ({ ...item, group: "Files you are working on" })),
    ...ranked.filter(({ id }) => !recentIds.has(id)).map((item) => ({ ...item, group: "All commands" })),
  ];
}
