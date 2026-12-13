import { HANDOFF_MODEL_CHOICES } from "../terminal/agentDefaults";
import type { MaviCommandCategory, MaviCommandEntry, MaviCommandSource } from "./types";

export type TriggerKind = "/" | "@" | "&";
export type SlashCategoryFilter = "all" | MaviCommandCategory;

export interface ActiveTrigger {
  readonly kind: TriggerKind;
  readonly query: string;
  readonly start: number;
  readonly end: number;
}

export interface SlashCommandItem {
  readonly id: string;
  readonly command: string;
  readonly label: string;
  readonly description: string;
  readonly argumentHint?: string;
  readonly category: MaviCommandCategory;
  readonly source: MaviCommandSource;
  readonly kind: "action" | "prompt" | "native";
  readonly insertText?: string;
  readonly requiresThread?: boolean;
  readonly requiresWorking?: boolean;
  readonly requiresStartPage?: boolean;
  /** Matched character indices inside `command` (0-based) for highlight rendering. */
  readonly matchIndices?: readonly number[];
}

export interface FileMatchItem {
  readonly path: string;
  readonly indices: readonly number[];
}

export interface FuzzyMatchResult {
  readonly score: number;
  readonly indices: readonly number[];
}

export interface AgentModelOption {
  readonly id: string;
  readonly agent: "claude" | "agy";
  readonly agentLabel: string;
  readonly model: string | null;
  readonly label: string;
  readonly detail: string;
  readonly isAgentDefault?: boolean;
}

const TRIGGER_CHARS = new Set<TriggerKind>(["/", "@", "&"]);

export const SLASH_COMMANDS: readonly SlashCommandItem[] = [
  {
    id: "compact",
    command: "/compact",
    label: "Compact context",
    description: "Compact Claude Code conversation context natively",
    category: "agent",
    source: "Agent",
    kind: "native",
    requiresThread: true,
  },
  {
    id: "new",
    command: "/new",
    label: "New thread",
    description: "Start a fresh conversation",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "changes",
    command: "/changes",
    label: "Toggle changes",
    description: "Show or hide the changed files panel",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "terminal",
    command: "/terminal",
    label: "Open terminal",
    description: "Open a shell in this thread's worktree",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "handoff",
    command: "/handoff",
    label: "Continue in terminal",
    description: "Move this conversation to a Claude Code terminal tab",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "stop",
    command: "/stop",
    label: "Stop turn",
    description: "Interrupt the active agent turn",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
    requiresWorking: true,
  },
  {
    id: "customize",
    command: "/customize",
    label: "Customize layout",
    description: "Open Mavi layout and behavior settings",
    category: "mavi",
    source: "Mavi",
    kind: "action",
  },
  {
    id: "clear",
    command: "/clear",
    label: "Clear draft",
    description: "Clear the current composer text",
    category: "mavi",
    source: "Mavi",
    kind: "action",
  },
  {
    id: "attach",
    command: "/attach",
    label: "Attach files",
    description: "Pick files or images to attach to this message",
    category: "mavi",
    source: "Mavi",
    kind: "action",
  },
  {
    id: "end",
    command: "/end",
    label: "End session",
    description: "End this thread's agent with an option to summarize work",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "worktree",
    command: "/worktree",
    label: "Toggle worktree",
    description: "Switch whether this thread starts in a new sibling worktree",
    category: "mavi",
    source: "Mavi",
    kind: "action",
    requiresStartPage: true,
  },
  {
    id: "explain",
    command: "/explain",
    label: "Explain structure",
    description: "Summarize how this repository is organized and its entry points",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Explain how this repository is structured and where the key entry points live.",
  },
  {
    id: "review",
    command: "/review",
    label: "Review changes",
    description: "Check uncommitted changes for bugs, edge cases, and missing tests",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Review the uncommitted changes for bugs, edge cases, and missing tests.",
  },
  {
    id: "diff",
    command: "/diff",
    label: "Summarize diff",
    description: "Summarize the current git diff and highlight any risky edits",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Show a concise summary of the current git diff and highlight any risky edits.",
  },
  {
    id: "fix",
    command: "/fix",
    label: "Fix issue",
    description: "Diagnose the root cause, fix it cleanly, and verify with tests",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Diagnose the issue, identify the root cause, fix it cleanly, and verify with tests.",
  },
  {
    id: "refactor",
    command: "/refactor",
    label: "Refactor target",
    description: "Improve clarity without changing behavior, then verify tests",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText:
      "Refactor the target code for clarity and maintainability without changing behavior, then verify tests pass.",
  },
  {
    id: "tests",
    command: "/tests",
    label: "Fix failing tests",
    description: "Diagnose and fix failing tests, then verify the suite passes",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Find and fix the failing tests, then verify the suite passes.",
  },
  {
    id: "plan",
    command: "/plan",
    label: "Plan first",
    description: "Inspect relevant files and propose a clear plan before editing",
    category: "mavi",
    source: "Mavi",
    kind: "prompt",
    insertText: "Inspect the relevant files and propose a clear plan before editing anything.",
  },
];

