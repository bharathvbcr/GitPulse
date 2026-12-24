// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The Rust terminal engine is WebAssembly, and the app's policy, `script-src
 * 'self'`, refuses to compile that. The engine compiles it in a worker, which
 * takes its policy from the response its own script came in, and Tauri sends
 * one with HTML only. Nobody promised that. If an update of the vendored
 * framework changes it, every terminal falls back to xterm.js; this says so
 * before a release does. At run time the refusal is the engine's failure
 * reason, in Settings and Diagnostics (`connection.test.ts`).
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const ROOT = path.resolve(import.meta.dirname, "..");
const read = (file: string) => readFileSync(path.join(ROOT, file), "utf8");
const count = (text: string, what: string) => text.split(what).length - 1;

describe("the policy the terminal's worker runs under", () => {
  it("is needed: the page may not compile WebAssembly", () => {
    const { csp, headers } = JSON.parse(read("src-tauri/tauri.conf.json")).app.security;
    expect(csp["script-src"]).toBe("'self'");
    // A worker without a policy of its own could be given one by either of these.
    expect(csp).not.toHaveProperty("worker-src");
    expect(headers ?? {}).not.toHaveProperty("Content-Security-Policy");
  });

  it("is set by the framework for HTML only", () => {
    const manager = read("src-tauri/framework/tauri/src/manager/mod.rs");
    expect(count(manager, "csp_header.replace(")).toBe(1);
    expect(manager).toContain('let is_html = asset_path.as_ref().ends_with(".html");');
    const html = manager.indexOf("let final_data = if is_html {");
    const other = manager.indexOf("    } else {\n      asset_response.into_owned()", html);
    const set = manager.indexOf("csp_header.replace(");
    expect(html).toBeGreaterThan(0);
    expect(set).toBeGreaterThan(html);
    expect(other).toBeGreaterThan(set);
  });

  it("reaches a response from nowhere else", () => {
    const protocol = read("src-tauri/framework/tauri/src/protocol/tauri.rs");
    expect(count(protocol, '"Content-Security-Policy"')).toBe(1);
    expect(protocol).toMatch(/if let Some\(csp\) = &asset\.csp_header \{\s*builder = builder\.header\("Content-Security-Policy", csp\);/);
  });
});
