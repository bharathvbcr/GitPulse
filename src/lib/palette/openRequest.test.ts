import { describe, expect, it } from "vitest";
import {
  consumePaletteOpenSignal,
  normalizePaletteInitialQuery,
  readPaletteInitialQueryFromEvent,
} from "./openRequest";

describe("palette openRequest", () => {
  it("consumes initialQuery on first lazy mount and resets it on subsequent plain opens", () => {
    // Cold-start open with "@" (e.g. git.checkout_branch before CommandPalette mounted)
    const first = consumePaletteOpenSignal(1, 0, "@");
    expect(first).toEqual({ shouldOpen: true, servedSignal: 1, initialQuery: "@" });

    // Re-running the effect with the same signal does not reopen
    const duplicate = consumePaletteOpenSignal(1, first.servedSignal, "@");
    expect(duplicate).toEqual({ shouldOpen: false, servedSignal: 1, initialQuery: "" });

    // Subsequent plain open clears the previous "@" query
    const second = consumePaletteOpenSignal(2, first.servedSignal, "");
    expect(second).toEqual({ shouldOpen: true, servedSignal: 2, initialQuery: "" });

    // Missing/undefined initialQuery also normalizes to ""
    const third = consumePaletteOpenSignal(3, second.servedSignal, undefined);
    expect(third).toEqual({ shouldOpen: true, servedSignal: 3, initialQuery: "" });
  });

  it("reads string initialQuery from gitpulse:palette events and ignores invalid payloads", () => {
    const withBranchQuery = new CustomEvent("gitpulse:palette", { detail: { initialQuery: "@" } });
    expect(readPaletteInitialQueryFromEvent(withBranchQuery)).toBe("@");

    const plainEvent = new CustomEvent("gitpulse:palette");
    expect(readPaletteInitialQueryFromEvent(plainEvent)).toBe("");

    const badDetail = new CustomEvent("gitpulse:palette", { detail: { initialQuery: 42 } });
    expect(readPaletteInitialQueryFromEvent(badDetail)).toBe("");

    expect(readPaletteInitialQueryFromEvent(undefined)).toBe("");
    expect(normalizePaletteInitialQuery({ notAString: true })).toBe("");
    expect(normalizePaletteInitialQuery("#abc")).toBe("#abc");
  });
});
