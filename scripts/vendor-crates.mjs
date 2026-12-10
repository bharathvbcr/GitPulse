#!/usr/bin/env node
/**
 * Vendor the sibling Rust crates GitPulse links, so it builds standalone.
 *
 * GitPulse depends on DevCouncil and MarkDev crates, and on the crates
 * they pull in. Reaching them by relative path — `../../../../../Manvi/…`
 * — meant a checkout of GitPulse alone did not build: it needed two unrelated
 * repositories present, at the right depth, on every machine and every CI
 * runner. This copies them in.
 *
 * # What is copied, and what is not
 *
 * `Cargo.toml`, `src/` and `build.rs`. Not `tests/`, and not
 * `[dev-dependencies]`: GitPulse has never run these crates' tests — as path
 * dependencies outside its workspace, cargo does not build them — so keeping
 * them would vendor code nothing here compiles, along with dev-dependencies on
 * crates outside this closure that cargo would then have to resolve. The
 * omission is recorded per crate in the manifest rather than left for a reader
 * to infer from an absence.
 *
 * # Inheritance is resolved, not carried
 *
 * Both upstreams use workspace inheritance (`version.workspace = true`,
 * `serde.workspace = true`), and the two workspaces disagree: Manvi is edition
 * 2024 / resolver 3, DevCouncil's rust/ workspace is edition 2021 / resolver 3. One
 * workspace here could not supply both, so each vendored manifest gets the
 * concrete values its own upstream would have given it. Every rewrite is listed
 * in the manifest, and an inheritance form this script does not recognise is a
 * hard failure — never passed through to fail later as a confusing cargo error.
 *
 * # Drift
 *
 * `--check` verifies two different things and reports them separately:
 *
 *   * that no vendored file has been edited here, by comparing against the
 *     hashes recorded when it was vendored. This always runs.
 *   * that the vendored source still matches upstream. This needs the sibling
 *     repository, and when it is absent the crate is reported `unavailable` —
 *     never `matches`. A comparison that could not run must not read like one
 *     that ran and found nothing.
 *
 * Bare `--check` fails on upstream drift alone, and that is deliberate: it
 * answers "is this tree exactly what upstream would vendor now?", which is the
 * question after `bun run vendor` (`bun run vendor:check`). It is not a gate.
 * Upstream commits land independently of GitPulse, so a gate that failed on
 * drift would turn red with no change here and teach everyone to ignore it.
 * The gate is `--check --allow-drift` (`bun run check:vendor-edits`), run by
 * CI and `ci:local` alike: a local edit fails it, drift is still printed.
 *
 * Exit codes: 0 vendored / no drift · 1 drift or a local edit · 2 the run
 * could not complete.
 */
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  closeSync,
  constants,
  cpSync,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

/** How long one `git` call may take. These calls are `rev-parse` and `status`
 *  on a local checkout: milliseconds, unless git is stuck on a lock, a network
 *  home or a hung fsmonitor, and then nothing else in this process can stop it. */
const GIT_TIMEOUT_MS = 30_000;

/** The most `GITPULSE_VENDOR_GIT_TIMEOUT_MS` may ask for: ten minutes. A larger
 *  value is a typo, and would remove the bound it exists to set. */
const GIT_TIMEOUT_CAP_MS = 600_000;

/** A failure of the `git` bound itself, not of git: a call that ran past it, or
 *  a setting that cannot be read as one. The callers below treat an ordinary
 *  git failure as "this is not a git checkout"; neither of these is that, so
 *  they are rethrown. */
class GitBoundError extends Error {}

/**
 * The bound for one `git` call: `GITPULSE_VENDOR_GIT_TIMEOUT_MS` when set, which
 * must be a plain decimal integer of 1 to {@link GIT_TIMEOUT_CAP_MS}
 * milliseconds, else {@link GIT_TIMEOUT_MS}. Anything else throws rather than
 * falling back, so a typo is not mistaken for a working setting.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {number}
 */
export function gitTimeoutMs(env = process.env) {
  const raw = env.GITPULSE_VENDOR_GIT_TIMEOUT_MS;
  if (raw === undefined) return GIT_TIMEOUT_MS;
  if (!/^[0-9]{1,7}$/.test(raw) || Number(raw) < 1 || Number(raw) > GIT_TIMEOUT_CAP_MS) {
    throw new GitBoundError(
      `GITPULSE_VENDOR_GIT_TIMEOUT_MS=${JSON.stringify(raw)} is not a whole number of milliseconds from 1 to ${GIT_TIMEOUT_CAP_MS}`,
    );
  }
  return Number(raw);
}

/**
 * What a script that finds its sibling checkouts through {@link findSibling}
 * says, and exits with, when `GITPULSE_VENDOR_GIT_TIMEOUT_MS` is not a usable
 * bound: the one `FAIL:` line this file's own `main` prints for it, and exit
 * code 2, or `null` when the setting is fine. `findSibling` only reads the
 * setting when it falls back to `git`, so it is asked first, or a typo goes
 * unnoticed whenever the siblings are found by walking up. Scripts use
 * {@link failOnGitBound}, which also covers a `git` that hangs.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {number | null} the exit code, after printing, or `null`
 */
function refuseBadGitBound(env = process.env) {
  try {
    gitTimeoutMs(env);
    return null;
  } catch (error) {
    return refuseGitBound(error);
  }
}

/**
 * The one `FAIL:` line and exit code 2 for a {@link GitBoundError}, whether the
 * setting was bad or a `git` call ran past a good one; any other error is not
 * this file's to report and is rethrown.
 *
 * @param {unknown} error
 * @returns {number}
 */
function refuseGitBound(error) {
  if (!(error instanceof GitBoundError)) throw error;
  console.error(`FAIL: ${error.message}`);
  return 2;
}

/**
 * Runs a script's work with the `git` bound reported the way this file's own
 * `main` reports it: a setting that is not a usable bound, and a `git` call in
 * {@link findSibling} that ran past a good one, are each one `FAIL:` line naming
 * the setting or the command, and exit 2, never a stack trace. Awaits an async
 * `run`, so a rejection is mapped the same way.
 *
 * @template {number | Promise<number>} T
 * @param {() => T} run
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {T | number} the exit code, or a promise of it when `run` is async
 */
export function failOnGitBound(run, env = process.env) {
  const refused = refuseBadGitBound(env);
  if (refused !== null) return refused;
  try {
    const out = run();
    return out instanceof Promise ? /** @type {T} */ (out.catch(refuseGitBound)) : out;
  } catch (error) {
    return refuseGitBound(error);
  }
}

/**
 * Runs `git` with a bound, and reports a timeout as an error that names the
 * command. Any other failure is the caller's to interpret.
 *
 * @param {string[]} args
 * @returns {string}
 */
function runGit(args) {
  const timeout = gitTimeoutMs();
  try {
    return execFileSync("git", args, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout,
    });
  } catch (error) {
    if (/** @type {{ code?: string }} */ (error).code === "ETIMEDOUT") {
      throw new GitBoundError(`\`git ${args.join(" ")}\` did not finish within ${timeout} ms`);
    }
    throw error;
  }
}

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");

/** Where the copies live. Deliberately not `vendor/`, which by convention
 *  means `cargo vendor` source replacement — a different mechanism entirely. */
export const VENDOR_DIR = path.join(REPO, "src-tauri", "vendored");
export const MANIFEST = path.join(VENDOR_DIR, "VENDOR.json");