const FALLBACK_CLAUDE_MODELS: readonly string[] = HANDOFF_MODEL_CHOICES.claude?.model ?? [
  "fable",
  "opus",
  "sonnet",
  "haiku",
];

function isBoundaryChar(ch: string): boolean {
  return ch === "/" || ch === "\\" || ch === "-" || ch === "_" || ch === ":" || ch === "." || ch === " ";
}

/**
 * Case-insensitive fuzzy subsequence matcher that rewards word/path boundary
 * hits, consecutive runs, and tighter spans. Returns matched 0-based indices
 * into `text` for character-level highlighting, or `null` on no match.
 */
export function fuzzyMatch(text: string, query: string): FuzzyMatchResult | null {
  const needle = query.trim().toLowerCase();
  if (!needle) return { score: 0, indices: [] };
  const hay = text.toLowerCase();
  if (needle.length > hay.length) return null;

  // Quick subsequence check + optimal boundary-aware DP scoring.
  const n = needle.length;
  const m = hay.length;
  let quick = 0;
  for (let i = 0; i < m && quick < n; i += 1) {
    if (hay[i] === needle[quick]) quick += 1;
  }
  if (quick < n) return null;

  // For very long strings, fall back to a greedy boundary-preferring match so
  // typing never stalls even on huge paths.
  if (n * m > 4096) {
    const indices: number[] = [];
    let score = 0;
    let prev = -1;
    let pos = 0;
    for (let qi = 0; qi < n; qi += 1) {
      const ch = needle[qi];
      let found = -1;
      for (let i = pos; i < m; i += 1) {
        if (hay[i] === ch) {
          if (found === -1) found = i;
          if (i === 0 || isBoundaryChar(text[i - 1]) || (text[i] >= "A" && text[i] <= "Z" && text[i - 1] >= "a" && text[i - 1] <= "z")) {
            found = i;
            break;
          }
        }
      }
      if (found === -1) return null;
      indices.push(found);
      if (found === 0) score += 24;
      else if (isBoundaryChar(text[found - 1])) score += 20;
      else if (text[found] >= "A" && text[found] <= "Z" && text[found - 1] >= "a" && text[found - 1] <= "z") score += 16;
      if (prev >= 0 && found === prev + 1) score += 14;
      else if (prev >= 0) score -= Math.min(8, found - prev - 1);
      prev = found;
      pos = found + 1;
    }
    return { score: score - m * 0.1, indices };
  }

  const NEG_INF = -1e9;
  const scoreTable = new Float64Array(n * m).fill(NEG_INF);
  const prevTable = new Int32Array(n * m).fill(-1);
  const runTable = new Int32Array(n * m).fill(0);

  const bonus = new Float64Array(m);
  for (let j = 0; j < m; j += 1) {
    if (j === 0) {
      bonus[j] = 28;
    } else if (isBoundaryChar(text[j - 1])) {
      bonus[j] = text[j - 1] === "/" || text[j - 1] === ":" ? 26 : 22;
    } else if (text[j] >= "A" && text[j] <= "Z" && text[j - 1] >= "a" && text[j - 1] <= "z") {
      bonus[j] = 18;
    }
  }

  for (let j = 0; j < m; j += 1) {
    if (hay[j] === needle[0]) {
      scoreTable[j] = 10 + bonus[j] - j * 0.25;
      runTable[j] = 1;
    }
  }

  for (let i = 1; i < n; i += 1) {
    let bestPrevScore = NEG_INF;
    let bestPrevIdx = -1;
    const rowOff = i * m;
    const prevRowOff = (i - 1) * m;

    for (let j = i; j < m; j += 1) {
      const candidatePrev = scoreTable[prevRowOff + (j - 1)];
      if (candidatePrev > bestPrevScore) {
        bestPrevScore = candidatePrev;
        bestPrevIdx = j - 1;
      }

      if (hay[j] !== needle[i]) continue;

      let best = NEG_INF;
      let chosenPrev = -1;
      let chosenRun = 1;

      // Option A: extend directly from j - 1 (consecutive match).
      if (candidatePrev > NEG_INF / 2) {
        const prevRun = runTable[prevRowOff + (j - 1)];
        const consecBonus = 16 + Math.min(prevRun, 6) * 2;
        const s = candidatePrev + 10 + bonus[j] + consecBonus;
        if (s > best) {
          best = s;
          chosenPrev = j - 1;
          chosenRun = prevRun + 1;
        }
      }

      // Option B: jump from best previous column.
      if (bestPrevIdx >= 0 && bestPrevIdx < j - 1 && bestPrevScore > NEG_INF / 2) {
        const gap = j - bestPrevIdx - 1;
        const s = bestPrevScore + 10 + bonus[j] - Math.min(12, gap * 1.2);
        if (s > best) {
          best = s;
          chosenPrev = bestPrevIdx;
          chosenRun = 1;
        }
      }

      scoreTable[rowOff + j] = best;
      prevTable[rowOff + j] = chosenPrev;
      runTable[rowOff + j] = chosenRun;
    }
  }

  const lastRowOff = (n - 1) * m;
  let endCol = -1;
  let bestFinal = NEG_INF;
  for (let j = n - 1; j < m; j += 1) {
    const s = scoreTable[lastRowOff + j];
    if (s > bestFinal) {
      bestFinal = s;
      endCol = j;
    }
  }
  if (endCol < 0 || bestFinal <= NEG_INF / 2) return null;

  const indices = new Array<number>(n);
  let col = endCol;
  for (let i = n - 1; i >= 0; i -= 1) {
    indices[i] = col;
    col = prevTable[i * m + col];
  }

  // Prefer shorter strings and tighter spans on ties.
  const span = indices[n - 1] - indices[0] + 1;
  const finalScore = bestFinal - (span - n) * 0.4 - m * 0.12;
  return { score: finalScore, indices };
}

