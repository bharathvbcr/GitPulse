// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SOURCE = fileURLToPath(new URL("../src-tauri/src", import.meta.url));
const files = readdirSync(SOURCE, { recursive: true, encoding: "utf8" }).filter((file) => file.endsWith(".rs") && !file.endsWith("_tests.rs"));
/** A file without its test module, so a test's own calls are not callers. */
const shipped = (file: string) => readFileSync(path.join(SOURCE, file), "utf8").split(/\n#\[cfg\((?:all\()?test\b[^\n]*\]\n(?:#\[[^\n]*\]\n)*mod /)[0];
const callersOf = (name: string) => files.filter((file) => new RegExp(`(?<!fn )\\b${name}\\(`).test(shipped(file))).map((file) => file.replaceAll("\\", "/"));

describe("who can record the answer about automatic verification", () => {
  it("is one desktop command, and no other code", () => {
    expect(files.length).toBeGreaterThan(100);
    expect(callersOf("set_auto_verify")).toEqual(["commands/app.rs"]);
  });

  it("sends a task to be checked from one place", () => {
    const named = files.filter((file) => shipped(file).includes('.call_worker(worker, "work.verify.task"'));
    expect(named.map((file) => file.replaceAll("\\", "/"))).toEqual(["workbench.rs"]);
    expect(files.filter((file) => /worker_call_current\("work\.verify\.task"/.test(shipped(file)))).toEqual([]);
  });
});

describe("the refusals a wave does not wait out", () => {
  it("are spelled as the host spells them", () => {
    const rust = shipped("workbench/auto_verify.rs");
    const host = ["NOT_INSTALLED", "OUTDATED", "UNPINNED_LOCAL"].map((name) => new RegExp(`const ${name}: &str =\\s*"([^"]+)";`).exec(rust)?.[1]);
    const wave = readFileSync(new URL("../src/lib/workbench/waveHost.ts", import.meta.url), "utf8");
    const listed = /const CANNOT_WAIT[^\[]*\[([\s\S]*?)\]\);/.exec(wave)?.[1] ?? "";
    expect([...listed.matchAll(/"([^"]+)"/g)].map((match) => match[1])).toEqual(host);
  });
});
