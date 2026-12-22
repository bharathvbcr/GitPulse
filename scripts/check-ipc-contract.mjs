#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Bidirectional IPC contract checker for the Tauri `cmd_*` seam.
 *
 * Parses the Rust command registry (`generate_handler![...]` in
 * src-tauri/src/lib.rs) and every frontend `invoke()` call site under src/,
 * then fails on either direction of drift:
 *
 *   (a) a TS/Svelte invoke of a command the backend never registered
 *       (guaranteed runtime crash the moment that code path runs), or
 *   (b) a registered handler with zero production callers (silent dead API
 *       surface), unless it is explicitly listed in ORPHAN_ALLOWLIST, or
 *   (c) an invoke whose command name cannot be statically resolved (dynamic
 *       call site): reported as manual-review and failed loudly instead of
 *       silently passing an unverified seam, or
 *   (d) an invoked, registered command that src-tauri/capabilities/default.json
 *       does not grant (`allow-cmd-*`): Tauri refuses it for the main window.
 *
 * Exit codes: 0 contract holds · 1 contract violation · 2 internal error.
 *
 * Flags (all optional, used by the tests to simulate drift):
 *   --lib <path>       alternate lib.rs to parse
 *   --src <dir>        alternate frontend root to scan
 *   --extra-dir <dir>  additional directory scanned for invoke call sites
 *                      (repeatable)
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { alignRows } from "./columns.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Repository-relative path in slash form on every platform.
 *
 * These paths are not used to open anything — they are the file references in
 * the violation lines and the report, and one of them is asserted on. Left as
 * `path.relative` output they arrive back-slashed on Windows, which changed
 * both the report's shape and the contract test's expectation there.
 *
 * @param {string} target @returns {string}
 */
function repoRelative(target) {
  return path.relative(REPO_ROOT, target).split(path.sep).join("/");
}
export const DEFAULT_LIB_RS = path.join(REPO_ROOT, "src-tauri", "src", "lib.rs");
export const DEFAULT_SRC_DIR = path.join(REPO_ROOT, "src");

/**
 * The main window's capability file, beside `src/` in the crate. build.rs puts
 * every `generate_handler!` command into the ACL, so a command the frontend
 * invokes is refused at runtime unless this file grants `allow-<command>`.
 *
 * @param {string} libPath
 */
export function capabilitiesPathFor(libPath) {
  return path.resolve(path.dirname(libPath), "..", "capabilities", "default.json");
}

/**
 * Tauri's generated permission for a command: `cmd_foo_bar` -> `allow-cmd-foo-bar`.
 *
 * @param {string} command
 */
export function allowPermissionFor(command) {
  return `allow-${command.replace(/_/g, "-")}`;
}

/**
 * Invoked, registered commands that the capability file does not grant.
 * Returns null when there is no capability file to read, so a caller can say
 * the grant check did not run rather than report it as passed.
 *
 * @param {string} capabilitiesPath
 * @param {Map<string, unknown>} registered
 * @param {Map<string, unknown>} invoked
 * @returns {string[] | null}
 */
export function ungrantedCommands(capabilitiesPath, registered, invoked) {
  if (!existsSync(capabilitiesPath)) return null;
  const capability = JSON.parse(readFileSync(capabilitiesPath, "utf8"));
  const permissions = Array.isArray(capability?.permissions) ? capability.permissions : [];
  /** @type {Set<string>} */
  const granted = new Set();
  for (const entry of permissions) {
    if (typeof entry === "string") granted.add(entry);
    else if (entry && typeof entry.identifier === "string") granted.add(entry.identifier);
  }
  return [...invoked.keys()]
    .filter((name) => registered.has(name) && !granted.has(allowPermissionFor(name)))
    .sort();
}

/**
 * Registered handlers intentionally kept Rust-only today. Every entry needs a
 * justification; any NEW orphan still fails the check, so this list cannot
 * quietly grow. Stale entries (handler removed from the registry) also fail,
 * keeping the list honest.
 */
export const ORPHAN_ALLOWLIST = Object.freeze({});

/**
 * Invoked commands whose frontend wrappers are intentionally staged ahead of
 * UI wiring (tracked under a separate insight). Every entry requires a
 * non-empty justification; any command that becomes reachable or is deleted
 * immediately fails as a stale allowlist entry.
 */
export const UNREACHABLE_WRAPPER_ALLOWLIST = Object.freeze({
  cmd_updater_apply:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_channel_status:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_check:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_download_and_stage:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_readiness:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_rollback:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
  cmd_updater_set_channel:
    "Tracked under self-updater UI wiring; wrapper in src/lib/updates/updaterClient.ts is staged ahead of UI controls.",
});

// "coverage" is deliberately absent: src/lib/coverage holds production invoke
// sites, while vitest's coverage/ output lives at the repo root, which is
// never a scan root.
const SKIP_DIRS = new Set(["node_modules", "dist", ".git", ".svelte-kit", "target"]);
// Tests mock invoke rather than exercise the real seam; production reachability
// is the invariant this checker enforces, so test files are not callers.
const NON_PRODUCTION_FILE = /(^|[\\/])__tests__([\\/])|\.(test|spec)\.[cm]?[jt]s$|\.d\.ts$/i;
const FRONTEND_EXT = new Set([".ts", ".svelte"]);
const HANDLER_ENTRY = /^(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*$/;
/**
 * Callee names that count as IPC invocation. Anchored and exact: an unanchored
 * substring match would let helpers like `safeInvoke` or `reinvoke` fabricate
 * contract entries, masking real orphans (false pass) or inventing phantom
 * missing commands (false fail). A new wrapper name must be added here
 * explicitly — fail-closed, like every other list in this checker.
 * `tauriInvoke` is Tauri's own `invoke` imported under another name by
 * src/lib/diagnostics/logFiles.ts, which must not record its failures through
 * the wrapper in src/lib/ipc/invoke.ts.
 */
const INVOKE_CALLEE = /^(?:invoke|invokeFn|tauriInvoke)$/;

/**
 * Extract the token list inside `generate_handler![ ... ]`.
 *
 * @param {string} source
 * @returns {string} comma-separated raw entries
 */
export function extractHandlerList(source) {
  const marker = "generate_handler![";
  const start = source.indexOf(marker);
  if (start === -1) {
    throw new Error("could not find `generate_handler![` in lib.rs");
  }
  let depth = 0;
  for (let i = start + marker.length - 1; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === "[") depth += 1;
    if (ch === "]") {
      depth -= 1;
      if (depth === 0) return source.slice(start + marker.length, i);
    }
  }
  throw new Error("`generate_handler![...]` is never closed in lib.rs");
}

/**
 * Parse registered command ids. Entries may be bare (`cmd_x`) or qualified
 * (`module::cmd_x`); the command id is the last path segment.
 *
 * @param {string} libRsSource
 * @returns {{ handlers: Map<string, { raw: string, line: number }>, errors: string[] }}
 */
