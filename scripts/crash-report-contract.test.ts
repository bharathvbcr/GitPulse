import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { filesUnder } from "../src/lib/stores/sourceScan";

/**
 * Where the crash report's Rust hooks sit, pinned as source text.
 *
 * The crash marker has four writers, each at a point that cannot be moved
 * without changing what a crash looks like to the next launch: the one panic
 * hook, the session start in `setup`, the clean-exit mark in the one teardown
 * path, and the web-content termination handler. A refactor that drops one
 * leaves the feature compiling and silent, so this test reads the source and
 * fails instead. It does not run the app: that the hooks fire is covered by
 * the Rust tests in `src-tauri/src/logging/crash.rs` and `logging.rs`.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (relative: string): string => readFileSync(path.join(ROOT, relative), "utf8");

/** The body of `fn name` up to the next top-level item, comments removed. */
function bodyOf(source: string, signature: string): string {
  const start = source.indexOf(signature);
  expect(start, `${signature} is in the source`).toBeGreaterThanOrEqual(0);
  const rest = source.slice(start + signature.length);
  const end = rest.search(/\n(?:pub(?:\([a-z]+\))? )?fn |\n#\[|\n\}\n/);
  return (end < 0 ? rest : rest.slice(0, end)).replace(/\/\/.*$/gm, "");
}

describe("crash marker writers", () => {
  it("the one panic hook records the crash marker after it has logged", () => {
    const logging = read("src-tauri/src/logging.rs");
    expect(logging).toMatch(/crash::record_panic\(&payload, &location, &frames\)/);
    expect(logging.indexOf("crash::record_panic(")).toBeGreaterThan(logging.indexOf("std::panic::set_hook("));
  });

  it("no other non-test code installs a panic hook", () => {
    const offenders = filesUnder(path.join(ROOT, "src-tauri/src"), (name) => name.endsWith(".rs"))
      .filter((file) => !file.endsWith(path.join("src", "logging.rs")))
      .filter((file) => /set_hook\(/.test(readFileSync(file, "utf8").replace(/\/\/.*$/gm, "")));
    expect(offenders.map((file) => path.relative(ROOT, file))).toEqual([]);
  });

  it("the app arms the marker once, in setup, and only the app does", () => {
    const lib = read("src-tauri/src/lib.rs");
    expect(lib.match(/logging::crash::begin_session\(\)/g)).toHaveLength(1);
    const bins = filesUnder(path.join(ROOT, "src-tauri/src/bin"), (name) => name.endsWith(".rs"));
    for (const file of bins) expect(readFileSync(file, "utf8")).not.toContain("begin_session");
  });

  it("a clean exit clears the sentinel inside the single teardown run", () => {
    const run = bodyOf(read("src-tauri/src/teardown.rs"), "pub fn run(");
    expect(run).toContain("crate::logging::crash::mark_clean_exit()");
  });

  it("a terminated web content process leaves a marker unless it was already suppressed", () => {
    const handler = bodyOf(read("src-tauri/src/desktop/webcrash.rs"), "pub fn on_terminated");
    expect(handler).toContain("crate::logging::crash::record_web_content(");
  });
});
