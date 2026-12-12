import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { classifierMatches } from "./error-classifier-scan";

/**
 * A backend error crosses IPC as `{ kind, message, detail? }`, and the one
 * place that reads it is `src/lib/ipc/invoke.ts`. Anything else that searches
 * an error's text, or compares it with a phrase, is a classifier that breaks
 * silently when a Rust message is reworded, or wrapped by a caller that
 * prefixes it, and (for a message that quotes repository content) one the
 * repository can write to.
 *
 * `error-classifier-scan.ts` finds those by where a value comes from (a catch
 * binding, `.message`, `String(x)`, `formatError(x)`, and what is derived from
 * them) and not by what it is called. Every match outside the guard must be in
 * one of the two lists below, **by its exact source line**, so a new `includes`
 * in a listed file is a new failure. The lists can only shrink: an entry whose
 * line stops matching fails too. What the scan cannot see is named in
 * error-classifier-evasion.test.ts.
 */
const SRC = fileURLToPath(new URL("../src/", import.meta.url));
const GUARD = "lib/ipc/invoke.ts";

interface Entry {
  file: string;
  /** The source line, trimmed, exactly as the scan reports it. */
  line: string;
  /** How many matches that line holds. */
  count?: number;
  why: string;
}

/** Matches that do not classify a backend error. */
const NOT_A_CLASSIFIER: readonly Entry[] = [
  { file: "lib/branches/reflogFilter.ts", line: "return terms.every((term) => haystack.includes(term));", why: "matches the commit filter's text against a reflog entry's message, which is git data being shown, not an error" },
  { file: "lib/components/CommitRow.svelte", line: "const match = msg.match(/^([a-zA-Z]+)(\\([^\\)]+\\))?(!)?:\\s/);", why: "parses a commit subject's conventional-commit prefix, which is data the user wrote" },
  { file: "lib/diagnostics/diagnostics.ts", line: "return /effect_update_depth_exceeded/i.test(message)", why: "recognises the webview's own console noise, not a backend error" },
  { file: "lib/diagnostics/diagnostics.ts", line: "|| /svelte\\.dev\\/e\\/effect_update_depth_exceeded/i.test(message);", why: "recognises the webview's own console noise, not a backend error" },
  { file: "lib/diagnostics/diagnostics.ts", line: "if (message.includes(\"read and wrote the same state\")) return message;", why: "recognises the webview's own console noise, not a backend error" },
  { file: "lib/diagnostics/diagnostics.ts", line: "if (text.startsWith(\"[TAURI] Couldn't find callback id \")) return true;", why: "recognises the Tauri runtime's console noise" },
  { file: "lib/diagnostics/diagnostics.ts", line: "text.includes(", why: "recognises the Tauri runtime's console noise (the IPC custom protocol fallback)" },
  { file: "lib/diagnostics/diagnostics.ts", line: "if (text.startsWith(\"[hmr] Failed to reload \")) return true;", why: "recognises the dev server's console noise" },
  { file: "lib/diagnostics/diagnostics.ts", line: "return /^ResizeObserver loop (?:limit exceeded|completed with undelivered notifications)\\.?$/.test(text);", why: "recognises the browser's own console noise" },
  { file: "lib/diagnostics/diagnostics.ts", line: "&& entry.message.trim() === \"xterm.js: null\"", why: "drops a restored console entry that @xterm/addon-webgl logged on a lost WebGL context in older builds; webview console noise from a third-party renderer, not a backend error" },
  { file: "lib/diff/unifiedPatch.ts", line: "if (rawLine.startsWith(\"new file mode \")) {", why: "reads an extended header line of git's unified diff format, which is the content being parsed, not an error" },
  { file: "lib/diff/unifiedPatch.ts", line: "if (rawLine.startsWith(\"deleted file mode \")) {", why: "reads an extended header line of git's unified diff format, which is the content being parsed, not an error" },
  { file: "lib/firebase/rolloutState.ts", line: "sublabel: displayText((rollout.commit?.message ?? \"\").split(\"\\n\")[0]),", why: "takes the first line of a commit message to show" },
  { file: "lib/platform.ts", line: "return /Mac/i.test(platform) || /Macintosh|Mac OS X/i.test(ua);", why: "reads the browser's user agent, not an error" },
  { file: "lib/pulse/metrics.ts", line: "const newline = message.indexOf(\"\\n\");", why: "finds the end of a commit subject line" },
  { file: "lib/repos/gitPreflight.ts", line: "const at = e.lastIndexOf(\"@\");", why: "validates an email address the user typed (`e` is the email)" },
  { file: "lib/repos/gitPreflight.ts", line: "if (e.length > 320 || /[\\s<>\\u0000-\\u001f\\u007f]/.test(e) || at <= 0 || at === e.length - 1) {", why: "validates an email address the user typed (`e` is the email)" },
  { file: "lib/stores/mutationScan.ts", line: "if (isRange(inner) && !templateType.test(String((inner as { type?: unknown }).type))) {", why: "tests a syntax-tree node's type name in a source scan" },
  { file: "lib/stores/repoStore.ts", line: "message.split(\"\\n\")[0].slice(0, 80),", count: 3, why: "takes the first line of the commit message the user typed, for the activity label" },
  { file: "lib/stores/sourceScan.ts", line: "const next = rest.search(/\\n  (?:async )?function \\w+\\(|\\n<\\/script>/);", why: "searches source text for the next function, in a source scan" },
  { file: "lib/terminal/xtermLogger.ts", line: "return trimmed === \"\" || trimmed === \"null\" || trimmed === \"undefined\";", count: 2, why: "recognises the empty shader/program info log that @xterm/addon-webgl hands its logger on a lost WebGL context (`null` coerced to text); a third-party renderer's log message, not a backend error" },
  { file: "lib/health/hostLoad.ts", line: "return trimmed.endsWith(\".\") ? trimmed : `${trimmed}.`;", why: "ends a host-load notice with a full stop before showing it; nothing is decided from the text" },
];