export function parseRegisteredHandlers(libRsSource) {
  const block = extractHandlerList(libRsSource);
  const prefix = libRsSource.slice(0, libRsSource.indexOf(block));
  const baseLine = prefix.split("\n").length;
  const handlers = new Map();
  const errors = [];
  for (const rawEntry of block.split(",")) {
    const raw = rawEntry.replace(/\/\/.*$/gm, "").trim();
    if (raw === "") continue;
    if (!HANDLER_ENTRY.test(raw)) {
      errors.push(`unparseable generate_handler entry: ${JSON.stringify(raw.trim())}`);
      continue;
    }
    const name = raw.split("::").pop();
    if (!handlers.has(name)) {
      handlers.set(name, { raw, line: baseLine + rawEntry.split("\n").length - 1 });
    }
  }
  return { handlers, errors };
}

/**
 * Every `#[tauri::command]` function defined in the Rust crate.
 *
 * A command can be annotated and never added to `generate_handler!`. That
 * compiles cleanly, and nothing else notices: the registry does not list it,
 * so it is not an orphan, and no frontend calls it, so it is not missing. It
 * is simply a dead IPC entry point wearing the same attribute as a live one.
 *
 * @param {string[]} roots directories to scan for .rs files
 * @returns {Map<string, { file: string, line: number }>}
 */
export function scanAnnotatedCommands(roots) {
  /** @type {Map<string, { file: string, line: number }>} */
  const found = new Map();
  /** @param {string} dir */
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full);
        continue;
      }
      if (!entry.name.endsWith(".rs")) continue;
      const lines = readFileSync(full, "utf8").split("\n");
      for (let index = 0; index < lines.length; index += 1) {
        // A command the headless build also compiles is declared
        // `#[cfg_attr(feature = "gui", tauri::command...)]`: the desktop
        // registers it, the headless build calls it as a plain function.
        if (!/^\s*#\[(?:cfg_attr\(feature = "gui", )?tauri::command\b/.test(lines[index])) continue;
        // The fn may sit a few lines below the attribute (other attributes,
        // doc comments, or a multi-line signature can intervene).
        for (let ahead = index + 1; ahead < Math.min(index + 8, lines.length); ahead += 1) {
          const match = /^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(
            lines[ahead],
          );
          if (match) {
            if (!found.has(match[1])) {
              found.set(match[1], { file: repoRelative(full), line: ahead + 1 });
            }
            break;
          }
        }
      }
    }
  };
  for (const root of roots) {
    if (existsSync(root)) walk(root);
  }
  return found;
}

/**
 * Recursively collect production .ts/.svelte files under each root.
 *
 * @param {string[]} roots
 * @returns {string[]}
 */
export function collectFrontendFiles(roots) {
  /** @type {string[]} */
  const files = [];
  /**
   * @param {string} dir
   */
  const visit = (dir) => {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return; // unreadable/missing optional dir: nothing to scan
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (!SKIP_DIRS.has(entry.name)) visit(full);
        continue;
      }
      if (!entry.isFile()) continue;
      if (!FRONTEND_EXT.has(path.extname(entry.name))) continue;
      if (NON_PRODUCTION_FILE.test(entry.name)) continue;
      files.push(full);
    }
  };
  for (const root of roots) visit(root);
  return files.sort();
}

/**
 * @param {string} content
 * @param {number} index
 */
function lineNumber(content, index) {
  return content.slice(0, index).split("\n").length;
}

