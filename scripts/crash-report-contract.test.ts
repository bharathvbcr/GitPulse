// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { filesUnder } from "../src/lib/stores/sourceScan";
import { outgoingText, type CrashMarker, type CrashReportView } from "../src/lib/diagnostics/crashReport";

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

/** Calls are matched by name only: renaming a local or an argument is not a behaviour change. */
const call = (name: string): RegExp => new RegExp(String.raw`\b${name}\s*\(`);
const code = (source: string): string => source.replace(/\/\/.*$/gm, "");

describe("crash marker writers", () => {
  it("the one panic hook records the crash marker after it has logged", () => {
    const logging = code(read("src-tauri/src/logging.rs"));
    const hook = logging.indexOf("std::panic::set_hook(");
    expect(hook).toBeGreaterThanOrEqual(0);
    expect(logging.indexOf("crash::record_panic(", hook)).toBeGreaterThan(hook);
  });

  it("no other non-test code installs a panic hook", () => {
    const offenders = filesUnder(path.join(ROOT, "src-tauri/src"), (name) => name.endsWith(".rs"))
      .filter((file) => !file.endsWith(path.join("src", "logging.rs")))
      .filter((file) => /set_hook\(/.test(code(readFileSync(file, "utf8"))));
    expect(offenders.map((file) => path.relative(ROOT, file))).toEqual([]);
  });

  it("the app arms the writer as soon as the crash folder resolves, before plugins and setup", () => {
    const lib = code(read("src-tauri/src/lib.rs"));
    const early = lib.search(call("logging::crash::arm_early"));
    const session = lib.search(call("logging::crash::begin_session"));
    expect(early).toBeGreaterThanOrEqual(0);
    expect(session).toBeGreaterThan(early);
    // Plugin registration and the setup closure both come after the early arm.
    expect(lib.search(/\.setup\(/)).toBeGreaterThan(early);
    expect(lib.search(/tauri::Builder::default\(/)).toBeGreaterThan(early);
    expect(lib.match(/logging::crash::begin_session\s*\(/g)).toHaveLength(1);
  });

  it("only the app arms the writer", () => {
    const bins = filesUnder(path.join(ROOT, "src-tauri/src/bin"), (name) => name.endsWith(".rs"));
    for (const file of bins) {
      const source = readFileSync(file, "utf8");
      expect(source).not.toContain("begin_session");
      expect(source).not.toContain("arm_early");
    }
  });

  it("a clean exit is recorded as the quit begins, before any teardown step can wedge", () => {
    const run = bodyOf(read("src-tauri/src/teardown.rs"), "pub fn run<W: FnOnce()>(");
    const mark = run.search(call("crate::logging::crash::mark_clean_exit"));
    expect(mark).toBeGreaterThanOrEqual(0);
    expect(mark).toBeLessThan(run.search(call("steps_after")));
  });

  it("the macOS reply path that calls process::exit records the clean exit first", () => {
    const exit = code(read("src-tauri/src/desktop/exit.rs"));
    const bare = [...exit.matchAll(/process::exit\(0\)/g)];
    expect(bare.length).toBeGreaterThan(0);
    for (const hit of bare) {
      expect(exit.slice(0, hit.index).lastIndexOf("mark_clean_exit(")).toBeGreaterThan(
        exit.slice(0, hit.index).lastIndexOf("fn "),
      );
    }
  });

  it("a terminated web content process leaves a marker unless it was already suppressed", () => {
    const handler = bodyOf(read("src-tauri/src/desktop/webcrash.rs"), "pub fn on_terminated");
    expect(handler).toContain("crate::logging::crash::record_web_content(");
  });

  it("a crashed page is reported and reloaded on Linux as on macOS, through the framework port", () => {
    const both = '#[cfg(any(target_os = "macos", target_os = "linux"))]';
    expect(code(read("src-tauri/src/desktop/mod.rs"))).toContain(`${both}\npub mod webcrash;`);
    expect(code(read("src-tauri/src/lib.rs"))).toMatch(
      /#\[cfg\(any\(target_os = "macos", target_os = "linux"\)\)\]\s+let builder = builder\.on_web_content_process_terminate\(desktop::webcrash::on_terminated\);/,
    );
    // Each hop of the hook: a gate left at Apple's platforms anywhere on the
    // way leaves a crashed Linux page blank with nothing failing to compile.
    const framework = "src-tauri/framework";
    expect(read(`${framework}/wry/src/webkitgtk/mod.rs`)).toContain("webview.connect_web_process_terminated(");
    for (const [file, hop] of [
      ["tauri-runtime-wry/src/lib.rs", "{\n    if let Some(on_web_content_process_terminate_handler) ="],
      ["tauri/src/manager/webview.rs", "if pending.on_web_content_process_terminate_handler.is_none()"],
      ["tauri/src/app.rs", "#[must_use]\n  pub fn on_web_content_process_terminate<F>("],
    ]) {
      const text = read(`${framework}/${file}`);
      const at = text.indexOf(hop);
      expect(at, `${file}: ${hop}`).toBeGreaterThan(-1);
      expect(text.slice(0, at).trimEnd().split("\n").at(-1)?.trim(), file).toBe(
        '#[cfg(not(any(target_os = "windows", target_os = "android")))]',
      );
    }
  });
});
describe("the report body both sides handle", () => {
  it("the frontend leaves the shared fixture exactly as the Rust gate expects it", () => {
    const id = "0123456789abcdef0123456789abcdef";
    const sig = "c103b7e27fb93ffb";
    const fixture = read("src-tauri/src/logging/crash_report_body.fixture.txt")
      .replace("{{ID}}", id)
      .replace("{{SIG}}", sig);
    const marker = { build: "release", build_id: "0123456789ab-aarch64-apple-darwin" } as CrashMarker;
    const view = { marker, signature: sig, report_id: id, home_dir: "/Users/ann" } as CrashReportView;
    // Redaction, sanitising, footer handling: nothing changes in a body that
    // is already what the frontend sends, and the Rust test asserts the same
    // text passes its secret check unchanged.
    expect(outgoingText(view, fixture)).toBe(fixture);
  });
});
