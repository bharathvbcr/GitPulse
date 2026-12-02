import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Issue #17. The release build is a GUI-subsystem program, so every
 * console-subsystem child it starts without `CREATE_NO_WINDOW` gets a visible
 * console window, and a status poll that runs git every few seconds flashes
 * terminals forever. `engine::process::apply_no_window` (and the tokio twin)
 * is the one helper; this test fails when a non-test `Command::new` in the app
 * or the crates it ships is built without it, unless the function is listed
 * below with the reason a window (or the absence of one) is right there.
 *
 * Not covered, by design: `portable_pty::CommandBuilder` (a PTY child gets its
 * own pseudo-console, and ConPTY owns its window), `src-tauri/build.rs`
 * (build time), and `src-tauri/framework/` and `src-tauri/vendored/`, which are
 * re-vendored copies of other projects.
 */
const ROOT = fileURLToPath(new URL("..", import.meta.url));

/** A `file::function` that builds a `Command` on purpose without the helper. */
const EXEMPT: { site: string; reason: string }[] = [
  {
    site: "src-tauri/src/procguard/mod.rs::run_passthrough",
    reason:
      "the `waylode worktree` CLI passthrough runs from the user's terminal with inherited stdio; the child must share that console, not get a detached one",
  },
  {
    site: "src-tauri/src/procguard/mod.rs::spawn_detached",
    reason:
      "`waylode open` starts the GUI app, which is not a console program and allocates no console",
  },
  {
    site: "src-tauri/src/desktop/awake/sleep_guard.rs::run_command",
    reason: "macOS only: runs /usr/bin/sudo for pmset",
  },
  {
    site: "src-tauri/src/terminal/host/client.rs::start_host",
    reason:
      "unix only (setsid in pre_exec): starts waylode-ptyd; the Windows terminal host is a PTY spawn",
  },
  {
    site: "crates/waylode-worktree/src/build_cache.rs::compiler_identity_digest",
    reason:
      "console-subsystem CLI and rustc wrapper: its children inherit the console of whoever ran it, which is hidden when the app ran it with CREATE_NO_WINDOW",
  },
  {
    site: "crates/waylode-worktree/src/build_cache.rs::passthrough_rustc",
    reason: "same as compiler_identity_digest: the rustc wrapper runs under cargo's console",
  },
  {
    site: "crates/waylode-worktree/src/build_cache.rs::run_rustc_wrapper",
    reason: "same as compiler_identity_digest: the rustc wrapper runs under cargo's console",
  },
];

const SCAN_ROOTS = ["src-tauri/src", "crates"];

function isTestPath(name: string, isDir: boolean): boolean {
  if (isDir) return name === "target" || name === "tests" || /(^|_)tests?$/.test(name) || name === "test_support";
  return !name.endsWith(".rs") || /(^|_)tests?\.rs$/.test(name) || name === "test_support.rs";
}

function rustFiles(dir: string): string[] {
  const out: string[] = [];
  for (const name of readdirSync(dir)) {
    const full = path.join(dir, name);
    const isDir = statSync(full).isDirectory();
    if (isTestPath(name, isDir)) continue;
    if (isDir) out.push(...rustFiles(full));
    else out.push(full);
  }
  return out;
}

/** Same text with comments, strings and char literals blanked (newlines kept). */
export function mask(src: string): string {
  const out = src.split("");
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k += 1) if (out[k] !== "\n") out[k] = " ";
  };
  let i = 0;
  while (i < src.length) {
    const two = src.slice(i, i + 2);
    if (two === "//") {
      const end = src.indexOf("\n", i);
      const stop = end < 0 ? src.length : end;
      blank(i, stop);
      i = stop;
    } else if (two === "/*") {
      let depth = 1;
      let j = i + 2;
      while (j < src.length && depth) {
        if (src.startsWith("/*", j)) { depth += 1; j += 2; }
        else if (src.startsWith("*/", j)) { depth -= 1; j += 2; }
        else j += 1;
      }
      blank(i, j);
      i = j;
    } else if (src[i] === "r" && /^r#*"/.test(src.slice(i, i + 12)) && !/\w/.test(src[i - 1] ?? "")) {
      const hashes = /^r(#*)"/.exec(src.slice(i, i + 12))![1];
      const close = '"' + hashes;
      const end = src.indexOf(close, i + 2 + hashes.length);
      const stop = end < 0 ? src.length : end + close.length;
      blank(i + 1, stop);
      i = stop;
    } else if (src[i] === '"') {
      let j = i + 1;
      while (j < src.length && src[j] !== '"') j += src[j] === "\\" ? 2 : 1;
      blank(i + 1, j);
      i = j + 1;
    } else if (src[i] === "'") {
      const lit = /^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^\\'])'/.exec(src.slice(i, i + 14));
      if (lit) { blank(i + 1, i + lit[0].length - 1); i += lit[0].length; }
      else i += 1; // a lifetime
    } else i += 1;
  }
  return out.join("");
}

