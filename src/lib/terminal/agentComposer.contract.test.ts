// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { COMPOSER_MAX_BYTES, COMPOSER_PASTE_SETTLE_MS } from "./agentComposer";

/**
 * The prompt box and the orchestrator's `terminal_send` deliver to the same
 * agents: one settle between paste and Return, one size ceiling.
 */
const orchestrate = readFileSync(resolve(__dirname, "../../../src-tauri/src/terminal/orchestrate.rs"), "utf8");

function rustConst(name: string): string {
  const match = new RegExp(`pub const ${name}: (?:u64|usize) = ([^;]+);`).exec(orchestrate);
  if (!match) throw new Error(`${name} is not in orchestrate.rs`);
  return match[1].trim();
}

function evaluate(expression: string): number {
  if (!/^[0-9_ *]+$/.test(expression)) throw new Error(`unexpected constant expression: ${expression}`);
  return expression.replace(/_/g, "").split("*").reduce((product, factor) => product * Number(factor.trim()), 1);
}

describe("agent composer constants match the orchestrator", () => {
  it("settles as long as terminal_send between paste and Return", () => {
    expect(COMPOSER_PASTE_SETTLE_MS).toBe(evaluate(rustConst("DEFAULT_PASTE_SETTLE_MS")));
  });

  it("caps a prompt at terminal_send's ceiling", () => {
    expect(COMPOSER_MAX_BYTES).toBe(evaluate(rustConst("MAX_SEND_BYTES")));
  });
});
