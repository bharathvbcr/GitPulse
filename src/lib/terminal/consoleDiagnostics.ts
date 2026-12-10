import type { ConsoleContext, ConsoleScriptSuggestion } from "./consoleContext";
import { formatRunSummary, runPassed, type TerminalRunResult } from "./runResult";

export interface ConsoleFileReference {
  path: string;
  line: number | null;
  display: string;
}

export interface ConsoleFollowUp {
  id: string;
  command: string;
  label: string;
  reason: string;
  mutates?: boolean;
  preferShell?: boolean;
  timeoutSecs?: number;
}

export type ConsoleExecutionKind = "ok" | "failed" | "timed_out" | "blocked" | "error";

export interface ConsoleOutputAnalysis {
  kind: ConsoleExecutionKind;
  summary: string;
  fileRefs: ConsoleFileReference[];
  followUps: ConsoleFollowUp[];
  canAskMavi: boolean;
  canRetryLonger: boolean;
  retryTimeoutSecs?: number;
}

export interface ConsoleExecutionLike {
  command: string;
  running?: boolean;
  result?: TerminalRunResult;
  error?: string;
}

// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
const ANSI_CSI = /\u001b\[[0-9;?]*[ -/]*[@-~]/g;
// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
const ANSI_OSC = /\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;
const URL_PATTERN = /\b[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^\s)"'<>]+/g;
const NODE_INTERNAL_PATTERN = /\bnode:[^\s)"'<>]+/g;

const SYSTEM_PATH_PREFIXES =
  /^(?:\/(?:usr|bin|sbin|lib|lib64|etc|var|tmp|opt|dev|proc|sys|private|Volumes|nix|System|Library|Applications)(?:\/|$)|[A-Za-z]:[/\\](?:Windows|Program Files(?: \(x86\))?)(?:[/\\]|$))/i;

const HAS_PATH_OR_EXT =
  /(?:[/\\]|\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs|svelte|rs|go|py|rb|java|kt|kts|swift|c|cc|cpp|cxx|h|hpp|cs|php|sh|bash|zsh|json|toml|ya?ml|css|scss|html|md|sql|xml|lock|ini|cfg)$)/i;

const RETRY_TIMEOUT_SECS = 900;
const MAX_MAVI_PROMPT_CHARS = 3900;

function stripAnsi(text: string): string {
  return text.replace(ANSI_OSC, "").replace(ANSI_CSI, "");
}

