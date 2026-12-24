// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { countTerminal, describeTerminalEngines, engineSwitchNote, noteEngineFallback, terminalEngineStatus, withTerminalEngineSection } from "./engineStatus";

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

  it("tells the person what a switch may have lost, and nothing when it lost nothing", () => {
    expect(engineSwitchNote({ why: "asked", typed: 0, pastes: 0 })).toBeNull();
    expect(engineSwitchNote({ why: "asked", typed: 1, pastes: 0 })).toBe("1 keystroke may not have reached the program, and wasn't sent again.");
    expect(engineSwitchNote({ why: "stopped", typed: 3, pastes: 1 })).toMatch(/engine stopped.*3 keystrokes and 1 paste may not have reached the program, and weren't sent again\.$/);
    expect(engineSwitchNote({ why: "never ran", typed: 0, pastes: 0 })).toBe("The terminal engine didn't start, so this terminal uses the standard one.");
  });

  it("is in the diagnostics report, with secrets in a reason taken out", () => {
    expect(withTerminalEngineSection("report", { rust: 0, xterm: 0, fallback: null })).toBe("report\n\nTerminal engine\n  No terminal is open.");
    const token = `ghp_${"a1B2".repeat(9)}`;
    const report = withTerminalEngineSection("report", { rust: 1, xterm: 0, fallback: `it stopped at ${token}` });
    expect(report).toContain("1 terminal on the Rust engine");
    expect(report).toContain("it stopped at");
    expect(report).not.toContain(token);
  });
});