/** Where the shared cross-product contracts live: verdict, ledger event and
 *  task/lease store. Vendored by the same refresh as the crates, from
 *  DevCouncil `backend/contracts/`, so one command and one check cover every
 *  byte GitPulse takes from DevCouncil. Before this, the copy was checked only
 *  against its own CHECKSUMS — which a stale copy satisfies — and it was. */
export const CONTRACTS_DIR = path.join(REPO, "contracts");

/** Written beside VENDOR.json on every vendor run; see the comment it carries. */
export const VENDORED_RUSTFMT = `# Generated by scripts/vendor-crates.mjs. These crates are formatted upstream,
# where they are edited; reformatting them here would make them differ from the
# hashes in VENDOR.json. GitPulse's own fmt gate covers GitPulse's own code.
disable_all_formatting = true
`;

/**
 * The upstream workspaces, and where to find them.
 *
 * Overridable by environment variable so a machine that keeps its checkouts
 * somewhere else can still re-vendor, and so this is testable without them.
 */
export function sources(env = process.env, from = REPO) {
  return [
    {
      // dc-* crates live in DevCouncil rust/ (flattened workspace). Manvi's crates/
      // directory only keeps symlinks for local builds — do not vendor from there.
      id: "devcouncil",
      root: env.GITPULSE_DEVCOUNCIL_ROOT ?? findSibling("DevCouncil", from),
      workspace: "rust",
      crates: [
        // Bounded subprocess helper. Not vendored originally, because nothing
        // in the closure depended on it; `devmap-extract` and `dc-regress`
        // took it as a hard dependency upstream after that, so a re-vendor
        // without it fails to resolve rather than building a stale tree.
        "dc-proc",
        // Python fnmatch semantics and the secret-path table. `devmap-extract`
        // took it as a hard dependency upstream (it withholds secret paths from
        // the code graph), so a re-vendor without it fails to resolve.
        "dc-glob",
        // The Lean trusted-computing-base analysis. `devmap-extract` reads
        // `.lean` files through `dc_evidence::lean_tcb` upstream (20e58a70),
        // its one owner, so dcverify and the code graph agree. A re-vendor
        // without it fails to resolve.
        "dc-evidence",
        // The credential table the ledger redacts with — the same one
        // dc-verify's secret gate blocks on, so the two cannot disagree about
        // what a secret is. GitPulse vendored all of dc-verify for this until
        // upstream split it out: dc-verify links tree-sitter 0.25 for its stub
        // detection, markdev-highlight links 0.26, and cargo admits one package
        // per `links = "tree-sitter"`. dc-verify's own dependencies, dc-glob and
        // dc-evidence, left with it; both came back later, through
        // devmap-extract.
        "dc-redact",
        // Which commits could have caused a symptom: git blame joined to the
        // code graph. `dc-regress` is the analysis and knows nothing about
        // storage; `dc-regress-store` is the adapter that presents a persisted
        // devmap generation through its `CodeGraph` trait. Both are vendored
        // because the adapter is the part GitPulse would otherwise have had to
        // write itself, and a second adapter would have to agree — silently —
        // with the one `devmap suspects` uses about cone direction, walk budget
        // and how a symptom name resolves.
        "dc-regress",
        "dc-regress-store",
        "dc-store",
        "devmap-accuracy-smoke",
        // Transport-agnostic dual-era MCP protocol negotiation shared with
        // devmap-serve so both Rust servers agree on version lists, `_meta`
        // validation, `initialize` counter-offers, and `server/discover`.
        "mcp-negotiation",
        "devmap-analyze",
        "devmap-extract",
        "devmap-query",
        "devmap-resolve",
        "devmap-store",
        "devmap-wire-budget",
      ],
      crateDir: (/** @type {string} */ name) => path.posix.join("rust", name),
      contracts: path.posix.join("backend", "contracts"),
    },
    {
      // MarkDev's module crates: the parse model, the HTML renderer the
      // Markdown viewer embeds, the highlighter, and the vault. Not the
      // `markdev` umbrella at `core/`, which only adds the C ABI MarkDev.app
      // links and re-exports these. `core/` is their workspace root.
      id: "markdev",
      root: env.GITPULSE_MARKDEV_ROOT ?? findSibling("MarkDev", from),
      workspace: "core",
      crates: ["markdev-md", "markdev-highlight", "markdev-html", "markdev-vault"],
      crateDir: (/** @type {string} */ name) => path.posix.join("core", "crates", name),
    },
  ];
}

/**
 * Looks for a sibling checkout by walking up from this repository.
 *
 * Not a fixed number of `..` segments: this repository is often opened as a
 * git worktree under `.claude/worktrees/<name>`, which sits four levels deeper
 * than a plain checkout, and a hard-coded depth silently resolves to the wrong
 * directory in one of the two. Returns the first match, or a path that does
 * not exist so the caller reports the name of the environment variable.
 */
/**
 * @param {string} name
 * @param {string} from
 * @returns {string}
 */
export function findSibling(name, from = REPO) {
  let dir = from;
  for (let i = 0; i < 8; i++) {
    const candidate = path.join(dir, name);
    if (existsSync(candidate)) return candidate;
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }

  // A linked worktree's ancestors do not include the directory that contains
  // the canonical checkout. Its common Git directory does: for
  // `/Code/devtools/GitPulse/.git`, the sibling checkout is
  // `/Code/devtools/<name>`. This also works when the worktree lives under an
  // agent-owned `.codex/worktrees/` directory at an unrelated depth.
  try {
    const commonDir = runGit([
      "-C",
      from,
      "rev-parse",
      "--path-format=absolute",
      "--git-common-dir",
    ]).trim();
    const gitDir = path.resolve(from, commonDir);
    const canonical = path.dirname(gitDir);
    const candidate = path.join(path.dirname(canonical), name);
    if (existsSync(candidate)) return candidate;
  } catch (error) {
    // A hung git is a failure to report, not a layout to guess around.
    if (error instanceof GitBoundError) throw error;
    // The explicit environment variables remain the escape hatch for a
    // non-Git source tree or an unusual Git directory layout.
  }
  return path.join(path.dirname(from), name);
}

/** Files and directories taken from each crate. */
const COPIED = ["src", "build.rs", "assets"];

/** Cargo manifests are small text files. Bound reads before parsing so a
 * special file cannot block the vendor command and a damaged manifest cannot
 * consume memory without limit. The source trees are trusted local inputs;
 * descriptor checks narrow path races but are not a filesystem transaction. */
const MAX_MANIFEST_BYTES = 1024 * 1024;

/**
 * Read one Cargo manifest from a regular file, through the opened descriptor.
 *
 * @param {string} manifestPath
 * @returns {string}
 */
function readManifest(manifestPath) {
  const before = lstatSync(manifestPath);
  if (before.isSymbolicLink()) throw new Error(`refusing symbolic link manifest: ${manifestPath}`);
  if (!before.isFile()) throw new Error(`refusing non-regular manifest: ${manifestPath}`);
  if (before.size > MAX_MANIFEST_BYTES) {
    throw new Error(`manifest is too large (${before.size} bytes; maximum ${MAX_MANIFEST_BYTES}): ${manifestPath}`);
  }

  const fd = openSync(manifestPath, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile()) throw new Error(`refusing non-regular manifest: ${manifestPath}`);
    if (opened.size > MAX_MANIFEST_BYTES) {
      throw new Error(`manifest is too large (${opened.size} bytes; maximum ${MAX_MANIFEST_BYTES}): ${manifestPath}`);
    }

    const bytes = Buffer.alloc(opened.size + 1);
    let length = 0;
    while (length < bytes.length) {
      const count = readSync(fd, bytes, length, bytes.length - length, null);
      if (count === 0) break;
      length += count;
    }
    if (length !== opened.size) throw new Error(`manifest changed while it was read: ${manifestPath}`);
    return bytes.subarray(0, length).toString("utf8");
  } finally {
    closeSync(fd);
  }
}

