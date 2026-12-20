// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The fuzz crate needs nightly (libFuzzer's `-Z sanitizer` flags), but the
 * repo-root rust-toolchain.toml pins a stable channel and rustup's override
 * wins over whatever dtolnay/rust-toolchain installed as the default. A bare
 * `cargo fuzz` therefore runs on the pinned stable and rustc rejects `-Z`
 * ("the option `Z` is only accepted on the nightly compiler"), failing every run.
 * Every `cargo fuzz` call must say `+nightly` while a stable channel is pinned.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

export function pinnedChannel(toolchain: string): string | undefined {
  return /^\s*channel\s*=\s*"([^"]+)"/m.exec(toolchain)?.[1];
}

/** Lines that invoke `cargo fuzz` without selecting nightly. */
export function unpinnedFuzzCalls(text: string): string[] {
  return text
    .split("\n")
    .filter((line) => !line.trim().startsWith("#") && /\bcargo\b(?!\s+\+)\s+fuzz\b/.test(line) && !/\bcargo install\b/.test(line))
    .map((line) => line.trim());
}

describe("fuzz toolchain contract", () => {
  const channel = pinnedChannel(read("rust-toolchain.toml"));

  it("rust-toolchain.toml pins a stable channel (the premise of the rule)", () => {
    expect(channel).toBeDefined();
  });

  it.each(["fuzz.yml"])("%s pins +nightly on every cargo fuzz call", (name) => {
    const text = read(`.github/workflows/${name}`);
    expect(/\bcargo\b\s+\+nightly\s+fuzz\s+run\b/.test(text)).toBe(true);
    if (channel && channel !== "nightly") expect(unpinnedFuzzCalls(text)).toEqual([]);
  });

  it("docs/SECURITY.md spells the local command with +nightly", () => {
    const doc = read("docs/SECURITY.md");
    expect(doc).toMatch(/cargo \+nightly fuzz run/);
    expect(doc.replace(/cargo \+nightly fuzz/g, "")).not.toMatch(/cargo fuzz run/);
  });

  it("detects a bare cargo fuzz run and ignores pinned, install and comment lines", () => {
    expect(unpinnedFuzzCalls("run: cargo fuzz run x -- -max_total_time=1")).toHaveLength(1);
    expect(unpinnedFuzzCalls("run: cargo +nightly fuzz run x")).toEqual([]);
    expect(unpinnedFuzzCalls("run: cargo install cargo-fuzz --locked")).toEqual([]);
    expect(unpinnedFuzzCalls("# cargo fuzz run is documented")).toEqual([]);
  });
});