function normalizeExtractedPath(rawPath: string): string | null {
  let clean = rawPath.trim().replace(/^['"`]+|['"`]+$/g, "");
  if (!clean) return null;
  if (clean.startsWith("./")) clean = clean.slice(2);
  if (!clean || clean.startsWith("-") || clean === "." || clean === "..") return null;
  if (SYSTEM_PATH_PREFIXES.test(clean)) return null;
  if (!HAS_PATH_OR_EXT.test(clean)) return null;
  return clean;
}

function parsePositiveLine(raw: string | undefined): number | null {
  if (!raw) return null;
  const parsed = Number.parseInt(raw, 10);
  if (!Number.isFinite(parsed) || parsed < 1 || parsed > 10_000_000) return null;
  return parsed;
}

/**
 * Extracts bounded file:line references from command output.
 * Strips ANSI escapes and ignores URLs and absolute system paths.
 */
export function extractFileReferences(output: string, limit = 8): ConsoleFileReference[] {
  if (!output || limit <= 0) return [];
  const clean = stripAnsi(output);
  const refs: ConsoleFileReference[] = [];
  const seen = new Set<string>();

  const pushRef = (rawPath: string, rawLine?: string) => {
    if (refs.length >= limit) return;
    const path = normalizeExtractedPath(rawPath);
    if (!path) return;
    const line = parsePositiveLine(rawLine);
    const key = `${path}:${line ?? ""}`;
    if (seen.has(key)) return;
    seen.add(key);
    refs.push({
      path,
      line,
      display: line !== null ? `${path}:${line}` : path,
    });
  };

  for (const rawLine of clean.split(/\r?\n/)) {
    if (refs.length >= limit) break;
    const line = rawLine.replace(URL_PATTERN, " ").replace(NODE_INTERNAL_PATTERN, " ");

    // Python traceback: File "path", line 42
    const pyRe = /File\s+"([^"]+)",\s+line\s+(\d+)/g;
    for (let m = pyRe.exec(line); m !== null; m = pyRe.exec(line)) {
      pushRef(m[1], m[2]);
    }

    // Rust diagnostic pointer: --> path:line:col
    const arrowRe = /-->\s*([A-Za-z0-9_@.+\\/-]+):(\d+)(?::\d+)?/g;
    for (let m = arrowRe.exec(line); m !== null; m = arrowRe.exec(line)) {
      pushRef(m[1], m[2]);
    }

    // TypeScript / MSBuild: path(line,col) or path(line)
    const parenRe = /(?:^|[\s(>])([A-Za-z0-9_@.+\\/-]+)\((\d+)(?:,\d+)?\)/g;
    for (let m = parenRe.exec(line); m !== null; m = parenRe.exec(line)) {
      pushRef(m[1], m[2]);
    }

    // General path:line(:col)?
    const colonRe = /(?:^|[\s(\["'])([A-Za-z0-9_@.+\\/-]+):(\d+)(?::\d+)?(?=$|[\s:)\],"'])/g;
    for (let m = colonRe.exec(line); m !== null; m = colonRe.exec(line)) {
      pushRef(m[1], m[2]);
    }
  }

  return refs;
}

function addFollowUp(list: ConsoleFollowUp[], seen: Set<string>, item: ConsoleFollowUp): void {
  const normalized = item.command.trim().replace(/\s+/g, " ");
  if (!normalized || seen.has(normalized)) return;
  seen.add(normalized);
  list.push(item);
}

function findVerifyScript(
  context: ConsoleContext | null | undefined,
): ConsoleScriptSuggestion | null {
  if (!context?.scripts?.length) return null;
  for (const kind of ["verify", "test", "lint"] as const) {
    const match = context.scripts.find((script) => script.kind === kind);
    if (match) return match;
  }
  return null;
}

function installCommandFor(
  output: string,
  command: string,
  context: ConsoleContext | null | undefined,
): ConsoleFollowUp | null {
  if (/Cannot find (?:module|package)|ERR_MODULE_NOT_FOUND|Module not found/i.test(output)) {
    const pm = context?.package_manager || "npm";
    return {
      id: "diag-install-js-deps",
      command: `${pm} install`,
      label: "Install dependencies",
      reason: "A required package wasn't found",
      mutates: true,
    };
  }
  if (/ModuleNotFoundError|No module named|ImportError/i.test(output)) {
    if (command.trim().startsWith("uv ") || context?.stacks?.includes("uv")) {
      return {
        id: "diag-uv-sync",
        command: "uv sync",
        label: "Sync Python dependencies",
        reason: "A Python module wasn't found",
        mutates: true,
      };
    }
  }
  if (/missing go\.sum entry|no required module provides package/i.test(output)) {
    return {
      id: "diag-go-mod-tidy",
      command: "go mod tidy",
      label: "Tidy Go modules",
      reason: "Go module dependencies are out of sync",
      mutates: true,
    };
  }
  // biome-ignore format: pinned line format in scripts/error-classifier-contract.test.ts
  if (/no matching package named|failed to select a version/i.test(output) && context?.stacks?.includes("rust")) {
    return {
      id: "diag-cargo-fetch",
      command: "cargo fetch",
      label: "Fetch Cargo crates",
      reason: "A Rust dependency wasn't resolved",
      mutates: true,
    };
  }
  return null;
}

function isSafeBranchToken(branch: string | null | undefined): branch is string {
  if (!branch) return false;
  return /^[A-Za-z0-9._/-]+$/.test(branch);
}

function normalizeCmd(command: string): string {
  return command.trim().replace(/\s+/g, " ");
}

function hasDirtyGitOutput(output: string): boolean {
  const trimmed = output.trim();
  if (!trimmed) return false;
  if (/nothing to commit,\s*working tree clean/i.test(trimmed)) return false;
  return true;
}

/**
 * Analyzes one Console execution result (or error) and proposes structured
 * file references, diagnostic follow-up commands, and Mavi/timeout actions.
 */
export function analyzeConsoleExecution(
  entry: ConsoleExecutionLike,
  context: ConsoleContext | null = null,
): ConsoleOutputAnalysis {
  if (entry.running) {
    return {
      kind: "ok",
      summary: "Command is running.",
      fileRefs: [],
      followUps: [],
      canAskMavi: false,
      canRetryLonger: false,
    };
  }

  const res = entry.result;
  const rawCombined = [res?.stderr_tail ?? "", res?.stdout_tail ?? "", entry.error ?? ""]
    .filter(Boolean)
    .join("\n");
  const cleanOutput = stripAnsi(rawCombined);
  const fileRefs = extractFileReferences(cleanOutput, 8);
  const followUps: ConsoleFollowUp[] = [];
  const seen = new Set<string>();

  if (!res) {
    const summary = entry.error?.trim() || "Command failed to start.";
    if (/command not found|not recognized|ENOENT|No such file or directory/i.test(summary)) {
      addFollowUp(followUps, seen, {
        id: "diag-open-in-shell",
        command: entry.command,
        label: "Open in Shell",
        reason: "Command wasn't found in the bounded environment",
        preferShell: true,
      });
    }
    return {
      kind: "error",
      summary,
      fileRefs,
      followUps,
      canAskMavi: true,
      canRetryLonger: false,
    };
  }

  if (res.policy?.status === "blocked") {
    const summary = res.policy.reason || res.policy.detail || formatRunSummary(res);
    addFollowUp(followUps, seen, {
      id: "diag-blocked-status",
      command: "git status --short",
      label: "Inspect working tree",
      reason: "Blocked by Manvi policy",
    });
    if (context?.git && (context.git.staged > 0 || context.git.unstaged > 0)) {
      addFollowUp(followUps, seen, {
        id: "diag-blocked-diff",
        command: "git diff --stat",
        label: "Review diff summary",
        reason: "Inspect uncommitted edits",
      });
    }
    return {
      kind: "blocked",
      summary,
      fileRefs,
      followUps,
      canAskMavi: true,
      canRetryLonger: false,
    };
  }

  if (res.timed_out) {
    addFollowUp(followUps, seen, {
      id: "diag-timeout-shell",
      command: entry.command,
      label: "Open in Shell",
      reason: "Timed out in bounded Console",
      preferShell: true,
    });
    return {
      kind: "timed_out",
      summary: formatRunSummary(res),
      fileRefs,
      followUps,
      canAskMavi: true,
      canRetryLonger: true,
      retryTimeoutSecs: RETRY_TIMEOUT_SECS,
    };
  }

  if (runPassed(res)) {
    const cmd = normalizeCmd(entry.command);
    if (
      cmd.startsWith("git status") &&
      (hasDirtyGitOutput(cleanOutput) ||
        (context?.git && context.git.staged + context.git.unstaged > 0))
    ) {
      addFollowUp(followUps, seen, {
        id: "next-diff-stat",
        command: "git diff --stat",
        label: "Review diff summary",
        reason: "Working tree has uncommitted changes",
      });
      if (context?.git && context.git.staged > 0) {
        addFollowUp(followUps, seen, {
          id: "next-staged-diff",
          command: "git diff --cached --stat",
          label: "Review staged diff",
          reason: "Staged changes ready to inspect",
        });
      }
    } else if (cmd.startsWith("git diff")) {
      const verify = findVerifyScript(context);
      if (verify) {
        addFollowUp(followUps, seen, {
          id: "next-verify-script",
          command: verify.command,
          label: verify.label,
          reason: "Run checks after reviewing diff",
          preferShell: verify.long_running || undefined,
        });
      }
    }

    return {
      kind: "ok",
      summary: formatRunSummary(res),
      fileRefs,
      followUps,
      canAskMavi: false,
      canRetryLonger: false,
    };
  }

  // Non-zero exit failure diagnostics
  const summary = formatRunSummary(res);

  // biome-ignore format: pinned line format in scripts/error-classifier-contract.test.ts
  if (/CONFLICT \(|Automatic merge failed|fix conflicts|unmerged paths|unresolved conflict/i.test(cleanOutput)) {
    addFollowUp(followUps, seen, {
      id: "diag-conflict-files",
      command: "git diff --name-only --diff-filter=U",
      label: "List conflicted files",
      reason: "Merge conflicts need attention",
    });
    addFollowUp(followUps, seen, {
      id: "diag-conflict-status",
      command: "git status --short",
      label: "Inspect working tree",
      reason: "See conflicted paths",
    });
    const op = context?.git?.operation ?? "";
    if (op.includes("rebase") || /rebase/i.test(entry.command)) {
      addFollowUp(followUps, seen, {
        id: "diag-rebase-abort",
        command: "git rebase --abort",
        label: "Abort rebase",
        reason: "Cancel the in-progress rebase",
        mutates: true,
      });
    } else if (op === "merge" || /\bmerge\b/i.test(entry.command)) {
      addFollowUp(followUps, seen, {
        id: "diag-merge-abort",
        command: "git merge --abort",
        label: "Abort merge",
        reason: "Cancel the in-progress merge",
        mutates: true,
      });
    }
  }

  // biome-ignore format: pinned line format in scripts/error-classifier-contract.test.ts
  if (/local changes.*would be overwritten|Please commit your changes or stash them|cannot (?:pull with )?rebase: You have unstaged changes|working tree is not clean|uncommitted changes/i.test(cleanOutput)) {
    addFollowUp(followUps, seen, {
      id: "diag-dirty-status",
      command: "git status --short",
      label: "Inspect changes",
      reason: "Uncommitted edits blocked the Git command",
    });
    addFollowUp(followUps, seen, {
      id: "diag-dirty-diff",
      command: "git diff --stat",
      label: "Review diff summary",
      reason: "See modified files",
    });
    addFollowUp(followUps, seen, {
      id: "diag-dirty-stash",
      command: "git stash push -u",
      label: "Stash changes",
      reason: "Temporarily set aside uncommitted edits",
      mutates: true,
    });
  }

  if (/no tracking information|no upstream branch|has no upstream branch/i.test(cleanOutput)) {
    addFollowUp(followUps, seen, {
      id: "diag-no-upstream-branches",
      command: "git branch -vv",
      label: "Check branch tracking",
      reason: "Current branch has no upstream",
    });
    if (isSafeBranchToken(context?.git?.branch)) {
      addFollowUp(followUps, seen, {
        id: "diag-set-upstream",
        command: `git push -u origin ${context.git.branch}`,
        label: "Push and set upstream",
        reason: "Publish branch and track origin",
        mutates: true,
      });
    }
  }

  const depFix = installCommandFor(cleanOutput, entry.command, context);
  if (depFix) addFollowUp(followUps, seen, depFix);

  // biome-ignore format: pinned line format in scripts/error-classifier-contract.test.ts
  if (/: command not found|not recognized as an internal or external command|executable file not found|ENOENT|No such file or directory/i.test(cleanOutput)) {
    addFollowUp(followUps, seen, {
      id: "diag-cmd-not-found-shell",
      command: entry.command,
      label: "Open in Shell",
      reason: "Command wasn't found in bounded environment",
      preferShell: true,
    });
  }

  return {
    kind: "failed",
    summary,
    fileRefs,
    followUps,
    canAskMavi: true,
    canRetryLonger: false,
  };
}

/**
 * Formats a bounded diagnostic prompt (< 4000 chars) for Mavi from a Console run.
 */
export function buildMaviDiagnosticPrompt(
  entry: ConsoleExecutionLike,
  analysis: ConsoleOutputAnalysis,
): string {
  const statusParts: string[] = [analysis.kind];
  if (entry.result) {
    if (entry.result.timed_out) statusParts.push("timed out");
    else if (entry.result.exit_code !== null) statusParts.push(`exit ${entry.result.exit_code}`);
    if (entry.result.policy) statusParts.push(`Manvi: ${entry.result.policy.status}`);
  }

  const lines: string[] = [
    "Diagnose this Console command run in the current repository:",
    `Command: ${entry.command}`,
    `Outcome: ${statusParts.join(", ")}`,
    `Summary: ${analysis.summary}`,
  ];

  if (analysis.fileRefs.length > 0) {
    lines.push(`File references: ${analysis.fileRefs.map((ref) => ref.display).join(", ")}`);
  }

  const header = lines.join("\n");
  const stderr = stripAnsi(entry.result?.stderr_tail ?? "").trim();
  const stdout = stripAnsi(entry.result?.stdout_tail ?? "").trim();
  const err = stripAnsi(entry.error ?? "").trim();

  const detailBlocks: string[] = [];
  if (err && !header.includes(err)) detailBlocks.push(`Error:\n${err}`);
  if (stderr) detailBlocks.push(`stderr:\n${stderr}`);
  if (stdout) detailBlocks.push(`stdout:\n${stdout}`);

  if (detailBlocks.length === 0) {
    return header.slice(0, MAX_MAVI_PROMPT_CHARS);
  }

  const body = detailBlocks.join("\n\n");
  const full = `${header}\n\n${body}`;
  if (full.length <= MAX_MAVI_PROMPT_CHARS) return full;

  const remaining = Math.max(0, MAX_MAVI_PROMPT_CHARS - header.length - 20);
  if (remaining === 0) return header.slice(0, MAX_MAVI_PROMPT_CHARS);
  return `${header}\n\n${body.slice(0, remaining)}\n…(clipped)`;
}
