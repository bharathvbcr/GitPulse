// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
  { file: "lib/commit/coAuthors.ts", line: "return message", why: "hasCoAuthorTrailer splits the commit message the user is writing into lines to find a trailer; data the user wrote, not an error" },
  { file: "lib/commit/coAuthors.ts", line: "if (!TRAILER_LINE_RE.test(lines[idx].trim())) return false;", why: "endsWithTrailerBlock tests the draft commit message's last lines against git's trailer syntax; data the user wrote, not an error" },
  { file: "lib/commit/coAuthors.ts", line: "const lines = trimmedEnd.split(/\\r?\\n/);", why: "appendCoAuthorTrailer splits the draft commit message to place a Co-authored-by trailer; data the user wrote, not an error" },
  { file: "lib/commit/coAuthors.ts", line: "const nonEmpty = message", why: "isCoAuthorTrailerOnly reads the draft commit message's lines to refuse a trailer-only amend; data the user wrote, not an error" },
  { file: "lib/canvas/commitRowCanvas.ts", line: "const match = msg.match(/^([a-zA-Z]+)(\\([^)]+\\))?(!)?:\\s/);", why: "the painted row's copy of CommitRow.svelte's conventional-commit prefix parse: commit data, not an error" },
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
  { file: "lib/diff/wordDiff.ts", line: "if (line.startsWith(\"Binary files \") || line.startsWith(\"GIT binary patch\")) return \"binary\";", why: "reads the header lines of a diff, which is the content being shown" },
  { file: "lib/firebase/rolloutState.ts", line: "sublabel: displayText((rollout.commit?.message ?? \"\").split(\"\\n\")[0]),", why: "takes the first line of a commit message to show" },
  { file: "lib/platform.ts", line: "return /Mac/.test(platform) || /Macintosh|Mac OS X/.test(ua);", why: "reads the browser's user agent, not an error" },
  { file: "lib/pulse/metrics.ts", line: "const newline = message.indexOf(\"\\n\");", why: "finds the end of a commit subject line" },
  { file: "lib/repos/gitPreflight.ts", line: "const at = e.lastIndexOf(\"@\");", why: "validates an email address the user typed (`e` is the email)" },
  { file: "lib/repos/gitPreflight.ts", line: "if (e.length > 320 || /[\\s<>\\u0000-\\u001f\\u007f]/.test(e) || at <= 0 || at === e.length - 1) {", why: "validates an email address the user typed (`e` is the email)" },
  { file: "lib/repos/paths.ts", line: "if (/Mac|Macintosh|Win/i.test(platform) || /Mac OS X|Windows/i.test(ua)) {", why: "reads the browser's platform and user agent, not an error" },
  { file: "lib/stores/mutationScan.ts", line: "if (isRange(inner) && !templateType.test(String((inner as { type?: unknown }).type))) {", why: "tests a syntax-tree node's type name in a source scan" },
  { file: "lib/stores/repoStore.ts", line: "const label = message.split(\"\\n\")[0].slice(0, 80);", why: "takes the first line of the commit message the user typed, for the quick-commit activity label" },
  { file: "lib/stores/repoStore.ts", line: "? message.split(\"\\n\")[0].slice(0, 80)", why: "takes the first line of the commit message the user typed, for the commit activity label" },
  { file: "lib/stores/repoStore.ts", line: "const done = await (label === \"Undo\" ? store.undoLastOp(target, seq) : store.redoLastOp(target, seq));", why: "`label` is the toast button this function was asked to show, \"Undo\" or \"Redo\", not an error" },
  { file: "lib/stores/sourceScan.ts", line: "const next = rest.search(/\\n  (?:async )?function \\w+\\(|\\n<\\/script>/);", why: "searches source text for the next function, in a source scan" },
  { file: "lib/diff/reviewComments.ts", line: "if (message.includes(text.trim())) record();", why: "`message` is the prompt the user sent to Manvi; checks that it still holds the review comments handed over, not an error" },
  { file: "lib/components/mavi/MaviNewThread.svelte", line: "const rest = written.startsWith(sentText) ? written.slice(sentText.length).trim() : written;", why: "`written` is the saved first message and `sentText` the one a thread was started with; keeps what was typed after it, not an error" },
  { file: "lib/diff/patchBuilder.ts", line: "const ids = /^index ([0-9a-f]+)\\.\\.([0-9a-f]+)(?: |$)/.exec(line.content);", why: "reads the object ids on the index line of git's unified diff format out of a loaded patch, not an error" },
  { file: "lib/stores/lappiStore.ts", line: "const match = /^diff --git a\\/.+ b\\/(.+)$/.exec(line);", why: "extractPatchPaths reads the file header lines of git's unified diff format out of a loaded patch, which is the content being parsed, not an error" },
  { file: "lib/terminal/xtermLogger.ts", line: "return trimmed === \"\" || trimmed === \"null\" || trimmed === \"undefined\";", count: 2, why: "recognises the empty shader/program info log that @xterm/addon-webgl hands its logger on a lost WebGL context (`null` coerced to text); a third-party renderer's log message, not a backend error" },
  { file: "lib/github/checkLogs.ts", line: "(text.includes(\"Process completed with exit code \") && !text.includes(\"Process completed with exit code 0\")) ||", count: 2, why: "matches GitHub Actions runner exit-code lines inside a fetched CI job log for the log viewer's error jump navigation, not a backend IPC error" },
];

