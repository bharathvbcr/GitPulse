import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import {
  consumeTerminalDockFocus,
  requestTerminalDockFocus,
  terminalDockFocusRequest,
} from "./dockFocus";

describe("terminal dock focus request store", () => {
  it("does not consume initial zero token and consumes each explicit request once", () => {
    const initial = get(terminalDockFocusRequest);
    expect(consumeTerminalDockFocus(initial)).toBe(false);

    requestTerminalDockFocus();
    const first = get(terminalDockFocusRequest);
    expect(first).toBe(initial + 1);
    expect(consumeTerminalDockFocus(first)).toBe(true);
    expect(consumeTerminalDockFocus(first)).toBe(false);

    requestTerminalDockFocus();
    const second = get(terminalDockFocusRequest);
    expect(second).toBe(first + 1);
    expect(consumeTerminalDockFocus(second)).toBe(true);
    expect(consumeTerminalDockFocus(first)).toBe(false);
  });
});
