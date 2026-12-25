// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { AUTOSTASH_KEPT } from "./pullOptions";

it("reads the sentence the backend writes", () => {
  const rust = readFileSync(new URL("../../../src-tauri/src/engine/git_writer.rs", import.meta.url), "utf8");
  const literal = /const AUTOSTASH_KEPT: &str =\s*"([^"]*)"/.exec(rust)?.[1];
  // A trailing backslash joins a Rust string literal to its next line, without the indent.
  expect(literal?.replace(/\\\r?\n\s*/g, "")).toBe(AUTOSTASH_KEPT);
});