/**
 * Backend text still read for a phrase. Each is a command error, a report
 * struct or a third party's output that has no kind to carry yet, so it is a
 * follow-up, named here so it is not forgotten and cannot grow.
 */
const REMAINING_TEXT_READERS: readonly Entry[] = [
  { file: "lib/components/runners/reach.ts", line: "return /^\\[([a-z_]+)\\] /.exec(refusal.message)?.[1] ?? null;", why: "reads the bracketed refusal code that RunnerError::into_command_error (runner/error.rs, pinned by its own test) puts first in the message, never a phrase; an unread code shows the generic label. Runner refusals need the code in `detail`" },
  { file: "lib/mavi/changes.ts", line: "const header = /^@@ -(\\d+)(?:,(\\d+))? \\+(\\d+)(?:,(\\d+))? @@/.exec(line);", why: "parses the hunk header of git's unified diff format (a patch the Manvi host read with `git diff`), not an error message; the format is git's documented output, not text that a kind could replace" },
  { file: "lib/mavi/changes.ts", line: "if (/^Binary files /.test(line)) binary = true;", why: "git's unified diff format marks a binary file with this line; part of the same patch parse as the entry above, not an error message" },
  { file: "lib/mavi/reduce.ts", line: "const id = str(obj(meta?.task)?.id) ?? /^Task #(\\S+) created/.exec(text)?.[1];", why: "reads the number Claude Code gave a new task from the result of a TaskCreate call that succeeded, not an error message; a failed call never gets here" },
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
  { file: "lib/coverage/report.ts", line: "/Cannot find dependency '@vitest\\/coverage-v8'/i.test(output) ||", why: "classifies vitest's own output" },
  { file: "lib/coverage/report.ts", line: "if (/wrapper ['`].*['`] is not a repository file/i.test(output)) {", why: "classifies the command gate's refusal text for a coverage run; no typed channel" },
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
  { file: "lib/terminal/outputCredit.ts", line: "return String(error).includes(ACK_REFUSED_UNRUN);", why: "recognises the terminal executor's full-queue refusal, the one acknowledgement failure known not to have run; it rejects with a plain string and has no kind yet, and the text is pinned to executor.rs by outputCredit.test.ts" },
  { file: "lib/ui/formatError.ts", line: "return /\\bfile not found:/i.test(reason);", why: "reads the `File not found:` phrase of get_file_blob/get_file_content from a coverage reason string the caller already flattened; needs a kind on that command's error" },
  { file: "lib/workbench/repositoryRelink.ts", line: "if (NOT_A_REPOSITORY.test(message)) return { state: \"missing\", path, detail: `${repo.name} was not found at ${path}. It was moved or deleted; relink it to where it is now.` };", why: "reads the not-a-repository refusal of a workbench command; those commands reject with plain strings and need a kind of their own" },
  { file: "lib/workbench/taskModel.ts", line: "if (lower.includes(\"not served\") || lower.includes(\"errnotserved\") || lower.includes(\"capability is unavailable\")) {", count: 1, why: "classifies a Manvi worker's failure text for the task UI; the worker is a separate process with its own wording and no typed channel" },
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
