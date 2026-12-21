// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";

const COMMANDS_DIR = new URL("../src-tauri/src/commands/", import.meta.url);

/**
 * Strips any trailing `#[cfg(test)] mod *tests` block from a single command
 * module file so concatenating modules never lets an early file's inline test
 * module truncate later files when callers cut at `#[cfg(test)] mod tests`.
 */
function stripModuleTests(source: string): string {
  const marker = source.search(
    /^#\[cfg\(test\)\]\s*\n(?:#\[[^\]]*\]\s*\n)*mod\s+\w*tests\b/m,
  );
  return marker === -1 ? source : source.slice(0, marker);
}

/**
 * The production source of the IPC command modules.
 *
 * `commands/` is a module tree (one file per command group, `mod.rs` holding
 * the shared helpers and re-exports), and the contract tests that read command
 * source must see all of it. Test-only files and each module's trailing
 * `#[cfg(test)] mod *tests` block are left out so a test body can never satisfy
 * a production assertion or truncate subsequent modules.
 */
export function readCommandsSource(): string {
  const groups = readdirSync(COMMANDS_DIR)
    .filter((name) => name.endsWith(".rs") && name !== "mod.rs")
    .filter((name) => name !== "tests.rs" && !name.endsWith("_tests.rs"))
    .sort();
  return [...groups, "mod.rs"]
    .map((name) => stripModuleTests(readFileSync(new URL(name, COMMANDS_DIR), "utf8")))
    .join("\n");
}