/**
 * Backend text still read for a phrase. Each is a command error, a report
 * struct or a third party's output that has no kind to carry yet, so it is a
 * follow-up, named here so it is not forgotten and cannot grow.
 */
const REMAINING_TEXT_READERS: readonly Entry[] = [
  { file: "lib/mavi/changes.ts", line: "const header = /^@@ -(\\d+)(?:,(\\d+))? \\+(\\d+)(?:,(\\d+))? @@/.exec(line);", why: "parses the hunk header of git's unified diff format (a patch the Mavi host read with `git diff`), not an error message; the format is git's documented output, not text that a kind could replace" },
  { file: "lib/mavi/changes.ts", line: "if (/^Binary files /.test(line)) binary = true;", why: "git's unified diff format marks a binary file with this line; part of the same patch parse as the entry above, not an error message" },
  { file: "lib/async/deferral.ts", line: "return message.includes(DEFERRED_UNDER_LOAD_MARKER);", why: "text helper for already-flattened strings (toast severity, diagnostics severity, autoInit reports, githubAlerts report fields) that carry no kind; pinned to the Rust marker by deferral.test.ts. The command-error retry in invoke.ts does not use it" },
  { file: "lib/async/deferral.ts", line: "return message.includes(RUN_TIMEOUT_MARKER) && !message.includes(SLOT_WAIT_SUFFIX);", count: 2, why: "outcomeUnknown reads the `create issue` outcome struct's error text (workbench/taskIssue.ts); that struct has no kind field yet" },
  { file: "lib/branches/deleteEscalation.ts", line: "if (text.includes(WORKTREE_GUARD) || text.includes(GIT_WORKTREE_REFUSAL)) {", count: 2, why: "reads git's own refusal wording for `branch -d` plus a Rust guard; typing it means the backend classifying git's stderr into branch-delete kinds, which no card has asked for yet" },
  { file: "lib/branches/deleteEscalation.ts", line: "if (text.includes(DEFAULT_BRANCH_GUARD)) {", why: "a Rust guard's wording on a branch delete refusal; see the entry above" },
  { file: "lib/branches/deleteEscalation.ts", line: "if (text.includes(UNMERGED_MARKER)) {", why: "git's own wording for an unmerged branch; see the entry above" },
  { file: "lib/coverage/report.ts", line: "/No such file or directory \\(os error 2\\)/i.test(output) ||", why: "classifies the output of a coverage command the user's tooling ran; third-party text with no typed channel" },
  { file: "lib/coverage/report.ts", line: "/Failed to spawn \\S+: no such program:/i.test(output)", why: "classifies a coverage command's output for the runner's spawn refusal; the Rust runner has no kind for it (SpawnNotFound was dropped as unconsumed)" },
  { file: "lib/coverage/report.ts", line: "if (/outside the purpose-specific command allowlist/i.test(output)) {", why: "classifies a coverage command's output for the allowlist refusal; third-party-shaped text with no typed channel" },
  { file: "lib/coverage/report.ts", line: "/npx canceled due to missing packages/i.test(output) ||", why: "classifies npx's own output" },
  { file: "lib/coverage/report.ts", line: "/no YES option/i.test(output)", why: "classifies npx's own output" },
  { file: "lib/coverage/report.ts", line: "/(?:Cannot find (?:dependency|package|module)|MISSING DEPENDENCY|Failed to load)[^\\n]*@vitest\\/coverage-(?:v8|istanbul)/i.test(", why: "classifies vitest's own output for a missing coverage provider" },
  { file: "lib/coverage/report.ts", line: "/@vitest\\/coverage-(?:v8|istanbul)[^\\n]*(?:not found|missing|not installed)/i.test(output)", why: "classifies vitest's own output for a missing coverage provider" },
  { file: "lib/coverage/report.ts", line: "if (/wrapper ['`].*['`] is not a repository file/i.test(output)) {", why: "classifies the command gate's refusal text for a coverage run; no typed channel" },
  { file: "lib/diff/turnCheckpoints.ts", line: "return DIRTY_WORKTREE_RESTORE_PATTERNS.some((pattern) => pattern.test(text));", why: "reads restore_turn_checkpoint's dirty-worktree refusal wording to offer a destructive force=true confirmation; restore_turn_checkpoint returns plain strings and has no typed IpcErrorKind for dirty worktree yet" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"code scanning is not enabled\") ||", why: "reads `gh api`'s own wording to tell a disabled product from a failure; `unavailable_reason` on the report is the typed channel and this is its fallback" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"code scanning is disabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"advanced security must be enabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"dependabot alerts are disabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"dependabot alerts are not enabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"dependabot is not enabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"dependabot is not currently enabled\") ||", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/health/githubAlerts.ts", line: "text.includes(\"no analysis found\")", why: "`gh api` wording; see the first githubAlerts entry" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/Cannot find (?:module|package)|ERR_MODULE_NOT_FOUND|Module not found/i.test(output)) {", why: "classifies the Console output of a command the user ran (node, npm, bundlers) to propose an install; third-party text, not a Waylode backend error, and with no typed channel" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/ModuleNotFoundError|No module named|ImportError/i.test(output)) {", why: "classifies the Console output of a user-run python command to propose an install; third-party text, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/missing go\\.sum entry|no required module provides package/i.test(output)) {", why: "classifies the Console output of a user-run go command to propose `go mod tidy`; third-party text, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/no matching package named|failed to select a version/i.test(output) && context?.stacks?.includes(\"rust\")) {", why: "classifies the Console output of a user-run cargo command to propose an update; third-party text, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/nothing to commit,\\s*working tree clean/i.test(trimmed)) return false;", why: "reads git's own status wording in a Console command's output to decide whether the tree is dirty; git's output, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/command not found|not recognized|ENOENT|No such file or directory/i.test(summary)) {", why: "classifies the shell's own failure summary for a Console command; shell text, not a Waylode error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/CONFLICT \\(|Automatic merge failed|fix conflicts|unmerged paths|unresolved conflict/i.test(cleanOutput)) {", why: "reads git's merge conflict wording in a Console command's output to offer the resolver; git's output, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/local changes.*would be overwritten|Please commit your changes or stash them|cannot (?:pull with )?rebase: You have unstaged changes|working tree is not clean|uncommitted changes/i.test(cleanOutput)) {", why: "reads git's dirty-tree refusal wording in a Console command's output to offer a stash; git's output, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/no tracking information|no upstream branch|has no upstream branch/i.test(cleanOutput)) {", why: "reads git's missing-upstream wording in a Console command's output to offer setting one; git's output, not a backend error" },
  { file: "lib/terminal/consoleDiagnostics.ts", line: "if (/: command not found|not recognized as an internal or external command|executable file not found|ENOENT|No such file or directory/i.test(cleanOutput)) {", why: "classifies the shell's and runtimes' own missing-executable wording in a Console command's output; third-party text, not a backend error" },
  { file: "lib/terminal/consoleSuggestions.ts", line: "return /shell syntax|without a shell/i.test(errorMessage);", why: "reads the Console runner's refusal of shell syntax in a command the user typed; the runner rejects with plain text and has no kind for it yet" },
  { file: "lib/terminal/inputQueue.ts", line: "return SESSION_GONE.test(String(error));", why: "recognises the terminal host's \"no such session\" rejection of a write; those commands reject with plain strings and need a kind of their own" },
  { file: "lib/ui/formatError.ts", line: "return /\\bfile not found:/i.test(reason);", why: "reads the `File not found:` phrase of get_file_blob/get_file_content from a coverage reason string the caller already flattened; needs a kind on that command's error" },
  { file: "lib/workbench/repositoryRelink.ts", line: "if (NOT_A_REPOSITORY.test(message)) return { state: \"missing\", path, detail: `${repo.name} was not found at ${path}. It was moved or deleted; relink it to where it is now.` };", why: "reads the not-a-repository refusal of a workbench command; those commands reject with plain strings and need a kind of their own" },
  { file: "lib/workbench/taskModel.ts", line: "if (lower.includes(\"not served\") || lower.includes(\"errnotserved\") || lower.includes(\"capability is unavailable\")) {", count: 1, why: "classifies a Manvi worker's failure text for the task UI; the worker is a separate process with its own wording and no typed channel" },
  { file: "lib/agents/alerts.ts", line: "} else if (rawAtt && /^(failed|error|crashed|stopped on an error)\\b/i.test(rawAtt)) {", why: "reads an agent session's free-text attention line to mark it failed; the line is the agent CLI's own wording and the session payload has no state for it yet" },
  { file: "lib/components/WorktreesPanel.svelte", line: "if (!force && wt.dirty_files === 0 && failure.includes(\"Hook 'pre_remove'\")) {", why: "reads the failed `pre_remove` hook phrase of the remove-worktree refusal to offer the forced fallback; needs a kind on that refusal" },
  { file: "lib/components/mavi/MaviChanges.svelte", line: "if (!force && /uncommitted changes|force=true/i.test(msg)) {", why: "reads the dirty-worktree refusal of a turn-checkpoint restore to offer the forced restore; needs a kind on that refusal" },
  { file: "lib/files/openDocuments.ts", line: "/too large|exceeds.*(?:8\\s*m|limit)|maximum.*size/i.test(error);", why: "reads the size refusal of the file-blob read to fall back to the buffered open; needs a kind on that command's error" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"only have one pending review\") ||", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "(msg.includes(\"pending review\") && (msg.includes(\"already\") || msg.includes(\"exists\")))", count: 3, why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"not found\") ||", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"could not resolve to a node\") ||", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"already submitted\") ||", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"not pending\") ||", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/github/prReviewSession.ts", line: "msg.includes(\"has already been\")", why: "reads GitHub's own GraphQL error wording for a pending review; a third party's text, and the forge command returns it without a kind" },
  { file: "lib/mavi/gitStatus.ts", line: "if (detail && /untrusted|not trusted|trust this repository|trust gate/i.test(detail)) {", why: "classifies the error strings of the Mavi git-status report (`error`, `runs_error`, `prs_error`) for the trust refusal; the report struct carries text and no kind" },
  { file: "lib/mavi/gitStatus.ts", line: "(detail && /gh.*not found|github cli|not installed|missing.*gh|no such file.*gh/i.test(detail))", why: "classifies the same report strings for a missing GitHub CLI; the report struct carries text and no kind" },
  { file: "lib/mavi/gitStatus.ts", line: "if (detail && /rate limit|secondary rate|api rate|403.*limit|throttl/i.test(detail)) {", why: "classifies the same report strings for GitHub's rate limit, which is GitHub's wording passed through; the report struct carries text and no kind" },
  { file: "lib/mavi/store.svelte.ts", line: "return /modified or untracked|uncommitted|dirty|contains modified|use --force/i.test(message);", why: "reads git's dirty-worktree refusal of a worktree removal to offer the forced removal; needs a kind on that refusal" },
  { file: "lib/repos/tabActions.ts", line: "const isMissing = /cannot access path|no such file|not found/i.test(message);", why: "reads the open-repository failure for a path that is gone, to mark the tab missing; needs a kind on that command's error" },
  { file: "lib/runners/client.ts", line: "return /\\bproxy(?:jump|command)\\b/i.test(message) && /key scan|cannot fetch|paste its public key/i.test(message);", count: 2, why: "reads the host-key scan refusal for a ProxyJump/ProxyCommand host to offer paste mode; the runner commands reject with plain strings and need a kind" },
  { file: "lib/runners/client.ts", line: "message.includes(\"[approval_required]\") ||", why: "reads the bracketed code the runner launch gate puts in its error string; a kind in all but transport, until runner errors carry one" },
  { file: "lib/runners/client.ts", line: "message.includes(\"[approval_reask]\") ||", why: "reads the bracketed code the runner launch gate puts in its error string; a kind in all but transport, until runner errors carry one" },
  { file: "lib/runners/client.ts", line: "message.includes(\"[host_key_changed]\")", why: "reads the bracketed code the runner launch gate puts in its error string; a kind in all but transport, until runner errors carry one" },
  { file: "lib/terminal/outputCredit.ts", line: "return !String(error).includes(INVALID_ACK_MARKER);", why: "recognises the terminal host's rejection of an output acknowledgement so it is not retried; those commands reject with plain strings and need a kind of their own" },
  { file: "lib/worktrees/setupRequests.ts", line: "message.includes(\"not been approved\") ||", why: "reads the worktree-setup refusal of the launch command to offer the approval step; that command rejects with a plain string and needs a kind" },
  { file: "lib/worktrees/setupRequests.ts", line: "message.includes(\"no `run` commands\") ||", why: "reads the worktree-setup refusal of the launch command to offer the approval step; that command rejects with a plain string and needs a kind" },
  { file: "lib/worktrees/setupRequests.ts", line: "message.includes(\"no worktree hooks file\");", why: "reads the worktree-setup refusal of the launch command to offer the approval step; that command rejects with a plain string and needs a kind" },
];

function walk(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walk(full));
    else if (/\.(ts|svelte)$/.test(entry.name) && !/\.(test|spec)\./.test(entry.name) && !entry.name.endsWith(".d.ts")) {
      out.push(full);
    }
  }
  return out;
}

