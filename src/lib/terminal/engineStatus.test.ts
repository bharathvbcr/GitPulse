// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { countTerminal, describeTerminalEngines, noteEngineFallback, terminalEngineStatus } from "./engineStatus";

describe("terminal engine status", () => {
  it("counts each open terminal once, and says why Rust was given up", () => {
    expect(describeTerminalEngines(get(terminalEngineStatus))).toBeNull();
    const first = countTerminal("rust");
    const second = countTerminal("rust");
    expect(describeTerminalEngines(get(terminalEngineStatus))).toBe("Open now: 2 terminals on the Rust engine.");
    first();
    first();
    const third = countTerminal("xterm");
    noteEngineFallback("it did not answer for 15 seconds");
    expect(describeTerminalEngines(get(terminalEngineStatus))).toBe(
      "Open now: 1 terminal on the Rust engine, 1 terminal on the standard engine. The Rust engine was not used: it did not answer for 15 seconds.",
    );
    second();
    third();
    expect(get(terminalEngineStatus)).toMatchObject({ rust: 0, xterm: 0 });
  });
});