/** Blanks every `#[cfg(test)]` / `#[cfg(all(test, ..))]` item, keeping line numbers. */
export function withoutTestItems(masked: string): string {
  const out = masked.split("");
  const re = /#\[cfg\((?:all\()?test\b[^\]]*\]/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(masked))) {
    const open = masked.indexOf("{", m.index);
    const semi = masked.indexOf(";", m.index);
    let end: number;
    if (open < 0 || (semi >= 0 && semi < open)) end = semi < 0 ? masked.length : semi + 1;
    else {
      let depth = 0;
      end = open;
      for (; end < masked.length; end += 1) {
        if (masked[end] === "{") depth += 1;
        else if (masked[end] === "}" && !(depth -= 1)) { end += 1; break; }
      }
    }
    for (let k = m.index; k < end; k += 1) if (out[k] !== "\n") out[k] = " ";
    re.lastIndex = end;
  }
  return out.join("");
}

export interface Site {
  fn: string;
  line: number;
  covered: boolean;
}

/** Every `...Command::new(` in `source` outside test items, and whether its function applies the helper. */
export function commandSites(source: string): Site[] {
  const code = withoutTestItems(mask(source));
  const fnStarts: { at: number; name: string }[] = [];
  for (const m of code.matchAll(/\bfn\s+(\w+)/g)) fnStarts.push({ at: m.index!, name: m[1] });
  const sites: Site[] = [];
  for (const m of code.matchAll(/\b\w*Command::new\s*\(/g)) {
    if (m[0].startsWith("CommandBuilder")) continue;
    const idx = fnStarts.findLastIndex((f) => f.at < m.index!);
    const from = idx < 0 ? 0 : fnStarts[idx].at;
    const to = idx + 1 < fnStarts.length ? fnStarts[idx + 1].at : code.length;
    sites.push({
      fn: idx < 0 ? "?" : fnStarts[idx].name,
      line: code.slice(0, m.index).split("\n").length,
      covered: /\bapply_no_window(?:_tokio)?\s*\(/.test(code.slice(from, to)),
    });
  }
  return sites;
}

/** Files that a `#[cfg(test)] mod name;` in a sibling file pulls in: test code. */
function testModuleFiles(files: string[]): Set<string> {
  const skipped = new Set<string>();
  const decl = /#\[cfg\((?:all\()?test\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;/g;
  for (const file of files) {
    const dir = path.dirname(file);
    for (const m of mask(readFileSync(file, "utf8")).matchAll(decl)) {
      skipped.add(path.join(dir, `${m[1]}.rs`));
      skipped.add(path.join(dir, m[1], "mod.rs"));
    }
  }
  return skipped;
}

function scan(): { uncovered: string[]; exemptSeen: Set<string>; total: number } {
  const uncovered: string[] = [];
  const exemptSeen = new Set<string>();
  const exempt = new Set(EXEMPT.map((e) => e.site));
  let total = 0;
  for (const rootDir of SCAN_ROOTS) {
    const files = rustFiles(path.join(ROOT, rootDir));
    const testModules = testModuleFiles(files);
    for (const file of files) {
      if (testModules.has(file)) continue;
      const rel = path.relative(ROOT, file).split(path.sep).join("/");
      for (const site of commandSites(readFileSync(file, "utf8"))) {
        total += 1;
        const key = `${rel}::${site.fn}`;
        if (exempt.has(key)) exemptSeen.add(key);
        else if (!site.covered) uncovered.push(`${rel}:${site.line} (fn ${site.fn})`);
      }
    }
  }
  return { uncovered, exemptSeen, total };
}

describe("child processes start without a console window (issue #17)", () => {
  it("every non-test Command::new applies apply_no_window or is exempt with a reason", () => {
    const { uncovered, total } = scan();
    expect(total, "the scan found the spawn sites").toBeGreaterThan(20);
    expect(
      uncovered,
      "build the Command through engine::process::apply_no_window (or apply_no_window_tokio), or add the function to EXEMPT with a reason",
    ).toEqual([]);
  });

  it("every exemption still names a real spawn site", () => {
    const { exemptSeen } = scan();
    const stale = EXEMPT.map((e) => e.site).filter((site) => !exemptSeen.has(site));
    expect(stale, "stale EXEMPT entries").toEqual([]);
    for (const { reason } of EXEMPT) expect(reason.length).toBeGreaterThan(20);
  });

  it("the scanner flags an unprotected spawn and accepts a protected one", () => {
    const bad = "fn a() { let mut c = std::process::Command::new(\"git\"); c.status(); }";
    const good =
      "fn a() { let mut c = Command::new(\"git\"); crate::engine::process::apply_no_window(&mut c); }";
    const tokio = "fn a() { let mut c = tokio::process::Command::new(\"git\"); apply_no_window_tokio(&mut c); }";
    const test = "#[cfg(test)]\nmod tests {\n fn t() { Command::new(\"sh\"); }\n}\nfn real() { Command::new(\"git\"); }";
    const commented = "fn a() { // Command::new(\"git\")\n let s = \"Command::new(x)\"; let c = '{'; }";
    expect(commandSites(bad)).toEqual([{ fn: "a", line: 1, covered: false }]);
    expect(commandSites(good).map((s) => s.covered)).toEqual([true]);
    expect(commandSites(tokio).map((s) => s.covered)).toEqual([true]);
    expect(commandSites(test).map((s) => [s.fn, s.covered])).toEqual([["real", false]]);
    expect(commandSites(commented)).toEqual([]);
  });
});
