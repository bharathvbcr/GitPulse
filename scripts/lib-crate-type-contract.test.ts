// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * src-tauri's lib is `["cdylib", "rlib"]`. `staticlib` was dropped because
 * nothing links `libwaylode_lib.a`: the desktop app, the headless binaries,
 * the benches and crates/waylode-worktree all use the rlib, and the mobile FFI
 * build packages src-tauri/crates/waylode-protocol, a different crate. A
 * staticlib is a second full link of the lib per build that no consumer
 * reads.
 *
 * `cdylib` stays: windows-test-manifest-contract.test.ts pins it.
 */
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(path.join(REPO, "src-tauri", "Cargo.toml"), "utf8");

function libCrateTypes(): string[] {
  const lib = cargo.match(/\[lib\]([\s\S]*?)(?=\n\[|$)/)?.[1] ?? "";
  const line = lib.match(/^crate-type\s*=\s*\[([^\]]*)\]/m)?.[1] ?? "";
  return [...line.matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

describe("src-tauri lib crate types", () => {
  it("are exactly cdylib and rlib", () => {
    expect(libCrateTypes()).toEqual(["cdylib", "rlib"]);
  });

  it("stay without staticlib only while no Apple project links it", () => {
    const apple = path.join(REPO, "src-tauri", "gen", "apple");
    expect(
      existsSync(apple),
      "src-tauri/gen/apple exists: an iOS build links libwaylode_lib.a. Add staticlib back for iOS: " +
        'crate-type = ["staticlib", "cdylib", "rlib"] in src-tauri/Cargo.toml [lib], and update this test.',
    ).toBe(false);
  });
});
