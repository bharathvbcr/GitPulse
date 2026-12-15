import { describe, expect, it, vi } from "vitest";
import { createDerivedWorkTargets, dispatchDerivedWork } from "./derivedWork";

describe("dispatchDerivedWork", () => {
  it("dispatches all derived targets when no features are disabled", () => {
    const handlers = {
      metrics: vi.fn(),
      codeIndex: vi.fn(),
      docs: vi.fn(),
    };
    const targets = createDerivedWorkTargets(() => [], handlers);
    targets.metrics("/repo", null);
    targets.codeIndex("/repo");
    targets.docs("/repo");
    expect(handlers.metrics).toHaveBeenCalledWith("/repo", null);
    expect(handlers.codeIndex).toHaveBeenCalledWith("/repo");
    expect(handlers.docs).toHaveBeenCalledWith("/repo");
  });

  it("suppresses codeIndex and docs when section:code:map or view:code is disabled", () => {
    for (const off of ["section:code:map", "view:code"]) {
      const handlers = { metrics: vi.fn(), codeIndex: vi.fn(), docs: vi.fn() };
      expect(dispatchDerivedWork("codeIndex", "/repo", null, [off], handlers)).toBe(false);
      expect(dispatchDerivedWork("docs", "/repo", null, [off], handlers)).toBe(false);
      expect(dispatchDerivedWork("metrics", "/repo", null, [off], handlers)).toBe(true);
      expect(handlers.codeIndex).not.toHaveBeenCalled();
      expect(handlers.docs).not.toHaveBeenCalled();
      expect(handlers.metrics).toHaveBeenCalledOnce();
    }
  });

  it("suppresses metrics when view:insights or bg:metrics-refresh is disabled", () => {
    for (const off of ["view:insights", "bg:metrics-refresh"]) {
      const handlers = { metrics: vi.fn(), codeIndex: vi.fn(), docs: vi.fn() };
      expect(dispatchDerivedWork("metrics", "/repo", null, [off], handlers)).toBe(false);
      expect(dispatchDerivedWork("codeIndex", "/repo", null, [off], handlers)).toBe(true);
      expect(dispatchDerivedWork("docs", "/repo", null, [off], handlers)).toBe(true);
      expect(handlers.metrics).not.toHaveBeenCalled();
      expect(handlers.codeIndex).toHaveBeenCalledOnce();
      expect(handlers.docs).toHaveBeenCalledOnce();
    }
  });

  it("suppresses individual workers independently when their bg:* id is disabled", () => {
    const handlers = { metrics: vi.fn(), codeIndex: vi.fn(), docs: vi.fn() };
    expect(dispatchDerivedWork("docs", "/repo", null, ["bg:docs-live-refresh"], handlers)).toBe(false);
    expect(dispatchDerivedWork("codeIndex", "/repo", null, ["bg:docs-live-refresh"], handlers)).toBe(true);
    expect(handlers.docs).not.toHaveBeenCalled();
    expect(handlers.codeIndex).toHaveBeenCalledOnce();
  });
});