/**
 * Detects an active `/`, `@`, or `&` trigger token ending at `caret`.
 *
 * A trigger opens only when the marker sits at index 0 or immediately after
 * whitespace and no whitespace exists between the marker and `caret`, so
 * URLs (`https://...`), email addresses (`a@b.com`), and mid-word symbols
 * never open the menu.
 */
export function detectTrigger(text: string, caret: number): ActiveTrigger | null {
  if (!text || caret <= 0) return null;
  const end = Math.min(caret, text.length);
  if (end <= 0 || /\s/.test(text[end - 1])) return null;

  let start = end - 1;
  while (start > 0 && !/\s/.test(text[start - 1])) {
    start -= 1;
  }

  const ch = text[start] as TriggerKind;
  if (!TRIGGER_CHARS.has(ch)) return null;

  return {
    kind: ch,
    query: text.slice(start + 1, end),
    start,
    end,
  };
}

/**
 * Replaces the active trigger span `[trigger.start, trigger.end)` with
 * `replacement` and returns the updated text and caret position.
 */
export function applyTriggerReplacement(
  text: string,
  trigger: ActiveTrigger,
  replacement: string,
): { text: string; caret: number } {
  const before = text.slice(0, trigger.start);
  const after = text.slice(trigger.end);
  return {
    text: `${before}${replacement}${after}`,
    caret: trigger.start + replacement.length,
  };
}