const key = (file: string, line: string) => JSON.stringify([file, line]);

/** The matches (`file, line`) that exceed what the list allows for that exact line. */
function unlistedMatches(found: Map<string, number>, allowed: readonly Entry[]): string[] {
  const listed = new Map(allowed.map((entry) => [key(entry.file, entry.line), entry.count ?? 1]));
  return [...found].filter(([k, count]) => (listed.get(k) ?? 0) < count)
    .map(([k, count]) => `${k} (${count} found, ${listed.get(k) ?? 0} listed)`);
}

describe("the list pins exact lines", () => {
  const entry: Entry = { file: "lib/a.ts", line: "if (text.includes(OLD)) {", why: "a reason long enough to count" };

  it("accepts the line that was listed", () => {
    expect(unlistedMatches(new Map([[key("lib/a.ts", entry.line), 1]]), [entry])).toEqual([]);
  });

  it("fails a new search in a file that has a listed one", () => {
    const found = new Map([[key("lib/a.ts", entry.line), 1], [key("lib/a.ts", "if (text.includes(NEW)) {"), 1]]);
    expect(unlistedMatches(found, [entry])).toHaveLength(1);
  });

  it("fails a second copy of a listed line", () => {
    expect(unlistedMatches(new Map([[key("lib/a.ts", entry.line), 2]]), [entry])).toHaveLength(1);
  });
});

