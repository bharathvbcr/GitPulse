// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { HANDOFF_MODEL_CHOICES } from "../terminal/agentDefaults";
import type { CatalogState } from "../terminal/agentModelCatalog";
import type { LauncherName } from "./providers";
import type { MaviBackend, MaviPluginInfo, MaviProjectCommand } from "./types";

export type TriggerKind = "/" | "@" | "&";
/** Launchers whose model catalogs the menus load. */
export type TriggerAgentKind = "claude" | "agy";
/** Every agent a new thread or terminal session can be started with. */
export type MaviAgentKind = MaviBackend | "agy";

export interface ActiveTrigger {
  readonly kind: TriggerKind;
  readonly query: string;
  readonly start: number;
  readonly end: number;
}

export type SlashCommandOrigin = "repo" | "user" | "plugin" | "runtime";

export type SlashCommandGroup = "actions" | "commands" | "skills";

export interface SlashCommandItem {
  readonly id: string;
  readonly command: string;
  readonly label: string;
  readonly description: string;
  /** `agent`: Claude Code's own command or skill, which it runs when a message starts with it. */
  readonly kind: "action" | "prompt" | "agent";
  /** Origin badge for discovered commands and skills. */
  readonly origin?: SlashCommandOrigin;
  /** True when an agent item is a skill rather than a slash command. */
  readonly skill?: boolean;
  readonly insertText?: string;
  readonly requiresThread?: boolean;
  readonly requiresWorking?: boolean;
  readonly requiresStartPage?: boolean;
  /** Works only on a thread that runs on this computer. */
  readonly requiresLocal?: boolean;
  /** Works only on a Claude Code thread. */
  readonly requiresClaude?: boolean;
}

export interface AgentModelOption {
  readonly id: string;
  readonly agent: MaviAgentKind;
  /** The custom launcher profile, for an ACP agent. */
  readonly launcherId?: string;
  readonly agentLabel: string;
  readonly model: string | null;
  readonly label: string;
  readonly detail: string;
  readonly isAgentDefault?: boolean;
}

const TRIGGER_CHARS = new Set<TriggerKind>(["/", "@", "&"]);