function commandGroupOrder(item: SlashCommandItem): number {
  if (item.source === "Waylode") return 0;
  if (item.category === "skills") return 1;
  if (item.category === "agent") return 2;
  return 3;
}

/**
 * Filters slash commands by thread/working context and optional category tab,
 * supporting fuzzy subsequence matching on command names (with character match
 * indices) plus substring matching on labels and descriptions.
 */
export function filterSlashCommands(
  query: string,
  context: { inThread: boolean; working: boolean },
  commands: readonly (SlashCommandItem | MaviCommandEntry)[] = SLASH_COMMANDS,
  category: SlashCategoryFilter = "all",
): SlashCommandItem[] {
  const eligible = commands.filter((item) => {
    if (item.requiresThread && !context.inThread) return false;
    if (item.requiresWorking && !context.working) return false;
    if (item.requiresStartPage && context.inThread) return false;
    if (category !== "all" && item.category !== category) return false;
    return true;
  });

  const needle = query.trim().toLowerCase();
  if (!needle) {
    return eligible
      .map((item) => ({ ...item, matchIndices: [] as readonly number[] }))
      .sort((a, b) => commandGroupOrder(a) - commandGroupOrder(b));
  }

  const scored: Array<{ item: SlashCommandItem; tier: number; score: number; order: number }> = [];

  for (let idx = 0; idx < eligible.length; idx += 1) {
    const item = eligible[idx];
    const cmdName = item.command.startsWith("/") ? item.command.slice(1) : item.command;
    const cmdLower = cmdName.toLowerCase();
    const labelLower = item.label.toLowerCase();
    const descLower = item.description.toLowerCase();
    const offset = item.command.startsWith("/") ? 1 : 0;

    const cmdFuzzy = fuzzyMatch(cmdName, needle);
    if (cmdLower.startsWith(needle)) {
      const indices = Array.from({ length: needle.length }, (_, i) => offset + i);
      scored.push({
        item: { ...item, matchIndices: indices },
        tier: 0,
        score: (cmdFuzzy?.score ?? 100) + 100,
        order: idx,
      });
    } else if (cmdLower.includes(needle)) {
      const at = cmdLower.indexOf(needle);
      const indices = Array.from({ length: needle.length }, (_, i) => offset + at + i);
      scored.push({
        item: { ...item, matchIndices: indices },
        tier: 1,
        score: (cmdFuzzy?.score ?? 50) + 50,
        order: idx,
      });
    } else if (cmdFuzzy) {
      scored.push({
        item: { ...item, matchIndices: cmdFuzzy.indices.map((i) => i + offset) },
        tier: 2,
        score: cmdFuzzy.score,
        order: idx,
      });
    } else if (labelLower.includes(needle)) {
      scored.push({
        item: { ...item, matchIndices: [] },
        tier: 3,
        score: 20,
        order: idx,
      });
    } else if (descLower.includes(needle)) {
      scored.push({
        item: { ...item, matchIndices: [] },
        tier: 4,
        score: 0,
        order: idx,
      });
    }
  }

  scored.sort((a, b) => a.tier - b.tier || b.score - a.score || a.order - b.order);
  return scored.map((entry) => entry.item);
}

/**
 * Filters repository-relative paths using fuzzy subsequence matching, returning
 * both ranked paths and matched character indices for highlighting. Prioritizes
 * `priorityPaths` (such as recently touched files), then filename matches over
 * directory-only matches.
 */
