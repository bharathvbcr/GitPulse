import { afterEach, describe, expect, it, vi } from "vitest";
import {
  clearLatchedHealthFocus,
  consumeLatchedHealthFocus,
  dispatchHealthFocus,
  HEALTH_FOCUS_EVENT,
  HEALTH_FOCUS_TTL_MS,
  isValidHealthSectionId,
  readHealthFocusEvent,
} from "./healthFocusEvent";
import { HEALTH_SECTION_IDS } from "./sections";

afterEach(() => {
  clearLatchedHealthFocus();
  vi.unstubAllGlobals();
});

describe("healthFocusEvent", () => {
  it("validates section IDs against HEALTH_SECTIONS", () => {
    for (const id of HEALTH_SECTION_IDS) {
      expect(isValidHealthSectionId(id)).toBe(true);
    }
    expect(isValidHealthSectionId("host-load")).toBe(true);
    expect(isValidHealthSectionId("terminal-incidents")).toBe(true);
    expect(isValidHealthSectionId("dependabot")).toBe(true);
    expect(isValidHealthSectionId("code-scanning")).toBe(true);
    expect(isValidHealthSectionId("not-a-section")).toBe(false);
    expect(isValidHealthSectionId("")).toBe(false);
    expect(isValidHealthSectionId(null)).toBe(false);
  });

  it("latches and dispatches a CustomEvent on window for valid sections", () => {
    const dispatched: Event[] = [];
    vi.stubGlobal("window", {
      dispatchEvent: (event: Event) => {
        dispatched.push(event);
        return true;
      },
    });

    const ok = dispatchHealthFocus("host-load", () => 1_000);
    expect(ok).toBe(true);
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0].type).toBe(HEALTH_FOCUS_EVENT);
    expect(readHealthFocusEvent(dispatched[0])).toEqual({ sectionId: "host-load" });

    // Draining before expiry returns the payload once and clears it.
    expect(consumeLatchedHealthFocus(() => 1_000 + HEALTH_FOCUS_TTL_MS - 1)).toEqual({
      sectionId: "host-load",
    });
    expect(consumeLatchedHealthFocus(() => 1_000 + HEALTH_FOCUS_TTL_MS - 1)).toBeNull();
  });

  it("ignores invalid section IDs without latching or dispatching", () => {
    const dispatchEvent = vi.fn(() => true);
    vi.stubGlobal("window", { dispatchEvent });

    expect(dispatchHealthFocus("unknown-section", () => 1_000)).toBe(false);
    expect(dispatchEvent).not.toHaveBeenCalled();
    expect(consumeLatchedHealthFocus(() => 1_000)).toBeNull();
  });

  it("expires latched payloads after 5000 ms", () => {
    expect(HEALTH_FOCUS_TTL_MS).toBe(5_000);
    expect(dispatchHealthFocus("terminal-incidents", () => 10_000)).toBe(true);
    expect(consumeLatchedHealthFocus(() => 15_000)).toBeNull();
    // Subsequent reads stay null even with an earlier clock.
    expect(consumeLatchedHealthFocus(() => 10_500)).toBeNull();
  });

  it("overwrites an older latched payload with the latest dispatch", () => {
    expect(dispatchHealthFocus("dependabot", () => 1_000)).toBe(true);
    expect(dispatchHealthFocus("code-scanning", () => 2_000)).toBe(true);
    expect(consumeLatchedHealthFocus(() => 2_500)).toEqual({ sectionId: "code-scanning" });
  });

  it("is safe during SSR when window is undefined", () => {
    vi.stubGlobal("window", undefined);
    expect(() => dispatchHealthFocus("dependabot", () => 1_000)).not.toThrow();
    expect(consumeLatchedHealthFocus(() => 1_500)).toEqual({ sectionId: "dependabot" });
  });

  it("rejects malformed CustomEvents in readHealthFocusEvent", () => {
    expect(readHealthFocusEvent(new CustomEvent(HEALTH_FOCUS_EVENT, { detail: null }))).toBeNull();
    expect(
      readHealthFocusEvent(new CustomEvent(HEALTH_FOCUS_EVENT, { detail: { sectionId: "bogus" } })),
    ).toBeNull();
    expect(
      readHealthFocusEvent(
        new CustomEvent(HEALTH_FOCUS_EVENT, { detail: { sectionId: "dependabot" } }),
      ),
    ).toEqual({ sectionId: "dependabot" });
  });
});
