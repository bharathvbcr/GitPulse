// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { sourceFiles, sourceHash, staleness, TERM_CRATES } from "./build-term-wasm.mjs";

const made: string[] = [];
function tree() {
  const root = mkdtempSync(path.join(tmpdir(), "term-wasm-"));
  made.push(root);
  const put = (file: string, text: string) => {
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    writeFileSync(path.join(root, file), text);
  };
  for (const crate of TERM_CRATES) {
    put(`crates/waylode-term/${crate}/Cargo.toml`, crate);
    put(`crates/waylode-term/${crate}/src/lib.rs`, "// one");
  }
  for (const file of ["crates/waylode-term/Cargo.toml", "crates/waylode-term/Cargo.lock", "rust-toolchain.toml"]) put(file, "one");
  return { root, put };
}
afterEach(() => { for (const root of made.splice(0)) rmSync(root, { recursive: true, force: true }); });

describe("the committed terminal engine", () => {
  it("was built from the sources beside it", () => {
    expect(staleness(path.resolve(import.meta.dirname, ".."))).toBeNull();
  });

  it("carries no path of the machine that built it", () => {
    const module = readFileSync(path.resolve(import.meta.dirname, "../src/lib/terminal/rust/waylode_term.wasm")).toString("latin1");
    expect(module.match(/\/(?:Users|home)\/[^\0]{0,40}|[A-Z]:\\Users\\[^\0]{0,40}/g)).toBeNull();
    // It does carry the sources' own, or this would say nothing.
    expect(module).toContain("vt/src/");
  });

  it("is built from files that are all in the repository", () => {
    const root = path.resolve(import.meta.dirname, "..");
    const tracked = new Set(execFileSync("git", ["ls-files", "crates/waylode-term", "rust-toolchain.toml"], { cwd: root, encoding: "utf8" }).trim().split("\n"));
    expect(sourceFiles(root).filter((file) => !tracked.has(file))).toEqual([]);
  });

  it("is stale after any source, manifest or lockfile changes, a nested module included", () => {
    const { root, put } = tree();
    const seen = new Set([sourceHash(root)]);
    for (const file of ["crates/waylode-term/vt/src/screen/print.rs", "crates/waylode-term/core/Cargo.toml", "crates/waylode-term/Cargo.lock", "rust-toolchain.toml"]) {
      put(file, "changed");
      seen.add(sourceHash(root));
    }
    expect(seen.size).toBe(5);
  });

  it("names a module that is missing, and one that was swapped", () => {
    const { root, put } = tree();
    expect(staleness(root)).toMatch(/not built/);
    put("src/lib/terminal/rust/waylode_term.wasm", "module");
    put("src/lib/terminal/rust/waylode_term.wasm.json", JSON.stringify({ sources: sourceHash(root), module: "0" }));
    expect(staleness(root)).toMatch(/not the module/);
  });
});