/** @param {string} name */
function escapeRegex(name) {
  return name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

const IDENT_CHAR = /[A-Za-z0-9_$]/;

/**
 * Returns the index just past the string / template literal / comment that
 * starts at `start`. Their contents are opaque to generic detection: text
 * like `"a<b"` must never open a span that swallows unrelated code.
 *
 * @param {string} content
 * @param {number} start
 * @returns {number}
 */
function skipOpaque(content, start) {
  const n = content.length;
  const opener = content[start];
  if (opener === "/" && content[start + 1] === "/") {
    const nl = content.indexOf("\n", start);
    return nl === -1 ? n : nl; // the newline itself stays
  }
  if (opener === "/" && content[start + 1] === "*") {
    const end = content.indexOf("*/", start + 2);
    return end === -1 ? n : end + 2;
  }
  let i = start + 1;
  while (i < n) {
    const ch = content[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === opener) return i + 1;
    if (opener === "`" && ch === "$" && content[i + 1] === "{") {
      // Template interpolation: ride out the balanced braces.
      let depth = 0;
      i += 1;
      while (i < n) {
        if (content[i] === "{") depth += 1;
        else if (content[i] === "}") {
          depth -= 1;
          if (depth === 0) break;
        }
        i += 1;
      }
    }
    i += 1;
  }
  return i;
}

/**
 * Blanks every balanced generic parameter list attached to an identifier
 * (`invoke<Guarded<string>>` → `invoke` + spaces), leaving all other
 * characters — and every character offset — exactly where they were, so line
 * numbers computed from match indexes stay correct.
 *
 * Depth-counted rather than nesting-budgeted: the earlier one-level regex
 * made `invoke<Guarded<string[]>>` visible but three levels invisible, so
 * real call sites silently vanished and their handlers read as orphaned. A
 * `<` only opens a span when it directly hugs identifier characters, which
 * leaves comparison operators (`a < b`) alone; string literals and comments
 * are opaque, and an unterminated span is left untouched. Spans may cross
 * newlines (multi-line generics are real call sites); the newline characters
 * themselves survive blanking so line numbering holds.
 *
 * @param {string} content
 * @returns {string}
 */
export function blankGenericParameters(content) {
  const chars = content.split("");
  const n = content.length;
  let i = 0;
  while (i < n) {
    const ch = content[i];
    if (ch === '"' || ch === "'" || ch === "`" || (ch === "/" && (content[i + 1] === "/" || content[i + 1] === "*"))) {
      i = skipOpaque(content, i);
      continue;
    }
    if (!IDENT_CHAR.test(ch)) {
      i += 1;
      continue;
    }
    while (i < n && IDENT_CHAR.test(content[i])) i += 1;
    // A generic opens only immediately after an identifier.
    if (content[i] !== "<") continue;
    let depth = 0;
    let close = -1;
    let j = i;
    while (j < n) {
      const c = content[j];
      if (c === '"' || c === "'" || c === "`") {
        // String-literal types inside a generic stay opaque.
        j = skipOpaque(content, j);
        continue;
      }
      if (c === "<") depth += 1;
      else if (c === ">") {
        depth -= 1;
        if (depth === 0) {
          close = j;
          break;
        }
      }
      j += 1;
    }
    // Unterminated: not a generic; leave the text untouched.
    if (close === -1) continue;
    for (let k = i; k <= close; k += 1) {
      if (chars[k] !== "\n") chars[k] = " ";
    }
    i = close + 1;
  }
  return chars.join("");
}

/**
 * Scan frontend files for invoke-style call sites.
 *
 * Recognized shapes: `invoke("x")`, `invoke<T>("x")`, aliased direct calls
 * whose identifier contains "invoke" (e.g. the stores' `invokeFn`), plus
 * single-identifier arguments (`invoke(NAME)`), which are resolved against
 * same-file `const/let/var NAME = "literal"` declarations. Anything else
 * (interpolated templates, cross-module indirection) becomes a manual-review
 * item instead of a guess.
 *
 * @param {string[]} files
 * @returns {{
 *   invoked: Map<string, Array<{ file: string, line: number }>>,
 *   manualReviews: Array<{ file: string, line: number, detail: string }>,
 *   siteCount: number,
 * }}
 */
export function scanInvokeCallSites(files) {
  /** @type {Map<string, Array<{ file: string, line: number }>>} */
  /** @type {Map<string, Array<{ file: string, line: number }>>} */
  const invoked = new Map();
  /** @type {Array<{ file: string, line: number, detail: string }>} */
  const manualReviews = [];
  let siteCount = 0;
  /**
   * @param {string} name
   * @param {{ file: string, line: number }} site
   */
  const record = (name, site) => {
    const sites = invoked.get(name);
    if (sites) sites.push(site);
    else invoked.set(name, [site]);
    siteCount += 1;
  };
  // Literal first argument: 'x' / "x" / `x` (backticks rejected if interpolated).
  // Generic parameter lists are stripped from each line before matching, so
  // `invoke<Guarded<string>>("x")` matches the same shape as `invoke("x")`
  // at any nesting depth.
  const literalCall = /\b([A-Za-z_$][\w$]*)\s*\(\s*(['"`])([^'"`\n]*)\2/g;
  // Identifier first argument: possibly-dynamic command name.
  const dynamicCall = /\b([A-Za-z_$][\w$]*)\s*\(\s*([A-Za-z_$][\w$]*)\s*[,)\n]/g;

  for (const file of files) {
    const content = readFileSync(file, "utf8");
    const relFile = repoRelative(file);
    // Offset-preserving, so line numbers derived from match indexes remain
    // exact against the original file.
    const callable = blankGenericParameters(content);

    for (const match of callable.matchAll(literalCall)) {
      const [, callee, , arg] = match;
      if (!INVOKE_CALLEE.test(callee)) continue;
      const line = lineNumber(callable, match.index);
      if (arg.includes("${")) {
        manualReviews.push({
          file: relFile,
          line,
          detail: `interpolated template passed to ${callee}()`,
        });
        continue;
      }
      if (!invoked.has(arg)) invoked.set(arg, []);
      record(arg, { file: relFile, line });
    }

    for (const match of callable.matchAll(dynamicCall)) {
      const [, callee, argIdent] = match;
      if (!INVOKE_CALLEE.test(callee)) continue;
      const declRe = new RegExp(
        `(?:^|[^\\w$.])(?:const|let|var)\\s+${escapeRegex(argIdent)}\\s*(?::[^=;\\n]+)?=\\s*(['"\`])([^'"\\\`\n]+)\\1`,
      );
      const decl = declRe.exec(callable);
      const line = lineNumber(callable, match.index);
      if (decl && !decl[2].includes("${")) {
        record(decl[2], { file: relFile, line });
      } else {
        manualReviews.push({
          file: relFile,
          line,
          detail: `dynamic command name ${argIdent} could not be resolved locally`,
        });
      }
    }
  }
  return { invoked, manualReviews, siteCount };
}

/**
 * Parse every string literal member of `export type HostWorkbenchMethod = ...;`
 * from `src/lib/workbench/hostRequest.ts`.
 *
 * @param {string} source
 * @returns {Set<string>}
 */
export function parseHostWorkbenchMethods(source) {
  const block = /export\s+type\s+HostWorkbenchMethod\s*=([\s\S]*?);/.exec(source);
  if (!block) return new Set();
  /** @type {Set<string>} */
  const methods = new Set();
  for (const match of block[1].matchAll(/(['"])([A-Za-z0-9_.-]+)\1/g)) {
    methods.add(match[2]);
  }
  return methods;
}

/**
 * Scan production files (excluding hostRequest.ts itself) for `hostRequest(...)`
 * calls over `cmd_workbench_request`.
 *
 * @param {string[]} files
 * @returns {{
 *   invoked: Map<string, Array<{ file: string, line: number }>>,
 *   manualReviews: Array<{ file: string, line: number, detail: string }>,
 *   siteCount: number,
 * }}
 */
export function scanHostRequestCallSites(files) {
  /** @type {Map<string, Array<{ file: string, line: number }>>} */
  const invoked = new Map();
  /** @type {Array<{ file: string, line: number, detail: string }>} */
  const manualReviews = [];
  let siteCount = 0;
  /**
   * @param {string} name
   * @param {{ file: string, line: number }} site
   */
  const record = (name, site) => {
    const sites = invoked.get(name);
    if (sites) sites.push(site);
    else invoked.set(name, [site]);
    siteCount += 1;
  };
  const literalCall = /\bhostRequest\s*\(\s*(['"`])([^'"`\n]*)\1/g;
  const dynamicCall = /\bhostRequest\s*\(\s*([A-Za-z_$][\w$]*)\s*[,)\n]/g;

  for (const file of files) {
    const content = readFileSync(file, "utf8");
    const relFile = repoRelative(file);
    const callable = blankGenericParameters(content);

    for (const match of callable.matchAll(literalCall)) {
      const prefix = callable.slice(Math.max(0, match.index - 24), match.index);
      if (/\bfunction\s+$/.test(prefix)) continue;
      const arg = match[2];
      const line = lineNumber(callable, match.index);
      if (arg.includes("${")) {
        manualReviews.push({
          file: relFile,
          line,
          detail: "interpolated template passed to hostRequest()",
        });
        continue;
      }
      record(arg, { file: relFile, line });
    }

    for (const match of callable.matchAll(dynamicCall)) {
      const prefix = callable.slice(Math.max(0, match.index - 24), match.index);
      if (/\bfunction\s+$/.test(prefix)) continue;
      const argIdent = match[1];
      const declRe = new RegExp(
        `(?:^|[^\\w$.])(?:const|let|var)\\s+${escapeRegex(argIdent)}\\s*(?::[^=;\\n]+)?=\\s*(['"\`])([^'"\\\`\n]+)\\1`,
      );
      const decl = declRe.exec(callable);
      const line = lineNumber(callable, match.index);
      if (decl && !decl[2].includes("${")) {
        record(decl[2], { file: relFile, line });
      } else {
        manualReviews.push({
          file: relFile,
          line,
          detail: `dynamic hostRequest method ${argIdent} could not be resolved locally`,
        });
      }
    }
  }
  return { invoked, manualReviews, siteCount };
}

const ENTRY_POINT_BASENAMES = new Set(["main.ts", "status.ts", "app.ts", "App.svelte"]);

/**
 * Replaces string literals, template literals, and comments with spaces while
 * preserving newlines and character offsets.
 *
 * @param {string} content
 * @returns {string}
 */
function stripCommentsAndStrings(content) {
  const chars = content.split("");
  let i = 0;
  while (i < content.length) {
    const ch = content[i];
    if (
      ch === '"' ||
      ch === "'" ||
      ch === "`" ||
      (ch === "/" && (content[i + 1] === "/" || content[i + 1] === "*"))
    ) {
      const end = skipOpaque(content, i);
      for (let k = i; k < end; k += 1) {
        if (chars[k] !== "\n") chars[k] = " ";
      }
      i = end;
    } else {
      i += 1;
    }
  }
  return chars.join("");
}

/**
 * Matches a balanced delimiter pair starting at `openIdx`.
 *
 * @param {string} str
 * @param {number} openIdx
 * @param {string} openCh
 * @param {string} closeCh
 * @returns {number}
 */
function matchBalanced(str, openIdx, openCh, closeCh) {
  let depth = 0;
  for (let i = openIdx; i < str.length; i += 1) {
    if (str[i] === openCh) depth += 1;
    else if (str[i] === closeCh) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

/**
 * Extracts top-level exported function and arrow-function wrappers in a `.ts`
 * module along with their 1-indexed `[startLine, endLine]` spans.
 *
 * @param {string} content
 * @returns {Array<{ name: string, isDefault: boolean, startLine: number, endLine: number }>}
 */
function parseTopLevelExportedWrappers(content) {
  // Blank generics before stripping strings/comments so inline object types
  // inside `Promise<{ ... }>` never confuse brace matching. Both transforms
  // preserve newlines and character offsets.
  const clean = stripCommentsAndStrings(blankGenericParameters(content));
  /** @type {Array<{ name: string, isDefault: boolean, startLine: number, endLine: number }>} */
  const wrappers = [];
  let depth = 0;
  const n = clean.length;

  for (let i = 0; i < n; i += 1) {
    const ch = clean[i];
    if (ch === "{") {
      depth += 1;
      continue;
    }
    if (ch === "}") {
      depth = Math.max(0, depth - 1);
      continue;
    }
    if (depth !== 0) continue;
    if (
      !clean.startsWith("export", i) ||
      (i > 0 && IDENT_CHAR.test(clean[i - 1])) ||
      (i + 6 < n && IDENT_CHAR.test(clean[i + 6]))
    ) {
      continue;
    }

    const rest = clean.slice(i);
    const fnMatch =
      /^export\s+(default\s+)?(?:async\s+)?function\s*([A-Za-z_$][\w$]*)?/.exec(rest);
    if (fnMatch && (fnMatch[1] || fnMatch[2])) {
      const isDefault = Boolean(fnMatch[1]);
      const name = fnMatch[2] || "default";
      const parenStart = clean.indexOf("(", i + fnMatch[0].length);
      if (parenStart !== -1) {
        const parenEnd = matchBalanced(clean, parenStart, "(", ")");
        if (parenEnd !== -1) {
          let cursor = parenEnd + 1;
          let bodyEnd = -1;
          while (cursor < n) {
            const c = clean[cursor];
            if (c === ";") break;
            if (c === "{") {
              const close = matchBalanced(clean, cursor, "{", "}");
              if (close === -1) break;
              let after = close + 1;
              while (after < n && /\s/.test(clean[after])) after += 1;
              // Skip object-type return annotations such as `: { ok: boolean } | null {`.
              if (
                clean[after] === "{" ||
                clean[after] === "|" ||
                clean[after] === "&" ||
                clean[after] === "["
              ) {
                cursor = after;
                continue;
              }
              bodyEnd = close;
              break;
            }
            cursor += 1;
          }
          if (bodyEnd !== -1) {
            wrappers.push({
              name,
              isDefault,
              startLine: lineNumber(content, i),
              endLine: lineNumber(content, bodyEnd),
            });
            i = bodyEnd;
            continue;
          }
        }
      }
    }

    const constMatch =
      /^export\s+const\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]+)?=>/.exec(
        rest,
      );
    if (constMatch) {
      let j = i + constMatch[0].length;
      while (j < n && /\s/.test(clean[j])) j += 1;
      if (clean[j] === "{") {
        const close = matchBalanced(clean, j, "{", "}");
        if (close !== -1) j = close;
      } else {
        let pd = 0;
        for (; j < n; j += 1) {
          if (clean[j] === "(") pd += 1;
          else if (clean[j] === ")") pd = Math.max(0, pd - 1);
          else if (clean[j] === ";" && pd === 0) break;
        }
      }
      wrappers.push({
        name: constMatch[1],
        isDefault: false,
        startLine: lineNumber(content, i),
        endLine: lineNumber(content, Math.min(j, n - 1)),
      });
      i = j;
    }
  }
  return wrappers;
}

/**
 * Verify production call-graph reachability for every `invoke("cmd_...")` site:
 *   1. The containing module must have at least one non-self runtime production
 *      importer (directly or through a barrel re-export), or be an application
 *      entry point.
 *   2. If the `invoke()` sits inside a top-level exported wrapper function in a
 *      non-entry `.ts` module, that exported symbol must have at least one
 *      non-self production caller (direct import, namespace/dynamic import,
 *      transitive barrel re-export consumer, or same-file non-self reference).
 *
 * @param {string[]} files
 * @param {Map<string, Array<{ file: string, line: number }>>} invoked
 * @param {string[]} srcDirs
 * @param {Readonly<Record<string, string>>} [allowlist]
 * @returns {{
 *   unreachable: Array<{ command: string, file: string, line: number, reason: string }>,
 *   allowedUnreachable: Array<{ command: string, file: string, line: number, reason: string, justification: string }>,
 *   staleUnreachableAllowlist: Array<{ command: string, reason: string }>,
 * }}
 */
export function scanInvokeReachability(
  files,
  invoked,
  srcDirs,
  allowlist = UNREACHABLE_WRAPPER_ALLOWLIST,
) {
  const byResolved = new Map(files.map((file) => [path.resolve(file), file]));
  const srcRootSet = new Set(srcDirs.map((dir) => path.resolve(dir)));
  /** @type {Set<string>} */
  const entryPoints = new Set();
  for (const file of files) {
    const abs = path.resolve(file);
    if (
      srcRootSet.has(path.resolve(path.dirname(abs))) &&
      ENTRY_POINT_BASENAMES.has(path.basename(abs))
    ) {
      entryPoints.add(abs);
    }
  }

  /**
   * @param {string} fromFile
   * @param {string} spec
   * @returns {string | null}
   */
  const resolveSpec = (fromFile, spec) => {
    if (!spec.startsWith(".")) return null;
    const base = path.resolve(path.dirname(fromFile), spec);
    for (const candidate of [
      base,
      `${base}.ts`,
      `${base}.svelte`,
      path.join(base, "index.ts"),
    ]) {
      const resolved = byResolved.get(candidate);
      if (resolved) return path.resolve(resolved);
    }
    return null;
  };

  /** @type {Map<string, Set<string>>} */
  const directImporters = new Map(files.map((file) => [path.resolve(file), new Set()]));
  /** @type {Map<string, Map<string, Set<string>>>} */
  const symbolImporters = new Map(files.map((file) => [path.resolve(file), new Map()]));
  /** @type {Map<string, Array<{ reexporterAbs: string, origName: string, exportedAs: string }>>} */
  const reexportsOf = new Map(files.map((file) => [path.resolve(file), []]));

  /**
   * @param {string} target
   * @param {string} sym
   * @param {string} importer
   */
  const addSymbolImporter = (target, sym, importer) => {
    let bySym = symbolImporters.get(target);
    if (!bySym) {
      bySym = new Map();
      symbolImporters.set(target, bySym);
    }
    let set = bySym.get(sym);
    if (!set) {
      set = new Set();
      bySym.set(sym, set);
    }
    set.add(importer);
  };

  const importStmtRe = /\bimport\s+(type\s+)?([^;]*?)\s+from\s+(['"])(\.[^'"\n]+)\3/g;
  const sideEffectRe = /\bimport\s+(['"])(\.[^'"\n]+)\1/g;
  const dynImportRe = /\bimport\s*\(\s*(['"])(\.[^'"\n]+)\1\s*\)(\s*\.\s*([A-Za-z_$][\w$]*))?/g;
  const reexportRe =
    /\bexport\s+(type\s+)?(\*(?:\s+as\s+([A-Za-z_$][\w$]*))?|\{[^;]*?\})\s+from\s+(['"])(\.[^'"\n]+)\4/g;

  for (const file of files) {
    const abs = path.resolve(file);
    const content = readFileSync(file, "utf8");
    const codeNoComments = content.replace(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g, "");

    for (const match of codeNoComments.matchAll(importStmtRe)) {
      const isTypeOnly = Boolean(match[1]);
      const clause = match[2].trim();
      if (isTypeOnly || /\bimport\b/.test(clause)) continue;
      const target = resolveSpec(file, match[4]);
      if (!target || target === abs) continue;

      let hasRuntimeBinding = false;
      if (/\*\s+as\s+([A-Za-z_$][\w$]*)/.test(clause)) {
        addSymbolImporter(target, "*", abs);
        hasRuntimeBinding = true;
      }
      const braceMatch = /\{([\s\S]*?)\}/.exec(clause);
      if (braceMatch) {
        for (const part of braceMatch[1].split(",")) {
          const trimmed = part.trim();
          if (!trimmed || /^type\s+/.test(trimmed)) continue;
          const orig = trimmed.split(/\s+as\s+/)[0].trim();
          if (orig) {
            addSymbolImporter(target, orig, abs);
            hasRuntimeBinding = true;
          }
        }
      }
      const defaultBinding = clause
        .replace(/\{[\s\S]*\}/, "")
        .replace(/\*\s+as\s+[A-Za-z_$][\w$]*/, "")
        .replace(/,/g, "")
        .trim();
      if (defaultBinding) {
        addSymbolImporter(target, "default", abs);
        hasRuntimeBinding = true;
      }
      if (hasRuntimeBinding) {
        directImporters.get(target)?.add(abs);
      }
    }

    for (const match of codeNoComments.matchAll(sideEffectRe)) {
      const target = resolveSpec(file, match[2]);
      if (target && target !== abs) {
        directImporters.get(target)?.add(abs);
      }
    }

    for (const match of codeNoComments.matchAll(dynImportRe)) {
      const prop = match[4];
      // `import("./mod").SomeType` is a TypeScript import type query, not a runtime import.
      if (prop && prop !== "then" && prop !== "catch" && prop !== "finally") continue;
      const target = resolveSpec(file, match[2]);
      if (target && target !== abs) {
        directImporters.get(target)?.add(abs);
        addSymbolImporter(target, "*", abs);
      }
    }

    for (const match of codeNoComments.matchAll(reexportRe)) {
      const isTypeOnly = Boolean(match[1]);
      if (isTypeOnly) continue;
      const clause = match[2].trim();
      const nsAlias = match[3];
      const target = resolveSpec(file, match[5]);
      if (!target || target === abs) continue;
      if (clause.startsWith("*")) {
        reexportsOf.get(target)?.push({
          reexporterAbs: abs,
          origName: "*",
          exportedAs: nsAlias || "*",
        });
      } else {
        const inner = clause.slice(1, -1);
        for (const part of inner.split(",")) {
          const trimmed = part.trim();
          if (!trimmed || /^type\s+/.test(trimmed)) continue;
          const [orig, alias] = trimmed.split(/\s+as\s+/).map((s) => s.trim());
          if (orig) {
            reexportsOf.get(target)?.push({
              reexporterAbs: abs,
              origName: orig,
              exportedAs: alias || orig,
            });
          }
        }
      }
    }
  }

  /**
   * @param {string} targetAbs
   * @param {Set<string>} [visited]
   * @returns {boolean}
   */
  const hasModuleImporter = (targetAbs, visited = new Set()) => {
    if (entryPoints.has(targetAbs)) return true;
    if (visited.has(targetAbs)) return false;
    visited.add(targetAbs);
    if ((directImporters.get(targetAbs)?.size ?? 0) > 0) return true;
    for (const re of reexportsOf.get(targetAbs) ?? []) {
      if (hasModuleImporter(re.reexporterAbs, visited)) return true;
    }
    return false;
  };

  /**
   * @param {string} targetAbs
   * @param {string} symName
   * @param {Set<string>} [visited]
   * @returns {boolean}
   */
  const hasSymbolCaller = (targetAbs, symName, visited = new Set()) => {
    const key = `${targetAbs}::${symName}`;
    if (visited.has(key)) return false;
    visited.add(key);
    const bySym = symbolImporters.get(targetAbs);
    if (bySym) {
      if ((bySym.get(symName)?.size ?? 0) > 0) return true;
      if ((bySym.get("*")?.size ?? 0) > 0) return true;
    }
    for (const re of reexportsOf.get(targetAbs) ?? []) {
      if (re.origName === "*") {
        const nextSym = re.exportedAs === "*" ? symName : re.exportedAs;
        if (hasSymbolCaller(re.reexporterAbs, nextSym, visited)) return true;
      } else if (re.origName === symName) {
        if (hasSymbolCaller(re.reexporterAbs, re.exportedAs, visited)) return true;
      }
    }
    return false;
  };

  /** @type {Map<string, { cleanLines: string[], wrappers: ReturnType<typeof parseTopLevelExportedWrappers> }>} */
  const parsedTsCache = new Map();
  /** @type {Set<string>} */
  const reachableCommands = new Set();
  /** @type {Array<{ command: string, file: string, line: number, reason: string }>} */
  const unreachable = [];
  /** @type {Array<{ command: string, file: string, line: number, reason: string, justification: string }>} */
  const allowedUnreachable = [];

  for (const command of [...invoked.keys()].sort()) {
    const sites = invoked.get(command) ?? [];
    let anyReachable = false;
    /** @type {{ file: string, line: number, reason: string } | null} */
    let firstUnreachable = null;

    for (const site of sites) {
      const abs = path.resolve(REPO_ROOT, site.file);
      const isEntry = entryPoints.has(abs);
      if (!hasModuleImporter(abs)) {
        if (!firstUnreachable) {
          firstUnreachable = {
            file: site.file,
            line: site.line,
            reason: "module has 0 production importers",
          };
        }
        continue;
      }

      if (abs.endsWith(".ts") && !isEntry) {
        let parsed = parsedTsCache.get(abs);
        if (!parsed) {
          const content = readFileSync(abs, "utf8");
          parsed = {
            cleanLines: stripCommentsAndStrings(content).split("\n"),
            wrappers: parseTopLevelExportedWrappers(content),
          };
          parsedTsCache.set(abs, parsed);
        }
        const wrapper = parsed.wrappers.find(
          (w) => site.line >= w.startLine && site.line <= w.endLine,
        );
        if (wrapper) {
          const calledExternally =
            hasSymbolCaller(abs, wrapper.name) ||
            (wrapper.isDefault && hasSymbolCaller(abs, "default"));
          if (calledExternally) {
            anyReachable = true;
            break;
          }
          // Same-file reference outside the wrapper's own declaration (e.g. store factory defaults).
          const outside = [
            ...parsed.cleanLines.slice(0, wrapper.startLine - 1),
            ...parsed.cleanLines.slice(wrapper.endLine),
          ].join("\n");
          const selfRefRe = new RegExp(`\\b${escapeRegex(wrapper.name)}\\b`);
          if (wrapper.name !== "default" && selfRefRe.test(outside)) {
            anyReachable = true;
            break;
          }
          if (!firstUnreachable) {
            firstUnreachable = {
              file: site.file,
              line: site.line,
              reason: `exported wrapper "${wrapper.name}" has 0 production callers`,
            };
          }
          continue;
        }
      }

      anyReachable = true;
      break;
    }

    if (anyReachable) {
      reachableCommands.add(command);
    } else if (firstUnreachable) {
      const justification = Object.hasOwn(allowlist, command) ? allowlist[command] : "";
      if (typeof justification === "string" && justification.trim().length > 0) {
        allowedUnreachable.push({
          command,
          ...firstUnreachable,
          justification: justification.trim(),
        });
      } else {
        unreachable.push({
          command,
          ...firstUnreachable,
        });
      }
    }
  }

  /** @type {Array<{ command: string, reason: string }>} */
  const staleUnreachableAllowlist = [];
  for (const command of Object.keys(allowlist).sort()) {
    const justification = allowlist[command];
    if (typeof justification !== "string" || justification.trim().length === 0) {
      staleUnreachableAllowlist.push({
        command,
        reason: "has an empty justification in UNREACHABLE_WRAPPER_ALLOWLIST",
      });
    } else if (!invoked.has(command)) {
      staleUnreachableAllowlist.push({
        command,
        reason: "is listed in UNREACHABLE_WRAPPER_ALLOWLIST but is no longer invoked",
      });
    } else if (reachableCommands.has(command)) {
      staleUnreachableAllowlist.push({
        command,
        reason: "is listed in UNREACHABLE_WRAPPER_ALLOWLIST but is now reachable in production",
      });
    }
  }

  return {
    unreachable,
    allowedUnreachable,
    staleUnreachableAllowlist,
  };
}

/**
 * Resolve which production modules calling `hostRequest()` have at least one
 * non-self production importer, so unwired sub-command wrappers are surfaced
 * explicitly rather than hidden behind `cmd_workbench_request`'s single call.
 *
 * @param {string[]} files
 * @param {Map<string, Array<{ file: string, line: number }>>} invoked
 * @returns {{
 *   unwiredConsumerMethods: Array<{ method: string, file: string }>,
 *   unwiredConsumerModules: string[],
 * }}
 */
export function scanHostRequestConsumerReachability(files, invoked) {
  const byResolved = new Map(files.map((file) => [path.resolve(file), file]));
  /** @type {Set<string>} */
  const importedModules = new Set();
  const importRe = /(?:from|import)\s+(['"])(\.[^'"\n]+)\1/g;

  for (const importer of files) {
    const content = readFileSync(importer, "utf8");
    const dir = path.dirname(importer);
    for (const match of content.matchAll(importRe)) {
      const spec = match[2];
      const base = path.resolve(dir, spec);
      for (const candidate of [
        base,
        `${base}.ts`,
        `${base}.svelte`,
        path.join(base, "index.ts"),
      ]) {
        const resolved = byResolved.get(candidate);
        if (resolved && path.resolve(resolved) !== path.resolve(importer)) {
          importedModules.add(repoRelative(resolved));
        }
      }
    }
  }

  /** @type {Array<{ method: string, file: string }>} */
  const unwiredConsumerMethods = [];
  /** @type {Set<string>} */
  const unwiredModules = new Set();
  for (const method of [...invoked.keys()].sort()) {
    const sites = invoked.get(method) ?? [];
    const hasWiredSite = sites.some((site) => importedModules.has(site.file));
    if (!hasWiredSite && sites.length > 0) {
      unwiredConsumerMethods.push({ method, file: sites[0].file });
      for (const site of sites) unwiredModules.add(site.file);
    }
  }
  return {
    unwiredConsumerMethods,
    unwiredConsumerModules: [...unwiredModules].sort(),
  };
}

/**
 * Verify that each declared `HostWorkbenchMethod` has a Rust dispatch arm in
 * `workbench.rs` or vendored `dc-store/src/workbench/mod.rs` (when present).
 *
 * @param {string} libPath
 * @param {Set<string>} declaredMethods
 * @returns {string[] | null} null if workbench.rs is absent beside libPath
 */
export function unimplementedHostWorkbenchMethods(libPath, declaredMethods) {
  const crateSrc = path.dirname(libPath);
  const workbenchRs = path.join(crateSrc, "workbench.rs");
  if (!existsSync(workbenchRs)) return null;
  const sources = [readFileSync(workbenchRs, "utf8")];
  const dcStoreWorkbench = path.resolve(
    crateSrc,
    "..",
    "vendored",
    "dc-store",
    "src",
    "workbench",
    "mod.rs",
  );
  if (existsSync(dcStoreWorkbench)) {
    sources.push(readFileSync(dcStoreWorkbench, "utf8"));
  }
  const combined = sources.join("\n");
  return [...declaredMethods]
    .filter((method) => !combined.includes(`"${method}"`))
    .sort();
}

/**
 * Compare both sides of the seam.
 *
 * @param {Map<string, { raw: string, line: number }>} registered
 * @param {Map<string, Array<{ file: string, line: number }>>} invoked
 * @returns {{ missing: string[], orphans: string[], allowedOrphans: string[], staleAllowlist: string[] }}
 */
export function compareContract(registered, invoked) {
  const missing = [...invoked.keys()].filter((name) => !registered.has(name)).sort();
  const orphans = [];
  const allowedOrphans = [];
  for (const name of registered.keys()) {
    if (invoked.has(name)) continue;
    if (Object.hasOwn(ORPHAN_ALLOWLIST, name)) allowedOrphans.push(name);
    else orphans.push(name);
  }
  const staleAllowlist = Object.keys(ORPHAN_ALLOWLIST)
    .filter((name) => !registered.has(name))
    .sort();
  return {
    missing: missing.sort(),
    orphans: orphans.sort(),
    allowedOrphans: allowedOrphans.sort(),
    staleAllowlist,
  };
}

/**
 * @param {{
 *   libPath: string,
 *   srcDirs: string[],
 *   capabilitiesPath?: string,
 *   unreachableAllowlist?: Readonly<Record<string, string>>,
 * }} input
 */
export function runContractCheck({
  libPath,
  srcDirs,
  capabilitiesPath = capabilitiesPathFor(libPath),
  unreachableAllowlist = UNREACHABLE_WRAPPER_ALLOWLIST,
}) {
  const libSource = readFileSync(libPath, "utf8");
  const { handlers: registered, errors } = parseRegisteredHandlers(libSource);
  // The Rust crate root is lib.rs's directory: scan it for annotated commands
  // that were never registered.
  const annotated = scanAnnotatedCommands([path.dirname(libPath)]);
  const unregistered = [...annotated.keys()].filter((name) => !registered.has(name)).sort();
  const files = collectFrontendFiles(srcDirs);
  const { invoked, manualReviews, siteCount } = scanInvokeCallSites(files);
  const { missing, orphans, allowedOrphans, staleAllowlist } = compareContract(
    registered,
    invoked,
  );
  const { unreachable, allowedUnreachable, staleUnreachableAllowlist } = scanInvokeReachability(
    files,
    invoked,
    srcDirs,
    unreachableAllowlist,
  );

  /** @type {string[]} */
  const violations = [];
  for (const error of errors) violations.push(`registry: ${error}`);
  for (const name of unregistered) {
    const site = annotated.get(name);
    violations.push(
      `unregistered: "${name}" is a #[tauri::command] (${site?.file}:${site?.line}) but is absent from generate_handler!, so nothing can call it`,
    );
  }
  for (const name of missing) {
    const sites = invoked.get(name) ?? [];
    violations.push(
      `missing: "${name}" is invoked at ${sites.map((s) => `${s.file}:${s.line}`).join(", ")} but never registered`,
    );
  }
  for (const name of orphans) {
    const site = registered.get(name);
    violations.push(
      `orphan: "${name}" is registered (${repoRelative(libPath)}:${site?.line}) but no frontend caller exists`,
    );
  }
  for (const name of staleAllowlist) {
    violations.push(`allowlist: "${name}" is listed in ORPHAN_ALLOWLIST but not registered`);
  }
  for (const item of unreachable) {
    violations.push(
      `unreachable: "${item.command}" is invoked at ${item.file}:${item.line} (${item.reason})`,
    );
  }
  for (const stale of staleUnreachableAllowlist) {
    violations.push(`unreachable-allowlist: "${stale.command}" ${stale.reason}`);
  }
  const ungranted = ungrantedCommands(capabilitiesPath, registered, invoked);
  for (const name of ungranted ?? []) {
    const sites = invoked.get(name) ?? [];
    violations.push(
      `ungranted: "${name}" is invoked at ${sites.map((s) => `${s.file}:${s.line}`).join(", ")} but ${repoRelative(capabilitiesPath)} has no "${allowPermissionFor(name)}", so Tauri refuses it`,
    );
  }
  // The real crate always has a capability file; not finding it there is a
  // check that could not run, not one that passed.
  if (ungranted === null && path.resolve(libPath) === DEFAULT_LIB_RS) {
    violations.push(`capabilities: ${repoRelative(capabilitiesPath)} is missing, so command grants could not be checked`);
  }
  for (const review of manualReviews) {
    violations.push(`manual-review needed: ${review.file}:${review.line} ${review.detail}`);
  }

  const hostRequestFile = files.find((file) =>
    file.replace(/\\/g, "/").endsWith("/lib/workbench/hostRequest.ts"),
  );
  /** @type {null | {
   *   source: string,
   *   declaredCount: number,
   *   invokedCount: number,
   *   siteCount: number,
   *   missing: string[],
   *   orphans: string[],
   *   unimplemented: string[] | null,
   *   manualReviews: Array<{ file: string, line: number, detail: string }>,
   *   unwiredConsumerMethods: Array<{ method: string, file: string }>,
   *   unwiredConsumerModules: string[],
   * }} */
  let hostWorkbench = null;
  if (hostRequestFile) {
    const declaredMethods = parseHostWorkbenchMethods(readFileSync(hostRequestFile, "utf8"));
    const hostRel = repoRelative(hostRequestFile);
    if (declaredMethods.size === 0) {
      violations.push(
        `workbench: no HostWorkbenchMethod literals found in ${hostRel}`,
      );
    }
    const consumerFiles = files.filter((file) => path.resolve(file) !== path.resolve(hostRequestFile));
    const hostCalls = scanHostRequestCallSites(consumerFiles);
    const missingMethods = [...hostCalls.invoked.keys()]
      .filter((method) => !declaredMethods.has(method))
      .sort();
    const orphanMethods = [...declaredMethods]
      .filter((method) => !hostCalls.invoked.has(method))
      .sort();
    const unimplemented = unimplementedHostWorkbenchMethods(libPath, declaredMethods);
    const { unwiredConsumerMethods, unwiredConsumerModules } =
      scanHostRequestConsumerReachability(consumerFiles, hostCalls.invoked);

    for (const method of missingMethods) {
      const sites = hostCalls.invoked.get(method) ?? [];
      violations.push(
        `workbench-missing: "${method}" is passed to hostRequest() at ${sites.map((s) => `${s.file}:${s.line}`).join(", ")} but absent from HostWorkbenchMethod`,
      );
    }
    for (const method of orphanMethods) {
      violations.push(
        `workbench-orphan: "${method}" is declared in HostWorkbenchMethod (${hostRel}) but no hostRequest() call exists`,
      );
    }
    for (const method of unimplemented ?? []) {
      violations.push(
        `workbench-unimplemented: "${method}" is declared in HostWorkbenchMethod (${hostRel}) but has no Rust dispatch arm in workbench.rs/dc-store`,
      );
    }
    for (const review of hostCalls.manualReviews) {
      violations.push(`workbench-manual-review: ${review.file}:${review.line} ${review.detail}`);
    }
    for (const { method, file } of unwiredConsumerMethods) {
      violations.push(
        `workbench-unwired: "${method}" is called via hostRequest() in ${file}, which has 0 production importers`,
      );
    }

    hostWorkbench = {
      source: hostRel,
      declaredCount: declaredMethods.size,
      invokedCount: hostCalls.invoked.size,
      siteCount: hostCalls.siteCount,
      missing: missingMethods,
      orphans: orphanMethods,
      unimplemented,
      manualReviews: hostCalls.manualReviews,
      unwiredConsumerMethods,
      unwiredConsumerModules,
    };
  }

  return {
    unregistered,
    annotatedCount: annotated.size,
    registeredCount: registered.size,
    invokedCount: invoked.size,
    siteCount,
    productionFiles: files.length,
    missing,
    orphans,
    allowedOrphans,
    staleAllowlist,
    unreachable,
    allowedUnreachable,
    staleUnreachableAllowlist,
    ungranted,
    manualReviews,
    hostWorkbench,
    violations,
    ok: violations.length === 0,
  };
}

/**
 * @param {ReturnType<typeof runContractCheck>} result
 * @param {string} libLabel
 */
export function formatReport(result, libLabel) {
  const rows = [
    { label: "registered handlers", value: String(result.registeredCount), note: libLabel },
    {
      label: "invoked commands",
      value: String(result.invokedCount),
      note: `${result.siteCount} call sites across ${result.productionFiles} production files`,
    },
    {
      label: "orphaned handlers",
      value: String(result.orphans.length),
      note: "registered, never invoked, NOT allowlisted",
    },
    { label: "missing commands", value: String(result.missing.length), note: "invoked, never registered" },
    {
      label: "allowed Rust-only",
      value: String(result.allowedOrphans.length),
      note: "see ORPHAN_ALLOWLIST justifications",
    },
    {
      label: "unreachable invoked",
      value: String((result.unreachable ?? []).length),
      note: "invoked behind dead module or unused exported wrapper",
    },
    {
      label: "allowed unreachable",
      value: String((result.allowedUnreachable ?? []).length),
      note: "see UNREACHABLE_WRAPPER_ALLOWLIST justifications",
    },
    {
      label: "annotated commands",
      value: String(result.annotatedCount ?? 0),
      note: "#[tauri::command] functions found in the Rust crate",
    },
    {
      label: "ungranted commands",
      value: result.ungranted === null || result.ungranted === undefined ? "not checked" : String(result.ungranted.length),
      note: result.ungranted === null || result.ungranted === undefined ? "no capability file to read" : "invoked, but no allow-* in capabilities/default.json",
    },
    {
      label: "manual-review sites",
      value: String(result.manualReviews.length),
      note: "dynamic call sites needing human eyes",
    },
  ];
  const hw = result.hostWorkbench;
  if (hw) {
    rows.push(
      {
        label: "workbench sub-commands",
        value: String(hw.declaredCount),
        note: `${hw.invokedCount}/${hw.declaredCount} declared HostWorkbenchMethod values invoked (${hw.siteCount} sites via cmd_workbench_request)`,
      },
      {
        label: "workbench UI-unwired",
        value: String(hw.unwiredConsumerMethods.length),
        note:
          hw.unwiredConsumerModules.length > 0
            ? `modules with 0 production importers: ${hw.unwiredConsumerModules.map((f) => path.basename(f)).join(", ")}`
            : "all hostRequest consumer modules have production callers",
      },
    );
  }
  const lines = [
    "IPC contract check (Rust registry <-> frontend invoke)",
    "",
    // Widths come from the labels themselves: adding a metric here needs no
    // space re-counting, and a long label cannot ragged-edge the column.
    ...alignRows(rows),
  ];
  /**
   * @param {string} title
   * @param {string[]} items
   */
  const detail = (title, items) => {
    if (items.length === 0) return;
    lines.push("", `  ${title}:`);
    for (const item of items) lines.push(`    - ${item}`);
  };
  detail("missing commands", result.missing);
  detail("orphaned handlers", result.orphans);
  detail(
    "unreachable invoked commands",
    (result.unreachable ?? []).map((u) => `${u.command} (${u.file}:${u.line} — ${u.reason})`),
  );
  detail("ungranted commands", result.ungranted ?? []);
  detail("manual-review sites", result.manualReviews.map((r) => `${r.file}:${r.line} ${r.detail}`));
  detail("annotated but never registered", result.unregistered ?? []);
  if (hw) {
    detail("missing workbench methods", hw.missing);
    detail("orphaned workbench methods", hw.orphans);
    detail("unimplemented workbench methods", hw.unimplemented ?? []);
    detail("workbench manual-review sites", hw.manualReviews.map((r) => `${r.file}:${r.line} ${r.detail}`));
    detail(
      "unwired workbench methods",
      hw.unwiredConsumerMethods.map((u) => `${u.method} (${u.file})`),
    );
  }
  // Anything else the check objected to. Without this a failing run printed
  // "FAIL: IPC contract violated." and nothing else — the reason was only ever
  // visible in --json, which is not what a person reads.
  detail(
    "other violations",
    (result.violations ?? []).filter(
      (v) =>
        !/^(missing|orphan|unreachable|unregistered|ungranted|workbench-missing|workbench-orphan|workbench-unimplemented|workbench-manual-review|workbench-unwired):/.test(
          v,
        ),
    ),
  );
  lines.push("", result.ok ? "OK: IPC contract holds." : "FAIL: IPC contract violated.");
  return lines.join("\n");
}

/**
 * @param {string[]} argv
 */
function parseArgs(argv) {
  const opts = /** @type {{libPath: string, srcDirs: string[], extraDirs: string[], json: boolean}} */ ({
    libPath: DEFAULT_LIB_RS,
    srcDirs: [DEFAULT_SRC_DIR],
    extraDirs: [],
    json: false,
  });
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    // Same contract as check-release-version.mjs: a value-taking flag without
    // one is a clean usage error, not a raw Node TypeError.
    /** @param {string} flag */
    const next = (flag) => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${flag} requires a value`);
      return value;
    };
    if (arg === "--json") opts.json = true;
    else if (arg === "--lib") opts.libPath = path.resolve(next(arg));
    else if (arg === "--src") opts.srcDirs = [path.resolve(next(arg))];
    else if (arg === "--extra-dir") opts.extraDirs.push(path.resolve(next(arg)));
    else throw new Error(`unknown argument: ${arg}`);
  }
  return { ...opts, srcDirs: [...opts.srcDirs, ...opts.extraDirs] };
}

/**
 * @param {string[]} [argv]
 */

/** Backlog A2: asking for help is not an error, so this exits 0. */
export function usage() {
  return formatUsage({
    name: "check-ipc-contract",
    summary: "Verify every Rust `cmd_*` handler matches a frontend invoke() call, with no orphans on either side.",
    flags: [
      { flag: "--lib <path>".replace(/^"|"$/g, ""), description: "path to lib.rs holding the command registry" },
      { flag: "--src <dir>".replace(/^"|"$/g, ""), description: "frontend source directory to scan for invoke() calls" },
      { flag: "--extra-dir <dir>".replace(/^"|"$/g, ""), description: "additional directory to scan (repeatable)" },
      { flag: "--help, -h".replace(/^"|"$/g, ""), description: "print this message and exit 0" }
    ],
    exits: "0 the contract holds · 1 drift was found · 2 the check could not run",
  });
}

export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  /** @type {{libPath: string, srcDirs: string[], json: boolean}} */
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`check-ipc-contract: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  /** @type {ReturnType<typeof runContractCheck>} */
  let result;
  try {
    result = runContractCheck(opts);
  } catch (err) {
    console.error(`check-ipc-contract: internal error: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  // A1: --json emits the result object the checker already built and
  // suppresses the text report. Exit codes are identical in both modes.
  if (opts.json) console.log(JSON.stringify(result, null, 2));
  else console.log(formatReport(result, repoRelative(opts.libPath)));
  if (!result.ok) {
    return 1;
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