// --- a very small TOML reader -------------------------------------------
//
// Only what a workspace root and a crate manifest need: section headers and
// single-line `key = value` pairs. A value that does not close on its own line
// is refused rather than truncated — this reads manifests that decide how the
// application is built, and half a value is worse than no value.

/**
 * @param {string} text
 * @returns {Map<string, Map<string, string>>} section → key → raw value text
 */
export function readToml(text) {
  /** @type {Map<string, Map<string, string>>} */
  const sections = new Map();
  let current = "";
  sections.set(current, new Map());

  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed === "" || trimmed.startsWith("#")) continue;

    const header = /^\[([^\]]+)\]$/.exec(trimmed);
    if (header) {
      current = header[1];
      if (!sections.has(current)) sections.set(current, new Map());
      continue;
    }

    const pair = /^([A-Za-z0-9_.\-"]+)\s*=\s*(.*)$/.exec(trimmed);
    if (!pair) continue;

    // A value may run over several lines — an array of workspace members, a
    // long feature list. Join until the brackets close rather than taking the
    // first line: half a value silently parses as something else entirely.
    let value = pair[2].trim();
    const startedAt = i;
    while (!isBalanced(value) && i + 1 < lines.length) {
      i += 1;
      value += ` ${lines[i].trim()}`;
    }
    if (!isBalanced(value)) {
      throw new Error(`unterminated value for ${current ? `${current}.` : ""}${pair[1]} at line ${startedAt + 1}`);
    }
    sections.get(current)?.set(pair[1], value);
  }
  return sections;
}

/**
 * Whether a value's brackets and quotes close on this line.
 *
 * @param {string} value
 */
function isBalanced(value) {
  let depth = 0;
  let inString = false;
  for (const ch of value) {
    if (ch === '"') inString = !inString;
    else if (!inString && (ch === "{" || ch === "[")) depth++;
    else if (!inString && (ch === "}" || ch === "]")) depth--;
  }
  return depth === 0 && !inString;
}

// --- inheritance resolution ---------------------------------------------

/** Keys `[package]` may inherit. */
const PACKAGE_KEYS = [
  "version", "edition", "license", "authors", "description", "repository",
  "homepage", "documentation", "readme", "keywords", "categories",
  "rust-version", "publish", "license-file", "exclude", "include",
];

/**
 * The first line of `text` that still inherits from a workspace, else `null`.
 *
 * A key inherits by *referencing* the workspace — `version.workspace = true`,
 * `serde = { workspace = true }`. Prose does not. String literals are blanked
 * before matching, because a value may legitimately contain the word:
 * `dc-proc` describes itself as "shared by every place this workspace shells
 * out", which is not an inheritance reference. Matching the raw line rejected
 * that crate outright, which is how it stayed unvendored while two crates in
 * the closure had already taken a hard dependency on it.
 *
 * This is the single owner of that rule. `resolveManifest` refuses to emit a
 * manifest it matches, and `scripts/vendor-contract.test.ts` asserts no
 * vendored manifest matches — the two had their own copies once, and the copy
 * in the test still rejected `dc-proc` after the one here was fixed.
 *
 * @param {string} text one manifest, or a single line of one
 * @returns {string | null} the offending line, trimmed
 */
export function workspaceReference(text) {
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (trimmed.startsWith("#")) continue;
    const withoutStrings = trimmed.replace(/"(?:[^"\\]|\\.)*"/g, '""');
    if (/\bworkspace\b/.test(withoutStrings)) return trimmed;
  }
  return null;
}

/**
 * Rewrites one crate manifest so it stands on its own.
 *
 * @param {string} text the upstream manifest
 * @param {Map<string, Map<string, string>>} workspace the upstream workspace root
 * @returns {{ text: string, rewrites: string[] }}
 */
