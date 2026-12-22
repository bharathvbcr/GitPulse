// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { sourceHash, staleness, TERM_CRATES } from "./build-term-wasm.mjs";

const made: string[] = [];
function tree() {
  const root = mkdtempSync(path.join(tmpdir(), "term-wasm-"));
  made.push(root);
  const put = (file: string, text: string) => {
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    writeFileSync(path.join(root, file), text);
  };
  for (const crate of TERM_CRATES) {
    put(`crates/${crate}/Cargo.toml`, crate);
    put(`crates/${crate}/src/lib.rs`, "// one");
  }
  put("crates/waylode-term-wasm/Cargo.lock", "lock");
  return { root, put };
}
afterEach(() => { for (const root of made.splice(0)) rmSync(root, { recursive: true, force: true }); });

describe("the committed terminal engine", () => {
  it("was built from the sources beside it", () => {
    expect(staleness(path.resolve(import.meta.dirname, ".."))).toBeNull();
  });

  it("is stale after any source, manifest or lockfile changes, a nested module included", () => {
    const { root, put } = tree();
    const seen = new Set([sourceHash(root)]);
    for (const file of ["crates/waylode-term-vt/src/screen/print.rs", "crates/waylode-term-core/Cargo.toml", "crates/waylode-term-wasm/Cargo.lock"]) {
      put(file, "changed");
      seen.add(sourceHash(root));
    }
    expect(seen.size).toBe(4);
  });

  it("names a module that is missing, and one that was swapped", () => {
    const { root, put } = tree();
    expect(staleness(root)).toMatch(/not built/);
    put("src/lib/terminal/rust/waylode_term.wasm", "module");
    put("src/lib/terminal/rust/waylode_term.wasm.json", JSON.stringify({ sources: sourceHash(root), module: "0" }));
    expect(staleness(root)).toMatch(/not the module/);
  });
});