export function filterRepoFilesWithMatches(
  files: readonly string[],
  query: string,
  priorityPaths?: readonly string[],
  limit = 12,
): FileMatchItem[] {
  if (limit <= 0 || files.length === 0) return [];

  const priorityOrder = new Map<string, number>();
  if (priorityPaths) {
    for (let i = 0; i < priorityPaths.length; i += 1) {
      const path = priorityPaths[i];
      if (!priorityOrder.has(path)) priorityOrder.set(path, i);
    }
  }

  const needle = query.trim().toLowerCase();
  if (!needle) {
    const priorityHits: FileMatchItem[] = [];
    const regularHits: FileMatchItem[] = [];
    let foundPriority = 0;

    for (const file of files) {
      const pIdx = priorityOrder.get(file);
      if (pIdx !== undefined) {
        if (priorityHits[pIdx] === undefined) {
          priorityHits[pIdx] = { path: file, indices: [] };
          foundPriority += 1;
        }
      } else if (regularHits.length < limit) {
        regularHits.push({ path: file, indices: [] });
      }
      if (foundPriority === priorityOrder.size && regularHits.length >= limit) break;
    }

    const combined = [
      ...priorityHits.filter((p): p is FileMatchItem => p !== undefined),
      ...regularHits,
    ];
    return combined.slice(0, limit);
  }

  interface ScoredFile {
    path: string;
    indices: readonly number[];
    isPriority: boolean;
    priorityIdx: number;
    tier: number;
    score: number;
  }

  const matches: ScoredFile[] = [];

  for (const file of files) {
    const slash = file.lastIndexOf("/");
    const baseOffset = slash >= 0 ? slash + 1 : 0;
    const base = file.slice(baseOffset);
    const lowerBase = base.toLowerCase();
    const lowerPath = file.toLowerCase();

    const baseFuzzy = fuzzyMatch(base, needle);
    const pathFuzzy = fuzzyMatch(file, needle);
    if (!baseFuzzy && !pathFuzzy) continue;

    let tier: number;
    let score: number;
    let indices: readonly number[];

    if (lowerBase.startsWith(needle)) {
      tier = 0;
      score = (baseFuzzy?.score ?? 100) + 120;
      indices = Array.from({ length: needle.length }, (_, i) => baseOffset + i);
    } else if (lowerBase.includes(needle)) {
      tier = 1;
      const at = lowerBase.indexOf(needle);
      score = (baseFuzzy?.score ?? 80) + 80;
      indices = Array.from({ length: needle.length }, (_, i) => baseOffset + at + i);
    } else if (baseFuzzy) {
      tier = 2;
      score = baseFuzzy.score + 40;
      indices = baseFuzzy.indices.map((i) => baseOffset + i);
    } else if (lowerPath.startsWith(needle)) {
      tier = 3;
      score = (pathFuzzy?.score ?? 40) + 30;
      indices = Array.from({ length: needle.length }, (_, i) => i);
    } else if (lowerPath.includes(needle)) {
      tier = 4;
      const at = lowerPath.indexOf(needle);
      score = (pathFuzzy?.score ?? 20) + 15;
      indices = Array.from({ length: needle.length }, (_, i) => at + i);
    } else {
      tier = 5;
      score = pathFuzzy!.score;
      indices = pathFuzzy!.indices;
    }

    const pIdx = priorityOrder.get(file);
    matches.push({
      path: file,
      indices,
      isPriority: pIdx !== undefined,
      priorityIdx: pIdx ?? Number.MAX_SAFE_INTEGER,
      tier,
      score,
    });
  }

  matches.sort((a, b) => {
    if (a.isPriority !== b.isPriority) return a.isPriority ? -1 : 1;
    if (a.tier !== b.tier) return a.tier - b.tier;
    if (a.isPriority && a.priorityIdx !== b.priorityIdx) return a.priorityIdx - b.priorityIdx;
    if (Math.abs(b.score - a.score) > 0.001) return b.score - a.score;
    return a.path.length - b.path.length;
  });

  return matches.slice(0, limit).map(({ path, indices }) => ({ path, indices }));
}

/**
 * Filters repository-relative paths, prioritizing `priorityPaths` (such as
 * recently touched files), then fuzzy filename and path matches.
 */