const SLASH_COMMANDS: readonly SlashCommandItem[] = [
  {
    id: "new",
    command: "/new",
    label: "New thread",
    description: "Start a fresh conversation",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "changes",
    command: "/changes",
    label: "Toggle changes",
    description: "Show or hide the changed files panel",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "mcp",
    command: "/mcp",
    label: "MCP servers",
    description: "See this thread's MCP servers and plugins",
    kind: "action",
    requiresThread: true,
    requiresClaude: true,
  },
  {
    id: "terminal",
    command: "/terminal",
    label: "Open terminal",
    description: "Open a shell in this thread's worktree",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "handoff",
    command: "/handoff",
    label: "Continue in terminal",
    description: "Move this conversation to a Claude Code terminal tab",
    kind: "action",
    requiresThread: true,
    requiresClaude: true,
  },
  {
    id: "delegate",
    command: "/delegate",
    label: "Delegate",
    description: "Give part of this work to another agent, in a checkout of its own",
    kind: "action",
    requiresThread: true,
    requiresLocal: true,
  },
  {
    id: "continue",
    command: "/continue",
    label: "Continue with another agent",
    description: "End this agent and carry the conversation over to a different one",
    kind: "action",
    requiresThread: true,
    requiresLocal: true,
  },
  {
    id: "stop",
    command: "/stop",
    label: "Stop turn",
    description: "Interrupt the active agent turn",
    kind: "action",
    requiresThread: true,
    requiresWorking: true,
  },
  {
    id: "customize",
    command: "/customize",
    label: "Customize layout",
    description: "Open Manvi layout and behavior settings",
    kind: "action",
  },
  {
    id: "clear",
    command: "/clear",
    label: "Clear draft",
    description: "Clear the current composer text",
    kind: "action",
  },
  {
    id: "attach",
    command: "/attach",
    label: "Attach files",
    description: "Pick files or images to attach to this message",
    kind: "action",
  },
  {
    id: "end",
    command: "/end",
    label: "End session",
    description: "End this thread's agent with an option to summarize work",
    kind: "action",
    requiresThread: true,
  },
  {
    id: "worktree",
    command: "/worktree",
    label: "Toggle worktree",
    description: "Switch whether this thread starts in a new sibling worktree",
    kind: "action",
    requiresStartPage: true,
  },
  {
    id: "explain",
    command: "/explain",
    label: "Explain structure",
    description: "Summarize how this repository is organized and its entry points",
    kind: "prompt",
    insertText: "Explain how this repository is structured and where the key entry points live.",
  },
  {
    id: "review",
    command: "/review",
    label: "Review changes",
    description: "Check uncommitted changes for bugs, edge cases, and missing tests",
    kind: "prompt",
    insertText: "Review the uncommitted changes for bugs, edge cases, and missing tests.",
  },
  {
    id: "diff",
    command: "/diff",
    label: "Summarize diff",
    description: "Summarize the current git diff and highlight any risky edits",
    kind: "prompt",
    insertText: "Show a concise summary of the current git diff and highlight any risky edits.",
  },
  {
    id: "fix",
    command: "/fix",
    label: "Fix issue",
    description: "Diagnose the root cause, fix it cleanly, and verify with tests",
    kind: "prompt",
    insertText: "Diagnose the issue, identify the root cause, fix it cleanly, and verify with tests.",
  },
  {
    id: "refactor",
    command: "/refactor",
    label: "Refactor target",
    description: "Improve clarity without changing behavior, then verify tests",
    kind: "prompt",
    insertText:
      "Refactor the target code for clarity and maintainability without changing behavior, then verify tests pass.",
  },
  {
    id: "compact",
    command: "/compact",
    label: "Compact summary",
    description: "Summarize progress so far, decisions made, and remaining work",
    kind: "prompt",
    requiresThread: true,
    insertText: "Summarize our progress so far, key decisions made, and what remains.",
  },
  {
    id: "tests",
    command: "/tests",
    label: "Fix failing tests",
    description: "Diagnose and fix failing tests, then verify the suite passes",
    kind: "prompt",
    insertText: "Find and fix the failing tests, then verify the suite passes.",
  },
  {
    id: "plan",
    command: "/plan",
    label: "Plan first",
    description: "Inspect relevant files and propose a clear plan before editing",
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

export interface RuntimeSlashCatalog {
  readonly slashCommands: readonly string[];
  readonly terminalSlashCommands?: readonly string[];
  readonly skills: readonly string[];
  readonly plugins?: readonly MaviPluginInfo[];
}

/**
 * The commands and skills Claude Code runs itself, for the `/` menu: what the
 * repository, and the home folder when that is on, keep (with descriptions),
 * then what a running agent listed on `system/init`. The ones it says need a
 * terminal of their own are left out.
 *
 * A listed name that Mavi's own menu already has is left out. One discovered on
 * disk is not: it is the project/user/plugin's own command or skill, shown
 * beside Mavi's. Names come from disk and the agent, so one that could not be
 * typed as a single word is dropped.
 */
export function agentSlashCommands(
  project: readonly MaviProjectCommand[],
  listed: RuntimeSlashCatalog | null,
): SlashCommandItem[] {
  const skills = new Set(listed?.skills);
  const pluginNames = new Set((listed?.plugins ?? []).map((p) => p.name));
  const seen = new Set<string>();
  const out: SlashCommandItem[] = [];
  const add = (name: string, skill: boolean, description: string, origin: SlashCommandOrigin) => {
    if (seen.has(name) || !/^[\p{L}\p{N}_.:-]+$/u.test(name)) return;
    seen.add(name);
    out.push({
      id: `agent:${name}`,
      command: `/${name}`,
      label: skill ? "Skill" : "Command",
      description,
      kind: "agent",
      origin,
      skill,
      insertText: `/${name} `,
    });
  };
  for (const entry of project) {
    add(entry.name, entry.skill, entry.description, entry.source ?? "repo");
  }
  const runtimeOrigin = (name: string): SlashCommandOrigin => {
    const colon = name.indexOf(":");
    if (colon > 0 && pluginNames.has(name.slice(0, colon))) {
      return "plugin";
    }
    return "runtime";
  };
  const terminalOnly = new Set(listed?.terminalSlashCommands);
  for (const name of [...(listed?.slashCommands ?? []), ...skills]) {
    if (!terminalOnly.has(name) && !SLASH_COMMANDS.some((item) => item.command === `/${name}`)) {
      add(name, skills.has(name), "", runtimeOrigin(name));
    }
  }
  return out;
}

/** Visual section of a slash command in `MaviTriggerMenu`. */
export function slashCommandGroupOf(item: SlashCommandItem): SlashCommandGroup {
  if (item.kind !== "agent") return "actions";
  return item.skill || item.label === "Skill" ? "skills" : "commands";
}

/**
 * Reorders filtered slash commands into visual section order
 * (`Built-in Actions` -> `Project Commands` -> `Skills`) while preserving
 * relevance ranking inside each section, so arrow-key indices match visual rows.
 */
export function orderSlashCommandsForMenu(items: readonly SlashCommandItem[]): SlashCommandItem[] {
  const actions: SlashCommandItem[] = [];
  const commands: SlashCommandItem[] = [];
  const skills: SlashCommandItem[] = [];
  for (const item of items) {
    const group = slashCommandGroupOf(item);
    if (group === "actions") actions.push(item);
    else if (group === "commands") commands.push(item);
    else skills.push(item);
  }
  return [...actions, ...commands, ...skills];
}

export interface ProjectCommandState {
  readonly commands: readonly MaviProjectCommand[];
  readonly error: string | null;
}

/**
 * Reads a repository's commands each time the `/` menu opens, so a file added
 * since shows up. What was read before stays on screen meanwhile, and after a
 * failed read; another repository starts from nothing.
 */
export function createProjectCommandLoader(deps: {
  readonly list: (root: string) => Promise<readonly MaviProjectCommand[]>;
  readonly describeError: (err: unknown) => string;
  readonly onChange: (state: ProjectCommandState) => void;
}) {
  let activeRoot: string | null = null;
  let request = 0;
  let commands: readonly MaviProjectCommand[] = [];

  return function sync(root: string | null, open: boolean): Promise<void> | null {
    if (root !== activeRoot) {
      activeRoot = root;
      request += 1;
      commands = [];
      deps.onChange({ commands, error: null });
    }
    if (!root || !open) return null;
    const current = ++request;
    return deps.list(root).then(
      (found) => {
        if (current !== request) return;
        commands = found;
        deps.onChange({ commands, error: null });
      },
      (err: unknown) => {
        if (current === request) deps.onChange({ commands, error: deps.describeError(err) });
      },
    );
  };
}

/**
 * Filters slash commands by thread/working context and ranks matches against
 * the command name, label, and description. `agentCommands` follow Mavi's own.
 */
export function filterSlashCommands(
  query: string,
  context: { inThread: boolean; working: boolean; local?: boolean; claude?: boolean },
  agentCommands: readonly SlashCommandItem[] = [],
): SlashCommandItem[] {
  const eligible = [...SLASH_COMMANDS, ...agentCommands].filter((item) => {
    if (item.requiresThread && !context.inThread) return false;
    if (item.requiresWorking && !context.working) return false;
    if (item.requiresStartPage && context.inThread) return false;
    if (item.requiresLocal && context.local === false) return false;
    if (item.requiresClaude && context.claude === false) return false;
    return true;
  });

  const needle = query.trim().toLowerCase();
  if (!needle) return eligible;

  const prefixCmd: SlashCommandItem[] = [];
  const nameOrLabel: SlashCommandItem[] = [];
  const descriptionOnly: SlashCommandItem[] = [];

  for (const item of eligible) {
    const cmdName = item.command.slice(1).toLowerCase();
    const label = item.label.toLowerCase();
    const desc = item.description.toLowerCase();

    if (cmdName.startsWith(needle)) {
      prefixCmd.push(item);
    } else if (cmdName.includes(needle) || label.includes(needle)) {
      nameOrLabel.push(item);
    } else if (desc.includes(needle)) {
      descriptionOnly.push(item);
    }
  }

  return [...prefixCmd, ...nameOrLabel, ...descriptionOnly];
}

/**
 * Filters repository-relative paths, prioritizing `priorityPaths` (such as
 * recently touched files), then filename prefix/substring matches, then path
 * substring matches.
 */
export function filterRepoFiles(
  files: readonly string[],
  query: string,
  priorityPaths?: readonly string[],
  limit = 12,
): string[] {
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
    const priorityHits: string[] = [];
    const regularHits: string[] = [];
    let foundPriority = 0;

    for (const file of files) {
      const pIdx = priorityOrder.get(file);
      if (pIdx !== undefined) {
        if (priorityHits[pIdx] === undefined) {
          priorityHits[pIdx] = file;
          foundPriority += 1;
        }
      } else if (regularHits.length < limit) {
        regularHits.push(file);
      }
      if (foundPriority === priorityOrder.size && regularHits.length >= limit) break;
    }

    const combined = [...priorityHits.filter((p): p is string => p !== undefined), ...regularHits];
    return combined.slice(0, limit);
  }

  const priorityMatches: Array<{ path: string; rank: number; priorityIdx: number }> = [];
  const basePrefix: string[] = [];
  const baseSubstring: string[] = [];
  const pathPrefix: string[] = [];
  const pathSubstring: string[] = [];

  for (const file of files) {
    const lowerPath = file.toLowerCase();
    if (!lowerPath.includes(needle)) continue;

    const slash = lowerPath.lastIndexOf("/");
    const lowerBase = slash >= 0 ? lowerPath.slice(slash + 1) : lowerPath;

    const matchRank = lowerBase.startsWith(needle)
      ? 0
      : lowerBase.includes(needle)
        ? 1
        : lowerPath.startsWith(needle)
          ? 2
          : 3;

    const pIdx = priorityOrder.get(file);
    if (pIdx !== undefined) {
      priorityMatches.push({ path: file, rank: matchRank, priorityIdx: pIdx });
      continue;
    }

    if (matchRank === 0) basePrefix.push(file);
    else if (matchRank === 1) baseSubstring.push(file);
    else if (matchRank === 2) pathPrefix.push(file);
    else pathSubstring.push(file);
  }

  priorityMatches.sort((a, b) => a.rank - b.rank || a.priorityIdx - b.priorityIdx);

  const byShorterPath = (a: string, b: string) => a.length - b.length;
  basePrefix.sort(byShorterPath);
  baseSubstring.sort(byShorterPath);
  pathPrefix.sort(byShorterPath);
  pathSubstring.sort(byShorterPath);

  const out: string[] = [];
  for (const hit of priorityMatches) {
    out.push(hit.path);
    if (out.length >= limit) return out;
  }
  for (const bucket of [basePrefix, baseSubstring, pathPrefix, pathSubstring]) {
    for (const file of bucket) {
      out.push(file);
      if (out.length >= limit) return out;
    }
  }
  return out;
}

/**
 * Builds the combined agent and model list for `&` completion from Claude Code
 * aliases/catalog and Antigravity's loaded catalog.
 */
export function buildAgentModelOptions(catalogs: {
  claude?: readonly { id: string; label: string | null }[];
  agy?: readonly { id: string; label: string | null }[];
  /** Codex's models; absent leaves Codex out, an empty list offers it with its own default. */
  codex?: readonly { id: string; label: string | null }[];
  /** Custom launcher profiles in ACP mode. */
  acp?: readonly LauncherName[];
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

  if (catalogs.codex) {
    options.push({
      id: "codex",
      agent: "codex",
      agentLabel: "Codex",
      model: null,
      label: "Codex",
      detail: "Use Codex's default model",
      isAgentDefault: true,
    });
  }
  for (const launcher of catalogs.acp ?? []) {
    options.push({
      id: `acp:${launcher.id}`,
      agent: "acp",
      launcherId: launcher.id,
      agentLabel: "Custom agent",
      model: null,
      label: launcher.label,
      detail: "Custom launcher, over ACP",
      isAgentDefault: true,
    });
  }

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

  const seenCodex = new Set<string>();
  for (const entry of catalogs.codex ?? []) {
    if (seenCodex.has(entry.id)) continue;
    seenCodex.add(entry.id);
    const cleanLabel = entry.label?.trim() || null;
    options.push({
      id: `codex:${entry.id}`,
      agent: "codex",
      agentLabel: "Codex",
      model: entry.id,
      label: cleanLabel ?? entry.id,
      detail: cleanLabel && cleanLabel !== entry.id ? entry.id : "Codex model",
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

const CATALOG_AGENT_LABELS: Record<TriggerAgentKind, string> = {
  claude: "Claude Code",
  agy: "Antigravity",
};

/**
 * Returns the launchers whose model catalog load is currently in a failed
 * state, preserving the menu's display order (`claude`, then `agy`).
 */
export function failedAgentCatalogLaunchers(catalogs: {
  claude?: CatalogState;
  agy?: CatalogState;
}): TriggerAgentKind[] {
  const failed: TriggerAgentKind[] = [];
  if (catalogs.claude?.status === "failed") failed.push("claude");
  if (catalogs.agy?.status === "failed") failed.push("agy");
  return failed;
}

/**
 * Combines single- or dual-launcher model catalog errors for the `&` trigger
 * menu so failed fetches surface clearly even when fallback options remain
 * selectable below.
 */
export function formatAgentCatalogError(catalogs: {
  claude?: CatalogState;
  agy?: CatalogState;
}): string | null {
  const failures: Array<{ launcher: TriggerAgentKind; message: string }> = [];
  for (const launcher of ["claude", "agy"] as const) {
    const state = catalogs[launcher];
    if (state?.status !== "failed") continue;
    const message = state.message.trim() || "Couldn't load models.";
    failures.push({ launcher, message });
  }
  if (failures.length === 0) return null;
  if (failures.length === 1) {
    const { launcher, message } = failures[0];
    return `${CATALOG_AGENT_LABELS[launcher]}: ${message}`;
  }
  const [first, second] = failures;
  if (first.message === second.message) {
    return `${CATALOG_AGENT_LABELS[first.launcher]} & ${CATALOG_AGENT_LABELS[second.launcher]}: ${first.message}`;
  }
  return `${CATALOG_AGENT_LABELS[first.launcher]}: ${first.message} · ${CATALOG_AGENT_LABELS[second.launcher]}: ${second.message}`;
}

export interface RemoteFileTarget {
  readonly host: string;
  readonly dir: string;
  readonly runnerId?: string | null;
}

/** Stable cache key for a remote SSH repository file list. */
export function remoteFileTargetKey(target: RemoteFileTarget | null | undefined): string | null {
  if (!target?.host.trim() || !target.dir.trim()) return null;
  const rid = target.runnerId?.trim() ?? "";
  return `ssh:${rid}:${target.host.trim()}:${target.dir.trim()}`;
}

export interface RepoFileTriggerState {
  readonly files: readonly string[];
  readonly loading: boolean;
  readonly error: string | null;
}

export interface RepoFileTriggerLoaderDeps {
  readonly list: (repoPath: string, options?: { force?: boolean }) => Promise<readonly string[]>;
  readonly peek: (repoPath: string) => readonly string[] | null;
  readonly describeError: (err: unknown) => string;
  readonly onChange: (state: RepoFileTriggerState) => void;
}

/**
 * Coordinates `@` repository file listing for a composer:
 * - Resets cached files, errors, and latches on repository switches, and
 *   invalidates any in-flight response from the previous repository.
 * - Clears the loaded-repo latch on failure while recording the failed repo
 *   so reactive `$effect` re-runs do not spin in an automatic retry loop.
 * - Keeps previously cached files visible when a forced retry fails.
 */
export function createRepoFileTriggerLoader(deps: RepoFileTriggerLoaderDeps) {
  let activeRepoPath: string | null = null;
  let loadedRepoPath = "";
  let failedRepoPath = "";
  let requestId = 0;
  let state: RepoFileTriggerState = {
    files: [],
    loading: false,
    error: null,
  };

  function publish(next: RepoFileTriggerState): void {
    state = next;
    deps.onChange(state);
  }

  function syncRepo(repoPath: string | null): void {
    const normalized = repoPath || null;
    if (normalized === activeRepoPath) return;
    activeRepoPath = normalized;
    loadedRepoPath = "";
    failedRepoPath = "";
    requestId += 1;
    publish({
      files: normalized ? (deps.peek(normalized) ?? []) : [],
      loading: false,
      error: null,
    });
  }

  function startLoad(repoPath: string, force: boolean): Promise<void> {
    loadedRepoPath = repoPath;
    failedRepoPath = "";
    const currentRequestId = ++requestId;
    publish({
      files: state.files,
      loading: true,
      error: null,
    });
    return deps
      .list(repoPath, force ? { force: true } : undefined)
      .then((files) => {
        if (currentRequestId !== requestId || activeRepoPath !== repoPath) return;
        publish({
          files,
          loading: false,
          error: null,
        });
      })
      .catch((err: unknown) => {
        if (currentRequestId !== requestId || activeRepoPath !== repoPath) return;
        loadedRepoPath = "";
        failedRepoPath = repoPath;
        publish({
          files: state.files,
          loading: false,
          error: deps.describeError(err),
        });
      });
  }

  function ensure(repoPath: string | null): Promise<void> | null {
    syncRepo(repoPath);
    if (!activeRepoPath) return null;
    if (loadedRepoPath === activeRepoPath || failedRepoPath === activeRepoPath) return null;
    return startLoad(activeRepoPath, false);
  }

  function retry(repoPath: string | null): Promise<void> | null {
    syncRepo(repoPath);
    if (!activeRepoPath) return null;
    return startLoad(activeRepoPath, true);
  }

  return {
    syncRepo,
    ensure,
    retry,
    getState: (): RepoFileTriggerState => state,
  };
}

/** The id of the trigger menu's option at `index`, which the message box names as the active one. */
export function triggerOptionId(listboxId: string, index: number): string {
  return `${listboxId}-${index}`;
}