export function resolveManifest(text, workspace) {
  const wsPackage = workspace.get("workspace.package") ?? new Map();
  const wsDeps = workspace.get("workspace.dependencies") ?? new Map();
  const lintSections = [...workspace.keys()].filter((k) => k.startsWith("workspace.lints"));

  /** @type {string[]} */
  const rewrites = [];
  const out = [];
  let section = "";
  let dropping = false;

  const lines = text.split("\n");
  for (const line of lines) {
    const trimmed = line.trim();
    const header = /^\[([^\]]+)\]$/.exec(trimmed);

    if (header) {
      section = header[1];
      // dev-dependencies are dropped with `tests/`; see the module comment.
      dropping = section === "dev-dependencies";
      if (dropping) {
        rewrites.push("dropped [dev-dependencies]");
        continue;
      }
      if (section === "lints") {
        // `[lints] workspace = true` becomes the upstream lint tables inlined.
        // A crate that forbids unsafe upstream must keep forbidding it here.
        if (lintSections.length === 0) {
          throw new Error("crate declares [lints] but its workspace defines none");
        }
        for (const key of lintSections) {
          out.push(`[lints.${key.slice("workspace.lints.".length)}]`);
          for (const [k, v] of workspace.get(key) ?? []) out.push(`${k} = ${v}`);
          out.push("");
        }
        rewrites.push("inlined [lints] from the workspace");
        continue;
      }
      out.push(line);
      continue;
    }

    if (dropping) continue;
    if (section === "lints") continue; // its body was replaced above

    const pair = /^([A-Za-z0-9_.\-"]+)\s*=\s*(.*)$/.exec(trimmed);
    if (!pair) {
      out.push(line);
      continue;
    }
    const [, key, rawValue] = pair;
    const value = rawValue.trim();

    // `version.workspace = true` and friends.
    const dotted = /^([A-Za-z0-9_\-]+)\.workspace$/.exec(key);
    if (dotted && value === "true") {
      const name = dotted[1];
      if (section === "package" && PACKAGE_KEYS.includes(name)) {
        const inherited = wsPackage.get(name);
        if (inherited === undefined) {
          throw new Error(`[package] inherits ${name}, which the workspace does not define`);
        }
        out.push(`${name} = ${inherited}`);
        rewrites.push(`package.${name} = ${inherited}`);
        continue;
      }
      if (isDependencySection(section)) {
        out.push(`${name} = ${dependencySpec(name, wsDeps, [])}`);
        rewrites.push(`${section}.${name} from the workspace`);
        continue;
      }
      throw new Error(`unhandled inheritance: ${section ? `[${section}] ` : ""}${key} = ${value}`);
    }

    // `dep = { workspace = true, optional = true }`.
    if (isDependencySection(section) && /\bworkspace\s*=\s*true\b/.test(value)) {
      const extras = inlineEntries(value).filter((e) => !/^workspace\s*=/.test(e));
      out.push(`${key} = ${dependencySpec(key, wsDeps, extras)}`);
      rewrites.push(`${section}.${key} from the workspace`);
      continue;
    }

    out.push(line);
  }

  const result = out.join("\n");
  // Nothing may reference the workspace afterwards. A survivor would surface
  // later as a cargo error about a manifest this script claimed it had fixed.
  const leftover = workspaceReference(result);
  if (leftover) throw new Error(`unresolved workspace reference: ${leftover}`);

  return { text: result, rewrites };
}

/** @param {string} section */
function isDependencySection(section) {
  return (
    section === "dependencies" ||
    section === "build-dependencies" ||
    section.endsWith(".dependencies") ||
    section.endsWith(".build-dependencies")
  );
}

/**
 * Entries of an inline table, split at top-level commas.
 *
 * @param {string} value
 * @returns {string[]}
 */
function inlineEntries(value) {
  const inner = value.replace(/^\{/, "").replace(/\}$/, "");
  const parts = [];
  let depth = 0;
  let inString = false;
  let start = 0;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch === '"') inString = !inString;
    else if (!inString && (ch === "[" || ch === "{")) depth++;
    else if (!inString && (ch === "]" || ch === "}")) depth--;
    else if (!inString && depth === 0 && ch === ",") {
      parts.push(inner.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(inner.slice(start).trim());
  return parts.filter((p) => p.length > 0);
}

/**
 * The concrete dependency spec for `name`, merged with any extras.
 *
 * @param {string} name
 * @param {Map<string, string>} wsDeps
 * @param {string[]} extras
 */
function dependencySpec(name, wsDeps, extras) {
  const inherited = wsDeps.get(name);
  if (inherited === undefined) {
    throw new Error(`dependency ${name} inherits from the workspace, which does not declare it`);
  }
  const base = inherited.startsWith("{") ? inlineEntries(inherited) : [`version = ${inherited}`];
  return `{ ${[...base, ...extras].join(", ")} }`;
}

// --- vendoring ------------------------------------------------------------

/** @param {Buffer} buffer */
function sha256(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
}

/**
 * Every file under `dir`, relative to it, sorted.
 *
 * @param {string} dir
 * @param {string} prefix
 * @returns {string[]}
 */
function walk(dir, prefix = "") {
  if (!existsSync(dir)) return [];
  if (lstatSync(dir).isSymbolicLink()) throw new Error(`refusing symbolic link: ${dir}`);
  const out = [];
  for (const entry of readdirSync(dir).sort()) {
    // DevCouncil / agent local state must never be part of a vendored crate.
    // It is gitignored (`logs/`, `.devcouncil/*`), so recording it in
    // VENDOR.json makes CI report the path as missing while a dirty local
    // tree looks clean.
    if (entry === ".devcouncil" || entry === ".git" || entry === "target") continue;
    const full = path.join(dir, entry);
    const rel = prefix ? `${prefix}/${entry}` : entry;
    const info = lstatSync(full);
    if (info.isSymbolicLink()) throw new Error(`refusing symbolic link: ${full}`);
    if (info.isDirectory()) out.push(...walk(full, rel));
    else if (info.isFile()) out.push(rel);
    else throw new Error(`refusing non-regular file: ${full}`);
  }
  return out;
}

/** @param {string} root */
function gitCommit(root) {
  try {
    return runGit(["-C", root, "rev-parse", "HEAD"]).trim();
  } catch (error) {
    if (error instanceof GitBoundError) throw error;
    return "";
  }
}

/**
 * Whether the crate's own subtree upstream has uncommitted changes.
 *
 * `commit` alone is a claim that the vendored bytes are recoverable by checking
 * that commit out, and vendoring from a dirty tree makes that false without
 * saying so. It is the normal case, not an exotic one: a crate is vendored
 * right after it is changed and before the change is committed, which is
 * exactly when the two disagree. A later `--check` then reports drift against
 * the recorded commit that nobody can explain, or an operator checks the commit
 * out and does not find the code.
 *
 * Scoped to the crate's directory rather than the whole repository, because a
 * dirty README upstream says nothing about whether *this* crate is reproducible
 * from that commit.
 *
 * @param {string} root
 * @param {string} relDir
 */
function gitSubtreeDirty(root, relDir) {
  try {
    const out = runGit(["-C", root, "status", "--porcelain", "--", relDir]);
    return out.trim() !== "";
  } catch (error) {
    if (error instanceof GitBoundError) throw error;
    // Not a git checkout, or git is unavailable. `commit` is already "" in that
    // case, so there is no commit claim to qualify.
    return false;
  }
}

/**
 * The contract files in `dir` with their hashes, or null when `dir` is absent.
 *
 * Every regular, non-hidden file at the top level, CHECKSUMS included: the
 * producer's own rule (DevCouncil backend/go_orchestrator/policy/
 * contract_checksums_test.go). Subdirectories such as `tools/` are machinery,
 * not contract, and are neither copied nor compared.
 *
 * @param {string} dir
 * @returns {Record<string, string> | null}
 */
export function contractFiles(dir) {
  if (!existsSync(dir)) return null;
  /** @type {Record<string, string>} */
  const out = {};
  for (const entry of readdirSync(dir).sort()) {
    if (entry.startsWith(".")) continue;
    const full = path.join(dir, entry);
    const info = lstatSync(full);
    if (info.isSymbolicLink()) throw new Error(`refusing symbolic link: ${full}`);
    if (info.isFile()) out[entry] = sha256(readFileSync(full));
  }
  return out;
}

/**
 * Contracts Manvi owns, copied here by hand from Manvi's `contracts/`.
 * DevCouncil's directory never carries them, so the vendor refresh must neither
 * delete them nor report them as local edits; `scripts/serve-ops-contract.test.ts`
 * holds this copy to Manvi's instead.
 */
export const MANVI_OWNED_CONTRACTS = new Set(["serve.ops.schema.json"]);

/**
 * The vendored contract files, without the ones Manvi owns.
 * @param {string} dir
 */
function vendoredContractFiles(dir) {
  const files = contractFiles(dir);
  if (files === null) return null;
  return Object.fromEntries(Object.entries(files).filter(([name]) => !MANVI_OWNED_CONTRACTS.has(name)));
}

/**
 * Record and copy DevCouncil's contracts into CONTRACTS_DIR.
 *
 * Runs after the crate tree is installed, and writes each file through a
 * temporary sibling and a rename. The manifest already carries the new hashes,
 * so a copy interrupted half-way is reported by `--check` as local edits —
 * loudly — never as a clean tree.
 *
 * @param {ReturnType<typeof sources>[number]} source
 */
function prepareContracts(source) {
  if (!source.contracts) return null;
  const from = path.join(source.root, source.contracts);
  const files = contractFiles(from);
  if (files === null) return null;
  if (Object.keys(files).length === 0) throw new Error(`${source.id}: ${from} holds no contract files`);
  return {
    origin: {
      repo: source.id,
      root_env: `GITPULSE_${source.id.toUpperCase()}_ROOT`,
      path: source.contracts,
      commit: gitCommit(source.root),
      ...(gitSubtreeDirty(source.root, source.contracts) ? { commit_is_not_the_source: true } : {}),
    },
    files,
  };
}

/**
 * @param {string} from
 * @param {{ files: Record<string, string> }} contracts
 */
function installContracts(from, contracts) {
  mkdirSync(CONTRACTS_DIR, { recursive: true });
  for (const name of Object.keys(contracts.files)) {
    const temp = path.join(CONTRACTS_DIR, `.${name}.vendoring`);
    cpSync(path.join(from, name), temp);
    renameSync(temp, path.join(CONTRACTS_DIR, name));
  }
  for (const name of Object.keys(vendoredContractFiles(CONTRACTS_DIR) ?? {})) {
    if (!(name in contracts.files)) rmSync(path.join(CONTRACTS_DIR, name));
  }
}

/**
 * Build the exact standalone snapshot used by both refresh and drift checks.
 * Comparing this output with the recorded manifest catches source deletions,
 * Cargo inheritance changes, and changes to standalone rewrites through one
 * canonical transform.
 *
 * @param {ReturnType<typeof sources>[number]} source
 * @param {string} name
 * @param {string} to
 * @param {Map<string, Map<string, string>>} workspace
 * @param {string} commit
 */
function prepareCrate(source, name, to, workspace, commit) {
  const from = path.join(source.root, source.crateDir(name));
  const upstream = readManifest(path.join(from, "Cargo.toml"));
  const { text, rewrites } = resolveManifest(upstream, workspace);
  mkdirSync(to, { recursive: true });

  for (const item of COPIED) {
    const src = path.join(from, item);
    const info = lstatSync(src, { throwIfNoEntry: false });
    if (!info) continue;
    if (info.isSymbolicLink()) throw new Error(`refusing symbolic link: ${src}`);
    const files = info.isDirectory() ? walk(src, item) : [item];
    if (!info.isDirectory() && !info.isFile()) throw new Error(`refusing non-regular file: ${src}`);
    for (const rel of files) {
      const input = path.join(from, rel);
      const output = path.join(to, rel);
      mkdirSync(path.dirname(output), { recursive: true });
      cpSync(input, output);
    }
  }

  writeFileSync(path.join(to, "Cargo.toml"), text);

  /** @type {Record<string, string>} */
  const files = {};
  for (const rel of walk(to)) files[rel] = sha256(readFileSync(path.join(to, rel)));
  return {
    name,
    origin: {
      repo: source.id,
      root_env: `GITPULSE_${source.id.toUpperCase()}_ROOT`,
      path: source.crateDir(name),
      commit,
      // Present and true only when it applies, so an entry without it reads as
      // "reproducible from `commit`" rather than as "nobody looked".
      ...(gitSubtreeDirty(source.root, source.crateDir(name))
        ? { commit_is_not_the_source: true }
        : {}),
    },
    omitted: ["tests/", "[dev-dependencies]"],
    rewrites,
    files,
  };
}

/**
 * Copy recorded, unrelated crates into a scoped refresh's staging tree.
 * @param {string} staging
 * @param {string} onlyCrate
 * @param {ReturnType<typeof sources>} configured
 */
function copyUnselectedSnapshot(staging, onlyCrate, configured) {
  if (!existsSync(MANIFEST)) throw new Error(`${MANIFEST} is missing; run a full vendor refresh first`);
  const manifest = JSON.parse(readFileSync(MANIFEST, "utf8"));
  if (!Array.isArray(manifest.crates)) throw new Error(`${MANIFEST} has no crates array`);
  const retired = retiredCrates(manifest, configured);
  for (const rel of walk(VENDOR_DIR)) {
    const crate = rel.split("/")[0];
    if (crate === onlyCrate || retired.has(crate)) continue;
    const output = path.join(staging, rel);
    mkdirSync(path.dirname(output), { recursive: true });
    cpSync(path.join(VENDOR_DIR, rel), output);
  }
  return manifest.crates.filter(
    (/** @type {{ name: string }} */ crate) => crate.name !== onlyCrate && !retired.has(crate.name),
  );
}

/**
 * Crates the manifest records from a configured source that no longer lists
 * them — MarkDev's single `markdev` crate, say, after it split into module
 * crates.
 *
 * A selective refresh copies every crate it was not asked about, so without
 * this a retired crate was carried forward indefinitely: only a full refresh
 * could drop it, and that also takes every unrelated upstream drift. Crates
 * from a source this script does not configure are left alone — whether they
 * are retired is not this script's to say.
 *
 * @param {{ crates: { name: string, origin?: { repo?: string } }[] }} manifest
 * @param {ReturnType<typeof sources>} configured
 * @returns {Set<string>}
 */
export function retiredCrates(manifest, configured) {
  const listed = new Map(configured.map((source) => [source.id, source.crates]));
  return new Set(
    manifest.crates
      .filter((crate) => {
        const crates = listed.get(crate.origin?.repo ?? "");
        return crates !== undefined && !crates.includes(crate.name);
      })
      .map((crate) => crate.name),
  );
}

/**
 * Prepare a complete snapshot before replacing the live vendor tree. A lock
 * rejects concurrent writers. If installation fails after moving the old
 * tree aside, it is restored before the error escapes.
 *
 * @param {NodeJS.ProcessEnv} env
 * @param {string | null} onlyCrate
 */
export function vendor(env = process.env, onlyCrate = null) {
  const configured = sources(env);
  if (onlyCrate !== null && !configured.some((source) => source.crates.includes(onlyCrate))) {
    throw new Error(`unknown crate ${JSON.stringify(onlyCrate)}`);
  }

  const parent = path.dirname(VENDOR_DIR);
  const lock = path.join(parent, ".vendor-lock");
  const backup = path.join(lock, "previous");
  mkdirSync(parent, { recursive: true });
  mkdirSync(lock);

  let staging = "";
  try {
    staging = mkdtempSync(path.join(parent, ".vendor-stage-"));
    const crates = onlyCrate === null ? [] : copyUnselectedSnapshot(staging, onlyCrate, configured);

    for (const source of configured) {
      if (onlyCrate !== null && !source.crates.includes(onlyCrate)) continue;
      if (!existsSync(source.root)) {
        throw new Error(`${source.id}: ${source.root} is not present; set GITPULSE_${source.id.toUpperCase()}_ROOT`);
      }
      const workspace = readToml(readManifest(path.join(source.root, source.workspace, "Cargo.toml")));
      const commit = gitCommit(source.root);
      for (const name of source.crates) {
        if (onlyCrate !== null && name !== onlyCrate) continue;
        crates.push(prepareCrate(source, name, path.join(staging, name), workspace, commit));
      }
    }

    crates.sort(
      (/** @type {{ name: string }} */ a, /** @type {{ name: string }} */ b) => a.name.localeCompare(b.name),
    );
    // A scoped refresh takes no contracts and keeps what was recorded.
    const contractSource = configured.find((source) => source.contracts);
    const contracts =
      onlyCrate === null
        ? contractSource
          ? prepareContracts(contractSource)
          : null
        : (JSON.parse(readFileSync(MANIFEST, "utf8")).contracts ?? null);
    const accuracySource = configured.find((source) => source.id === "devcouncil");
    const accuracy_provenance =
      onlyCrate === null
        ? accuracySource
          ? prepareAccuracyProvenance(accuracySource)
          : null
        : (JSON.parse(readFileSync(MANIFEST, "utf8")).accuracy_provenance ?? null);
    const manifest = {
      note: "Generated by scripts/vendor-crates.mjs. Do not edit these crates here; change them upstream and re-vendor.",
      crates,
      ...(contracts ? { contracts } : {}),
      ...(accuracy_provenance ? { accuracy_provenance } : {}),
    };
    writeFileSync(path.join(staging, "VENDOR.json"), `${JSON.stringify(manifest, null, 2)}\n`);
    // `cargo fmt --all` reaches these crates as path dependencies. They are
    // formatted upstream, where they are edited; a reformat here would break
    // the hashes above, so rustfmt is told to leave this tree alone.
    writeFileSync(path.join(staging, "rustfmt.toml"), VENDORED_RUSTFMT);

    if (existsSync(VENDOR_DIR)) renameSync(VENDOR_DIR, backup);
    try {
      renameSync(staging, VENDOR_DIR);
      staging = "";
    } catch (error) {
      if (existsSync(backup)) renameSync(backup, VENDOR_DIR);
      throw error;
    }
    rmSync(backup, { recursive: true, force: true });
    if (onlyCrate === null && contracts && contractSource?.contracts) {
      installContracts(path.join(contractSource.root, contractSource.contracts), contracts);
    }
    return manifest;
  } finally {
    if (staging) rmSync(staging, { recursive: true, force: true });
    // A retained backup means rollback itself failed. Keep both it and the
    // lock for explicit recovery rather than deleting the only old snapshot.
    if (!existsSync(backup)) rmSync(lock, { recursive: true, force: true });
  }
}

/**
 * Refresh only the contracts, leaving every vendored crate and its manifest
 * entry exactly as recorded — the scoped counterpart of `--crate`, because a
 * contract change upstream should not have to take every unrelated crate's
 * drift with it.
 *
 * @param {NodeJS.ProcessEnv} env
 */
export function vendorContracts(env = process.env) {
  const source = sources(env).find((s) => s.contracts);
  if (!source?.contracts) throw new Error("no configured source provides contracts");
  if (!existsSync(MANIFEST)) throw new Error(`${MANIFEST} is missing; run a full vendor refresh first`);
  const lock = path.join(path.dirname(VENDOR_DIR), ".vendor-lock");
  mkdirSync(lock);
  try {
    const contracts = prepareContracts(source);
    if (!contracts) {
      throw new Error(`${source.id}: ${path.join(source.root, source.contracts)} is not present; set GITPULSE_${source.id.toUpperCase()}_ROOT`);
    }
    const manifest = JSON.parse(readFileSync(MANIFEST, "utf8"));
    manifest.contracts = contracts;
    const temp = `${MANIFEST}.vendoring`;
    writeFileSync(temp, `${JSON.stringify(manifest, null, 2)}\n`);
    renameSync(temp, MANIFEST);
    installContracts(path.join(source.root, source.contracts), contracts);
    return manifest;
  } finally {
    rmSync(lock, { recursive: true, force: true });
  }
}

/**
 * @typedef {{ name: string, edited: string[], upstream: "matches" | "drifted" | "unavailable",
 *             drifted: string[], reason: string }} CrateCheck
 */

/**
 * Verifies the vendored tree, without writing anything.
 *
 * @returns {{ ok: boolean, comparable: boolean, crates: CrateCheck[] }}
 */
export function check(env = process.env) {
  if (!existsSync(MANIFEST)) throw new Error(`${MANIFEST} is missing; run without --check to vendor`);
  const manifest = JSON.parse(readFileSync(MANIFEST, "utf8"));
  const bySource = new Map(sources(env).map((s) => [s.id, s]));

  // Framework ports have pinned upstream provenance and reviewed local patches.
  // Their refresh policy differs from sibling snapshots, but file integrity is
  // the same contract and must remain part of the canonical vendor check.
  const frameworkDir = path.join(REPO, "src-tauri", "framework");
  const appManifest = path.join(REPO, "src-tauri", "Cargo.toml");
  const requiresFramework = existsSync(appManifest) && /\bpath\s*=\s*["']framework\//.test(readManifest(appManifest));
  const snapshots = [{ dir: VENDOR_DIR, manifest }];
  if (existsSync(frameworkDir) || requiresFramework) {
    snapshots.push({ dir: frameworkDir, manifest: JSON.parse(readManifest(path.join(frameworkDir, "PATCHES.json"))) });
  }

  /** @type {CrateCheck[]} */
  const crates = [];
  for (const snapshot of snapshots) {
    for (const crate of snapshot.manifest.crates) {
      const dir = path.join(snapshot.dir, crate.name);
      /** @type {string[]} */
      const edited = [];

      const present = new Set(walk(dir));
      for (const [rel, hash] of Object.entries(crate.files)) {
        if (!present.has(rel)) edited.push(`${rel} (missing)`);
        else if (sha256(readFileSync(path.join(dir, rel))) !== hash) edited.push(rel);
        present.delete(rel);
      }
      for (const extra of present) edited.push(`${extra} (not vendored)`);

      const source = bySource.get(crate.origin.repo);
      /** @type {CrateCheck} */
      const result = { name: crate.name, edited, upstream: "unavailable", drifted: [], reason: "" };

      const from = source ? path.join(source.root, crate.origin.path) : "";
      if (source && !source.crates.includes(crate.name)) {
        // Retired upstream: there is nothing to compare against, and that is
        // drift a refresh resolves, not a reason for the check to crash.
        result.upstream = "drifted";
        result.reason = `${crate.origin.repo} no longer provides ${crate.name}; re-vendor to retire it`;
      } else if (!source || !from || !existsSync(from)) {
        // The distinction this whole mode exists for: not compared is not clean.
        result.reason = `${crate.origin.repo} is not checked out here`;
      } else {
        const current = gitCommit(source.root);
        const scratch = mkdtempSync(path.join(tmpdir(), "gitpulse-vendor-check-"));
        try {
          const workspace = readToml(readManifest(path.join(source.root, source.workspace, "Cargo.toml")));
          const expected = prepareCrate(source, crate.name, scratch, workspace, current);
          // Compare upstream's transformed snapshot with the hashes recorded at
          // the last refresh. Local edits are an independent verdict above and
          // must not be misreported as upstream drift.
          const files = new Set([...Object.keys(crate.files), ...Object.keys(expected.files)]);
          for (const rel of [...files].sort()) {
            if (crate.files[rel] !== expected.files[rel]) result.drifted.push(rel);
          }
        } finally {
          rmSync(scratch, { recursive: true, force: true });
        }
        result.upstream = result.drifted.length === 0 ? "matches" : "drifted";
        if (current && current !== crate.origin.commit) {
          result.reason = `upstream has moved to ${current.slice(0, 8)} since vendoring at ${String(crate.origin.commit).slice(0, 8)}`;
        }
        // Said last so it is the note a reader ends on: it changes what every
        // other verdict here means. "matches" against a commit the bytes never
        // came from is a comparison against the wrong thing, and a `drifted`
        // list may be nothing but the uncommitted work itself.
        if (crate.origin.commit_is_not_the_source) {
          result.reason =
            `vendored from an uncommitted tree — ${String(crate.origin.commit).slice(0, 8)} does not contain these bytes` +
            (result.reason ? `; ${result.reason}` : "");
        }
      }
      crates.push(result);
    }
  }

  const contracts = checkContracts(manifest, bySource);
  if (contracts) crates.push(contracts);

  const accuracyProvenance = checkAccuracyProvenance(manifest, bySource);
  if (accuracyProvenance) crates.push(accuracyProvenance);

  const allowDrift = env.GITPULSE_ALLOW_DRIFT === "1" || env.GITPULSE_ALLOW_DRIFT === "true";
  return {
    ok: crates.every((c) => c.edited.length === 0 && (allowDrift || c.upstream !== "drifted")),
    comparable: crates.every((c) => c.upstream !== "unavailable"),
    crates,
  };
}

/**
 * The contracts verdict, shaped like a crate's so it prints, gates and reads
 * the same. Null only when there is nothing to check: no contracts recorded and
 * no contracts directory. A directory the manifest does not record is a local
 * edit, not a pass.
 *
 * @param {{ contracts?: { origin: { repo: string, commit?: string, commit_is_not_the_source?: boolean }, files: Record<string, string> } }} manifest
 * @param {Map<string, ReturnType<typeof sources>[number]>} bySource
 * @returns {CrateCheck | null}
 */
function checkContracts(manifest, bySource) {
  const recorded = manifest.contracts;
  const local = vendoredContractFiles(CONTRACTS_DIR);
  if (!recorded && local === null) return null;
  /** @type {CrateCheck} */
  const result = { name: "contracts", edited: [], upstream: "unavailable", drifted: [], reason: "" };
  const have = local ?? {};
  if (!recorded) {
    result.edited.push("(not recorded in VENDOR.json; refresh with `bun run vendor`)");
  } else {
    for (const [name, hash] of Object.entries(recorded.files)) {
      if (!(name in have)) result.edited.push(`${name} (missing)`);
      else if (have[name] !== hash) result.edited.push(name);
    }
    for (const name of Object.keys(have)) if (!(name in recorded.files)) result.edited.push(`${name} (not vendored)`);
  }

  const source = bySource.get(recorded?.origin.repo ?? "devcouncil");
  const upstream = source?.contracts ? contractFiles(path.join(source.root, source.contracts)) : null;
  if (!source || upstream === null) {
    result.reason = `${recorded?.origin.repo ?? "devcouncil"} is not checked out here`;
    return result;
  }
  // As for crates: what was recorded at the last refresh against upstream now.
  // Local edits are the independent verdict above.
  const want = recorded ? recorded.files : have;
  for (const name of [...new Set([...Object.keys(want), ...Object.keys(upstream)])].sort()) {
    if (want[name] !== upstream[name]) result.drifted.push(name);
  }
  result.upstream = result.drifted.length === 0 ? "matches" : "drifted";
  const current = gitCommit(source.root);
  if (recorded && current && current !== recorded.origin.commit) {
    result.reason = `upstream has moved to ${current.slice(0, 8)} since vendoring at ${String(recorded.origin.commit).slice(0, 8)}`;
  }
  if (recorded?.origin.commit_is_not_the_source) {
    result.reason =
      `vendored from an uncommitted tree — ${String(recorded.origin.commit).slice(0, 8)} does not contain these bytes` +
      (result.reason ? `; ${result.reason}` : "");
  }
  return result;
}

/** Upstream DevCouncil accuracy gate files hashed into `VENDOR.json.accuracy_provenance`. */
const ACCURACY_PROVENANCE_ARTIFACTS = [
  "rust/testdata/accuracy/ratchet.json",
  "rust/testdata/accuracy/corpora.json",
  "rust/testdata/accuracy/record.json",
  "rust/testdata/accuracy/public_corpora.json",
  "rust/testdata/accuracy/public_record.json",
  "rust/testdata/resolution_baseline.json",
];

/**
 * Snapshot DevCouncil's upstream accuracy gate provenance for `VENDOR.json`.
 * Returns `null` when the source checkout does not contain DevCouncil's
 * accuracy harness (e.g. minimal synthetic fixtures in isolated tests).
 *
 * @param {ReturnType<typeof sources>[number]} source
 */
export function prepareAccuracyProvenance(source) {
  const ratchetPath = path.join(source.root, ACCURACY_PROVENANCE_ARTIFACTS[0]);
  if (!existsSync(ratchetPath)) return null;

  /** @type {Record<string, string>} */
  const artifacts = {};
  for (const rel of ACCURACY_PROVENANCE_ARTIFACTS) {
    const abs = path.join(source.root, rel);
    if (existsSync(abs)) {
      artifacts[rel] = sha256(readFileSync(abs));
    }
  }

  const ratchet = JSON.parse(readFileSync(ratchetPath, "utf8"));
  const scored_languages = Object.keys(ratchet).sort();

  const publicCorporaPath = path.join(source.root, "rust/testdata/accuracy/public_corpora.json");
  const public_corpora = existsSync(publicCorporaPath)
    ? (JSON.parse(readFileSync(publicCorporaPath, "utf8")).corpora ?? [])
        .map((/** @type {{ name: string, commit: string, license: string, languages: string[] }} */ c) => ({
          name: c.name,
          commit: c.commit,
          license: c.license,
          languages: [...c.languages].sort(),
        }))
        .sort((/** @type {{ name: string }} */ a, /** @type {{ name: string }} */ b) =>
          a.name.localeCompare(b.name),
        )
    : [];

  /** @type {string[]} */
  const allOpenGates = [];
  for (const rel of ["rust/testdata/accuracy/record.json", "rust/testdata/accuracy/public_record.json"]) {
    const abs = path.join(source.root, rel);
    if (!existsSync(abs)) continue;
    const rec = JSON.parse(readFileSync(abs, "utf8"));
    if (Array.isArray(rec.open_gates)) {
      for (const gate of rec.open_gates) {
        if (typeof gate === "string") allOpenGates.push(gate);
      }
    }
  }

  const open_unmeasured_gates = allOpenGates.filter((g) => g.includes("unmeasured")).length;
  const ungated_recall_warnings = allOpenGates.filter((g) => g.includes("ungated")).length;
  const gate_status =
    scored_languages.length > 0 && open_unmeasured_gates === 0 && ungated_recall_warnings === 0
      ? "passed"
      : "failed";

  return {
    repo: source.id,
    commit: gitCommit(source.root),
    gate_status,
    scored_languages,
    public_corpora,
    artifacts,
    open_unmeasured_gates,
    ungated_recall_warnings,
  };
}

/**
 * Validate the shape and invariants of `VENDOR.json.accuracy_provenance`.
 * Always runs during `check()`, even when DevCouncil is not checked out locally.
 *
 * @param {any} provenance
 * @param {Set<string>} devcouncilCommits
 * @returns {string[]} list of violations (empty when valid)
 */
export function validateAccuracyProvenance(provenance, devcouncilCommits) {
  /** @type {string[]} */
  const errors = [];
  if (!provenance || typeof provenance !== "object") {
    return ["accuracy_provenance is missing or not an object"];
  }
  if (provenance.repo !== "devcouncil") {
    errors.push(`accuracy_provenance.repo must be "devcouncil" (got ${JSON.stringify(provenance.repo)})`);
  }
  if (typeof provenance.commit !== "string" || !/^[0-9a-f]{40}$/.test(provenance.commit)) {
    errors.push(`accuracy_provenance.commit must be a 40-char hex SHA (got ${JSON.stringify(provenance.commit)})`);
  } else if (devcouncilCommits.size > 0 && !devcouncilCommits.has(provenance.commit)) {
    errors.push(
      `accuracy_provenance.commit (${provenance.commit.slice(0, 8)}) does not match vendored devcouncil crate commit(s) (${[...devcouncilCommits].map((c) => c.slice(0, 8)).join(", ")})`,
    );
  }
  if (provenance.gate_status !== "passed") {
    errors.push(`accuracy_provenance.gate_status must be "passed" (got ${JSON.stringify(provenance.gate_status)})`);
  }
  if (
    !Array.isArray(provenance.scored_languages) ||
    provenance.scored_languages.length === 0 ||
    !provenance.scored_languages.every((/** @type {unknown} */ l) => typeof l === "string" && l.length > 0)
  ) {
    errors.push("accuracy_provenance.scored_languages must be a non-empty array of language names");
  }
  if (provenance.open_unmeasured_gates !== 0) {
    errors.push(`accuracy_provenance.open_unmeasured_gates must be 0 (got ${JSON.stringify(provenance.open_unmeasured_gates)})`);
  }
  if (provenance.ungated_recall_warnings !== 0) {
    errors.push(
      `accuracy_provenance.ungated_recall_warnings must be 0 (got ${JSON.stringify(provenance.ungated_recall_warnings)})`,
    );
  }
  if (
    !provenance.artifacts ||
    typeof provenance.artifacts !== "object" ||
    Object.keys(provenance.artifacts).length === 0
  ) {
    errors.push("accuracy_provenance.artifacts must be a non-empty map of file paths to SHA-256 digests");
  } else {
    for (const [rel, hash] of Object.entries(provenance.artifacts)) {
      if (typeof hash !== "string" || !/^[0-9a-f]{64}$/.test(hash)) {
        errors.push(`accuracy_provenance.artifacts[${JSON.stringify(rel)}] is not a 64-char hex SHA-256`);
      }
    }
  }
  if (!Array.isArray(provenance.public_corpora)) {
    errors.push("accuracy_provenance.public_corpora must be an array");
  } else {
    for (const corpus of provenance.public_corpora) {
      if (
        !corpus ||
        typeof corpus.name !== "string" ||
        typeof corpus.license !== "string" ||
        typeof corpus.commit !== "string" ||
        !/^[0-9a-f]{40}$/.test(corpus.commit) ||
        !Array.isArray(corpus.languages) ||
        corpus.languages.length === 0
      ) {
        errors.push(`accuracy_provenance.public_corpora contains invalid entry: ${JSON.stringify(corpus)}`);
      }
    }
  }
  return errors;
}

/**
 * Verify upstream accuracy gate provenance recorded in `VENDOR.json`.
 *
 * @param {any} manifest
 * @param {Map<string, ReturnType<typeof sources>[number]>} bySource
 * @returns {CrateCheck | null}
 */
function checkAccuracyProvenance(manifest, bySource) {
  const recorded = manifest.accuracy_provenance;
  const source = bySource.get("devcouncil");
  const upstream = source ? prepareAccuracyProvenance(source) : null;
  if (!recorded && upstream === null) return null;

  /** @type {CrateCheck} */
  const result = {
    name: "accuracy",
    edited: [],
    upstream: "unavailable",
    drifted: [],
    reason: "",
  };

  const devcouncilCommits = new Set(
    (manifest.crates ?? [])
      .filter((/** @type {{ origin?: { repo?: string, commit?: string } }} */ c) => c.origin?.repo === "devcouncil")
      .map((/** @type {{ origin: { commit: string } }} */ c) => c.origin.commit)
      .filter(Boolean),
  );

  if (!recorded) {
    result.edited.push("(accuracy_provenance not recorded in VENDOR.json; refresh with `bun run vendor`)");
  } else {
    result.edited.push(...validateAccuracyProvenance(recorded, devcouncilCommits));
  }

  if (!source || upstream === null) {
    result.reason = "devcouncil is not checked out here";
    return result;
  }

  const recordedArtifacts = recorded?.artifacts ?? {};
  const upstreamArtifacts = upstream.artifacts ?? {};
  for (const rel of [...new Set([...Object.keys(recordedArtifacts), ...Object.keys(upstreamArtifacts)])].sort()) {
    if (recordedArtifacts[rel] !== upstreamArtifacts[rel]) {
      result.drifted.push(rel);
    }
  }
  result.upstream = result.drifted.length === 0 ? "matches" : "drifted";
  const current = gitCommit(source.root);
  if (recorded && current && current !== recorded.commit) {
    result.reason = `upstream has moved to ${current.slice(0, 8)} since vendoring at ${String(recorded.commit).slice(0, 8)}`;
  }
  return result;
}

function usage() {
  return formatUsage({
    name: "vendor-crates",
    summary: "Vendor the sibling Rust crates GitPulse links, so a lone checkout builds.",
    flags: [
      { flag: "--check", description: "Verify the vendored tree instead of rewriting it" },
      { flag: "--crate=NAME", description: "Refresh one crate and preserve every unrelated crate" },
      { flag: "--contracts", description: "Refresh only the shared contracts and preserve every crate" },
      { flag: "--allow-drift", description: "Allow upstream drift while verifying no local edits" },
      { flag: "--json", description: "Emit machine-readable output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 vendored / no drift · 1 drift or a local edit · 2 the run could not complete",
  });
}

/** @param {string[]} argv */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const unknown = argv.find(
    (a) => a !== "--check" && a !== "--json" && a !== "--allow-drift" && a !== "--contracts" && !a.startsWith("--crate="),
  );
  if (unknown) {
    console.error(`FAIL: unknown option ${JSON.stringify(unknown)}\n`);
    console.error(usage());
    return 2;
  }
  const asJson = argv.includes("--json");
  const allowDrift = argv.includes("--allow-drift");
  const selected = argv.filter((arg) => arg.startsWith("--crate="));
  if (selected.length > 1 || (selected.length === 1 && argv.includes("--check"))) {
    console.error("FAIL: --crate accepts one crate and cannot be combined with --check");
    return 2;
  }
  if (argv.includes("--contracts") && (selected.length > 0 || argv.includes("--check"))) {
    console.error("FAIL: --contracts cannot be combined with --crate or --check");
    return 2;
  }

  try {
    // A bad bound is refused before any work, not on the first git call.
    gitTimeoutMs();
    if (argv.includes("--contracts")) {
      const manifest = vendorContracts(process.env);
      if (asJson) console.log(JSON.stringify(manifest, null, 2));
      else {
        const c = manifest.contracts;
        console.log(`  contracts        ${Object.keys(c.files).length} files  ${c.origin.repo}@${String(c.origin.commit).slice(0, 8)}`);
        console.log("\nOK: vendored the shared contracts into contracts/");
      }
      return 0;
    }
    if (!argv.includes("--check")) {
      const crate = selected.length === 1 ? selected[0].slice("--crate=".length) : null;
      const manifest = vendor(process.env, crate);
      if (asJson) console.log(JSON.stringify(manifest, null, 2));
      else {
        for (const crate of manifest.crates) {
          console.log(`  ${crate.name.padEnd(16)} ${Object.keys(crate.files).length} files  ${crate.origin.repo}@${String(crate.origin.commit).slice(0, 8)}`);
        }
        if (manifest.contracts) {
          const c = manifest.contracts;
          console.log(`  contracts        ${Object.keys(c.files).length} files  ${c.origin.repo}@${String(c.origin.commit).slice(0, 8)}`);
        }
        console.log(`\nOK: vendored ${manifest.crates.length} crates into src-tauri/vendored${manifest.contracts ? " and the shared contracts into contracts/" : ""}`);
      }
      return 0;
    }

    const env = allowDrift ? { ...process.env, GITPULSE_ALLOW_DRIFT: "1" } : process.env;
    const result = check(env);
    if (asJson) {
      console.log(JSON.stringify(result, null, 2));
      return result.ok ? 0 : 1;
    }
    for (const crate of result.crates) {
      const upstream = crate.upstream === "unavailable" ? `not compared — ${crate.reason}` : crate.upstream;
      console.log(`  ${crate.name.padEnd(16)} local: ${crate.edited.length === 0 ? "clean" : `${crate.edited.length} edited`}   upstream: ${upstream}`);
      for (const file of crate.edited) console.log(`      edited here: ${file}`);
      for (const file of crate.drifted) console.log(`      differs from upstream: ${file}`);
      if (crate.upstream !== "unavailable" && crate.reason) console.log(`      note: ${crate.reason}`);
    }
    if (!result.comparable) {
      console.log("\nNot every crate could be compared against its upstream. This is not a clean bill of health.");
    }
    if (!result.ok) {
      console.error("\nFAIL: the vendored tree does not match what was recorded.");
      return 1;
    }
    console.log("\nOK: no vendored file has been edited here.");
    return 0;
  } catch (error) {
    console.error(`FAIL: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) process.exitCode = main();