export function filterRepoFiles(
  files: readonly string[],
  query: string,
  priorityPaths?: readonly string[],
  limit = 12,
): string[] {
  return filterRepoFilesWithMatches(files, query, priorityPaths, limit).map((hit) => hit.path);
}

/**
 * Builds the combined agent and model list for `&` completion from Claude Code
 * aliases/catalog and Antigravity's loaded catalog.
 */
export function buildAgentModelOptions(catalogs: {
  claude?: readonly { id: string; label: string | null }[];
  agy?: readonly { id: string; label: string | null }[];
}): AgentModelOption[] {
  const options: AgentModelOption[] = [
    {
      id: "claude",
      agent: "claude",
      agentLabel: "Claude Code",
      model: null,
      label: "Claude Code",
      detail: "Use Claude Code's default model",
      isAgentDefault: true,
    },
    {
      id: "agy",
      agent: "agy",
      agentLabel: "Antigravity",
      model: null,
      label: "Antigravity",
      detail: "Use Antigravity's default model",
      isAgentDefault: true,
    },
  ];

  const claudeLabels = new Map<string, string | null>();
  for (const entry of catalogs.claude ?? []) {
    if (!claudeLabels.has(entry.id)) claudeLabels.set(entry.id, entry.label);
  }

  const seenClaude = new Set<string>();
  const claudeEntries: { id: string; label: string | null }[] = [];
  for (const alias of FALLBACK_CLAUDE_MODELS) {
    if (seenClaude.has(alias)) continue;
    seenClaude.add(alias);
    claudeEntries.push({ id: alias, label: claudeLabels.get(alias) ?? null });
  }
  for (const entry of catalogs.claude ?? []) {
    if (seenClaude.has(entry.id)) continue;
    seenClaude.add(entry.id);
    claudeEntries.push(entry);
  }

  for (const entry of claudeEntries) {
    const cleanLabel = entry.label?.trim() || null;
    options.push({
      id: `claude:${entry.id}`,
      agent: "claude",
      agentLabel: "Claude Code",
      model: entry.id,
      label: cleanLabel ?? entry.id,
      detail: cleanLabel && cleanLabel !== entry.id ? entry.id : "Claude Code model",
    });
  }

  const seenAgy = new Set<string>();
  for (const entry of catalogs.agy ?? []) {
    if (seenAgy.has(entry.id)) continue;
    seenAgy.add(entry.id);
    const cleanLabel = entry.label?.trim() || null;
    options.push({
      id: `agy:${entry.id}`,
      agent: "agy",
      agentLabel: "Antigravity",
      model: entry.id,
      label: cleanLabel ?? entry.id,
      detail: cleanLabel && cleanLabel !== entry.id ? entry.id : "Antigravity model",
    });
  }

  return options;
}

/**
 * Filters agent/model options against `query`, matching `agent`, `agentLabel`,
 * `model`, `label`, and `detail` (plus `agent:model` id).
 */
export function filterAgentModels(
  options: readonly AgentModelOption[],
  query: string,
  limit = 14,
): AgentModelOption[] {
  if (limit <= 0) return [];
  const needle = query.trim().toLowerCase();
  if (!needle) return options.slice(0, limit);

  const prefixHits: AgentModelOption[] = [];
  const substringHits: AgentModelOption[] = [];

  for (const opt of options) {
    const fields = [
      opt.agent,
      opt.agentLabel,
      opt.model ?? "",
      opt.label,
      opt.detail,
      opt.id,
    ].map((value) => value.toLowerCase());

    if (!fields.some((value) => value.includes(needle))) continue;

    if (
      fields[0].startsWith(needle) ||
      fields[2].startsWith(needle) ||
      fields[3].startsWith(needle) ||
      fields[5].startsWith(needle)
    ) {
      prefixHits.push(opt);
    } else {
      substringHits.push(opt);
    }
  }

  return [...prefixHits, ...substringHits].slice(0, limit);
}
