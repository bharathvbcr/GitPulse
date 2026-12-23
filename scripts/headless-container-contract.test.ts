// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { withoutComments } from "./check-schema-parity.mjs";
import { shippedRustFiles } from "./rust-source";
import { wallClockBudget } from "../src/lib/testing/wallClock";

/**
 * The first stage of `Containerfile.headless` copies the sources it builds one
 * folder at a time, so a file the build needs can be left out while every other
 * build stays green. Three kinds of file are held to the copied list:
 * - every target `Cargo.toml` names: Cargo refuses the manifest when one is
 *   missing, also a test that is not built;
 * - every file the shipped Rust source compiles in with `include_str!` or
 *   `include_bytes!`;
 * - every file outside `src-tauri` the build script names.
 *
 * A path that is put together while the build runs is not seen here.
 */
const REPO = fileURLToPath(new URL("..", import.meta.url));
/** Reads all shipped Rust source: 8.7 s on a coverage runner, where the default limit is 5 s. */
const WHOLE_SOURCE_MS = wallClockBudget(30_000);
const read = (rel: string) => readFileSync(path.join(REPO, rel), "utf8");

/** What the stage that builds Waylode copies out of the repository. */
function copiedPaths(containerfile: string): string[] {
  const stage = containerfile.split(/^FROM /m).find((part) => /^.* AS waylode-builder$/m.test(part));
  if (!stage) throw new Error("Containerfile.headless has no waylode-builder stage");
  return [...stage.matchAll(/^COPY (?!--)(.+)$/gm)].flatMap((copy) => copy[1].trim().split(/\s+/).slice(0, -1));
}

const isCopied = (copied: string[], rel: string) => copied.some((from) => rel === from || rel.startsWith(`${from}/`));

/** The file of each `[[test]]`, `[[bench]]`, `[[example]]` and `[[bin]]`. */
function targetFiles(manifest: string): string[] {
  const folders: Record<string, string> = { test: "tests", bench: "benches", example: "examples", bin: "src/bin" };
  return [...manifest.matchAll(/^\[\[(test|bench|example|bin)\]\]\n((?:(?!\[).*\n)*)/gm)].map(([, kind, body]) => {
    const value = (key: string) => new RegExp(`^${key} = "([^"]+)"`, "m").exec(body)?.[1];
    return `src-tauri/${value("path") ?? `${folders[kind]}/${value("name")}.rs`}`;
  });
}

/** The crate roots the container builds: Waylode's own, and the crates beside it. */
function crateRoots(): { src: string; roots: string[] }[] {
  const bins = readdirSync(path.join(REPO, "src-tauri/src/bin")).filter((name) => name.endsWith(".rs"));
  const beside = ["crates", "vendored"].flatMap((folder) =>
    readdirSync(path.join(REPO, "src-tauri", folder)).map((name) => `src-tauri/${folder}/${name}/src`),
  );
  return [
    { src: "src-tauri/src", roots: ["lib.rs", ...bins.map((name) => `bin/${name}`)] },
    ...beside.filter((src) => existsSync(path.join(REPO, src, "lib.rs"))).map((src) => ({ src, roots: ["lib.rs"] })),
  ];
}

/** Every file the shipped source compiles in, as a path from the repository's top folder. */
function compiledInFiles(): string[] {
  const found = new Set<string>();
  for (const { src, roots } of crateRoots()) {
    for (const [file, text] of shippedRustFiles(path.join(REPO, src), roots)) {
      const rel = path.posix.join(src, file);
      const code = withoutComments(text);
      for (const [, named] of code.matchAll(/include_(?:str|bytes)!\s*\(\s*"([^"]+)"/g)) {
        found.add(path.posix.join(path.posix.dirname(rel), named));
      }
      const inCrate = /include_(?:str|bytes)!\s*\(\s*concat!\s*\(\s*env!\s*\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,\s*"([^"]+)"/g;
      for (const [, named] of code.matchAll(inCrate)) found.add(path.posix.join(path.posix.dirname(src), named));
    }
  }
  return [...found].sort();
}

/** The files outside `src-tauri` that the build script and its modules name. */
function buildScriptFiles(): string[] {
  const support = readdirSync(path.join(REPO, "src-tauri/build_support")).map((name) => `build_support/${name}`);
  const named = ["build.rs", ...support].flatMap((file) =>
    [...withoutComments(read(`src-tauri/${file}`)).matchAll(/"(\.\.\/[^"{}\s]+)"/g)].map((match) => match[1]),
  );
  return [...new Set(named)].map((rel) => path.posix.join("src-tauri", rel)).sort();
}

describe("what Containerfile.headless copies", () => {
  const copied = copiedPaths(read("Containerfile.headless"));
  const missing = (files: string[]) => files.filter((file) => !isCopied(copied, file));

  it("copies only what is in the repository", () => {
    expect(copied.length).toBeGreaterThan(10);
    expect(copied.filter((from) => !existsSync(path.join(REPO, from)))).toEqual([]);
  });

  it("holds the file of every target Cargo.toml names", () => {
    const targets = targetFiles(read("src-tauri/Cargo.toml"));
    expect(targets.length).toBeGreaterThan(30);
    expect(targets.filter((file) => !existsSync(path.join(REPO, file)))).toEqual([]);
    expect(missing(targets)).toEqual([]);
  });

  it("holds every file the shipped source compiles in", () => {
    const files = compiledInFiles();
    // Seen to read both Waylode's own source and a crate beside it.
    expect(files).toEqual(
      expect.arrayContaining(["contracts/verdict.schema.json", "src-tauri/protocols/devmap/tools.v1.json"]),
    );
    expect(missing(files)).toEqual([]);
  }, WHOLE_SOURCE_MS);

  it("holds every file the build script reads from outside src-tauri", () => {
    const files = buildScriptFiles();
    expect(files).toContain("sidecar-pins.json");
    expect(missing(files)).toEqual([]);
  });

  it("notices a folder that is not copied", () => {
    const without = copied.filter((from) => from !== "sidecar-pins.json");
    expect(isCopied(without, "sidecar-pins.json")).toBe(false);
    expect(isCopied(["src-tauri/src"], "src-tauri/src-other/a.rs")).toBe(false);
  });
});
