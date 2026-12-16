#!/usr/bin/env node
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
 * Multiplexed `hostRequest()` consumer modules intentionally kept unwired in
 * the UI today. Any NEW unwired `hostRequest()` consumer module fails the
 * check, and any entry that gains a production importer fails as stale.
 */
export const HOST_WORKBENCH_UNWIRED_ALLOWLIST = Object.freeze({
  "src/lib/workbench/githubSync.ts":
    "Typed hostRequest client for github_sync.* and outbox.* pending UI surface wiring; listed so no new unwired hostRequest module can land silently.",
  "src/lib/workbench/workQueue.ts":
    "Typed hostRequest client for queue.* pending UI surface wiring; listed so no new unwired hostRequest module can land silently.",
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

/**
 * Build a static relative-import graph across production frontend files.
 * Tracks `import ... from`, `export ... from`, and dynamic `import("./...")`.
 *
 * @param {string[]} files
 * @returns {{
 *   contents: Map<string, string>,
 *   importersOf: Map<string, Set<string>>,
 *   starReexportersOf: Map<string, Set<string>>,
 * }}
 */
function buildProductionImportGraph(files) {
  const byResolved = new Map(files.map((file) => [path.resolve(file), file]));
  /** @type {Map<string, string>} */
  const contents = new Map();
  /** @type {Map<string, Set<string>>} */
  const importersOf = new Map();
  /** @type {Map<string, Set<string>>} */
  const starReexportersOf = new Map();

  const staticImportRe = /(?:from|import)\s+(['"])(\.[^'"\n]+)\1/g;
  const dynamicImportRe = /\bimport\s*\(\s*(['"])(\.[^'"\n]+)\1\s*\)/g;
  const starReexportRe = /\bexport\s+\*\s+(?:as\s+[A-Za-z_$][\w$]*\s+)?from\s+(['"])(\.[^'"\n]+)\1/g;

  /**
   * @param {string} importer
   * @param {string} spec
   * @returns {string | null}
   */
  const resolveRelative = (importer, spec) => {
    const base = path.resolve(path.dirname(importer), spec);
    for (const candidate of [
      base,
      `${base}.ts`,
      `${base}.svelte`,
      path.join(base, "index.ts"),
    ]) {
      const resolved = byResolved.get(candidate);
      if (resolved && path.resolve(resolved) !== path.resolve(importer)) {
        return repoRelative(resolved);
      }
    }
    return null;
  };

  for (const importer of files) {
    const relImporter = repoRelative(importer);
    const content = readFileSync(importer, "utf8");
    contents.set(relImporter, content);

    for (const re of [staticImportRe, dynamicImportRe]) {
      for (const match of content.matchAll(re)) {
        const targetRel = resolveRelative(importer, match[2]);
        if (!targetRel) continue;
        let set = importersOf.get(targetRel);
        if (!set) {
          set = new Set();
          importersOf.set(targetRel, set);
        }
        set.add(relImporter);
      }
    }

    for (const match of content.matchAll(starReexportRe)) {
      const targetRel = resolveRelative(importer, match[1]);
      if (!targetRel) continue;
      let set = starReexportersOf.get(targetRel);
      if (!set) {
        set = new Set();
        starReexportersOf.set(targetRel, set);
      }
      set.add(relImporter);
    }
  }

  return { contents, importersOf, starReexportersOf };
}

/**
 * Find the enclosing top-level exported wrapper name for an `invoke()` site in
 * a `.ts` module, or `null` when the call is not inside an exported function or
 * arrow-function/const wrapper.
 *
 * @param {string[]} lines
 * @param {number} lineNo 1-indexed line number of the invoke call
 * @returns {string | null}
 */
function enclosingExportedWrapperName(lines, lineNo) {
  for (let i = lineNo - 1; i >= 0; i -= 1) {
    const line = lines[i];
    const fnMatch = /^export\s+(?:async\s+)?function\s+([A-Za-z_$][\w$]*)\b/.exec(line);
    if (fnMatch) return fnMatch[1];
    const constMatch = /^export\s+(?:const|let|var)\s+([A-Za-z_$][\w$]*)\b/.exec(line);
    if (constMatch) return constMatch[1];
    // Hit a top-level closing brace or a non-exported top-level declaration:
    // the invoke site does not belong to an earlier exported wrapper.
    if (/^\}/.test(line) && i < lineNo - 1) return null;
    if (/^(?:async\s+)?function\s+/.test(line)) return null;
    if (/^(?:const|let|var)\s+/.test(line)) return null;
  }
  return null;
}

/**
 * Verify that every registered command invoked by production `.ts` wrappers has
 * at least one statically reachable production caller.
 *
 * A call site is reachable if:
 *   - it lives in a `.svelte` component that is imported (or is a root/single
 *     entry component) or in a top-level non-exported script call (e.g. `main.ts`
 *     or single-file test fixtures), OR
 *   - it lives inside an exported wrapper `NAME` in module `M` where `M` has a
 *     non-self production importer AND either `NAME` is referenced elsewhere in
 *     `M` (e.g. default dependency/store wiring) or referenced by a production
 *     importer of `M` (including `export * from` barrel re-exports).
 *
 * @param {string[]} files
 * @param {Map<string, Array<{ file: string, line: number }>>} invoked
 * @param {Map<string, { raw: string, line: number }>} registered
 * @returns {{
 *   unreachable: Array<{ command: string, file: string, line: number, wrapper: string | null, reason: string }>,
 * }}
 */
export function scanInvokeReachability(files, invoked, registered) {
  const { contents, importersOf, starReexportersOf } = buildProductionImportGraph(files);

  /**
   * Collect all production modules that directly import `targetRel` or import
   * it transitively through `export * from` barrels.
   *
   * @param {string} targetRel
   * @returns {Set<string>}
   */
  const transitiveImporters = (targetRel) => {
    /** @type {Set<string>} */
    const visited = new Set();
    /** @type {Set<string>} */
    const expandedBarrels = new Set([targetRel]);
    /** @type {string[]} */
    const queue = [targetRel];
    while (queue.length > 0) {
      const current = queue.shift();
      if (!current) continue;
      const direct = importersOf.get(current);
      if (direct) {
        for (const imp of direct) {
          visited.add(imp);
        }
      }
      const barrels = starReexportersOf.get(current);
      if (barrels) {
        for (const barrel of barrels) {
          visited.add(barrel);
          if (!expandedBarrels.has(barrel)) {
            expandedBarrels.add(barrel);
            queue.push(barrel);
          }
        }
      }
    }
    visited.delete(targetRel);
    return visited;
  };

  /** @type {Array<{ command: string, file: string, line: number, wrapper: string | null, reason: string }>} */
  const unreachable = [];

  for (const command of [...invoked.keys()].sort()) {
    if (!registered.has(command)) continue;
    if (Object.hasOwn(ORPHAN_ALLOWLIST, command)) continue;
    const sites = invoked.get(command) ?? [];
    if (sites.length === 0) continue;

    let hasReachableSite = false;
    /** @type {{ command: string, file: string, line: number, wrapper: string | null, reason: string } | null} */
    let firstFailure = null;

    for (const site of sites) {
      const content = contents.get(site.file);
      if (content === undefined) {
        hasReachableSite = true;
        break;
      }
      if (site.file.endsWith(".svelte")) {
        hasReachableSite = true;
        break;
      }
      const lines = content.split("\n");
      const wrapper = enclosingExportedWrapperName(lines, site.line);
      if (!wrapper) {
        // Non-exported helper or top-level statement (e.g. main.ts or fixture).
        hasReachableSite = true;
        break;
      }

      const importers = transitiveImporters(site.file);
      if (importers.size === 0) {
        firstFailure ??= {
          command,
          file: site.file,
          line: site.line,
          wrapper,
          reason: `exported wrapper "${wrapper}" is in a module with 0 production importers`,
        };
        continue;
      }

      const identRe = new RegExp(`\\b${escapeRegex(wrapper)}\\b`, "g");
      const sameFileMatches = [...content.matchAll(identRe)].length;
      if (sameFileMatches > 1) {
        // Referenced internally inside an imported production module (e.g. default
        // store fetcher or internal helper wired into another export).
        hasReachableSite = true;
        break;
      }

      let importedByCaller = false;
      for (const imp of importers) {
        const impContent = contents.get(imp);
        if (impContent && identRe.test(impContent)) {
          importedByCaller = true;
          break;
        }
        identRe.lastIndex = 0;
      }
      if (importedByCaller) {
        hasReachableSite = true;
        break;
      }

      firstFailure ??= {
        command,
        file: site.file,
        line: site.line,
        wrapper,
        reason: `exported wrapper "${wrapper}" has 0 production callers`,
      };
    }

    if (!hasReachableSite && firstFailure) {
      unreachable.push(firstFailure);
    }
  }

  return { unreachable };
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
  const { importersOf } = buildProductionImportGraph(files);

  /** @type {Array<{ method: string, file: string }>} */
  const unwiredConsumerMethods = [];
  /** @type {Set<string>} */
  const unwiredModules = new Set();
  for (const method of [...invoked.keys()].sort()) {
    const sites = invoked.get(method) ?? [];
    const hasWiredSite = sites.some((site) => (importersOf.get(site.file)?.size ?? 0) > 0);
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
 * }} input
 */
export function runContractCheck({ libPath, srcDirs, capabilitiesPath = capabilitiesPathFor(libPath) }) {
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
  const { unreachable } = scanInvokeReachability(files, invoked, registered);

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
  for (const item of unreachable) {
    violations.push(
      `unreachable: "${item.command}" at ${item.file}:${item.line} (${item.reason})`,
    );
  }
  for (const name of staleAllowlist) {
    violations.push(`allowlist: "${name}" is listed in ORPHAN_ALLOWLIST but not registered`);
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
    const consumerRelSet = new Set(consumerFiles.map((file) => repoRelative(file)));
    for (const mod of unwiredConsumerModules) {
      if (!Object.hasOwn(HOST_WORKBENCH_UNWIRED_ALLOWLIST, mod)) {
        const methods = unwiredConsumerMethods
          .filter((entry) => entry.file === mod)
          .map((entry) => entry.method)
          .join(", ");
        violations.push(
          `workbench-unwired: "${mod}" invokes hostRequest() (${methods}) but has 0 production importers`,
        );
      }
    }
    for (const allowedMod of Object.keys(HOST_WORKBENCH_UNWIRED_ALLOWLIST)) {
      if (consumerRelSet.has(allowedMod) && !unwiredConsumerModules.includes(allowedMod)) {
        violations.push(
          `workbench-allowlist: "${allowedMod}" is listed in HOST_WORKBENCH_UNWIRED_ALLOWLIST but now has production importers`,
        );
      }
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
    unreachable,
    allowedOrphans,
    staleAllowlist,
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
    {
      label: "unreachable commands",
      value: String((result.unreachable ?? []).length),
      note: "invoked only from exported wrappers with 0 production callers",
    },
    { label: "missing commands", value: String(result.missing.length), note: "invoked, never registered" },
    {
      label: "allowed Rust-only",
      value: String(result.allowedOrphans.length),
      note: "see ORPHAN_ALLOWLIST justifications",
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
    "unreachable commands",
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
      "unwired workbench consumer modules",
      hw.unwiredConsumerModules.filter((mod) => !Object.hasOwn(HOST_WORKBENCH_UNWIRED_ALLOWLIST, mod)),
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