describe("no error is classified by its text", () => {
  const allowed = [...NOT_A_CLASSIFIER, ...REMAINING_TEXT_READERS];
  const found = new Map<string, number>();
  for (const full of walk(SRC)) {
    const file = path.relative(SRC, full).split(path.sep).join("/");
    if (file === GUARD) continue;
    for (const match of classifierMatches(full, readFileSync(full, "utf8"))) {
      found.set(key(file, match.line), (found.get(key(file, match.line)) ?? 0) + 1);
    }
  }

  it("matches no error text outside the one guard, except the exact lines listed with their reason", () => {
    expect(unlistedMatches(found, allowed)).toEqual([]);
  });

  it("lists nothing that no longer matches, and nothing twice", () => {
    const keys = allowed.map((entry) => key(entry.file, entry.line));
    expect(keys.filter((k, i) => keys.indexOf(k) !== i), "duplicate entries").toEqual([]);
    const stale = allowed.filter((entry) => (found.get(key(entry.file, entry.line)) ?? 0) !== (entry.count ?? 1));
    expect(stale.map((entry) => `${entry.file}: ${entry.line}`)).toEqual([]);
  });

  it("gives every listed entry a real reason", () => {
    for (const entry of allowed) expect(entry.why.length, `${entry.file} ${entry.line}`).toBeGreaterThan(20);
  });

  it("does not list the guard, which is the one place allowed to read an error", () => {
    expect(allowed.filter((entry) => entry.file === GUARD)).toEqual([]);
  });
});
