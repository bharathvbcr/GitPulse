import { describe, expect, it } from "vitest";
import { resolveHistoryPaneState } from "./paneState";

describe("resolveHistoryPaneState", () => {
  it("returns ready whenever rows are present, even if loading, error, or filter flags are set", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: null,
        rowCount: 3,
        hasActiveFilter: false,
      }),
    ).toEqual({ kind: "ready" });

    expect(
      resolveHistoryPaneState({
        isLoading: true,
        error: "network timeout",
        rowCount: 1,
        hasActiveFilter: true,
      }),
    ).toEqual({ kind: "ready" });
  });

  it("prioritizes loading over error, filtered-empty, and empty when rowCount is 0", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: true,
        error: "boom",
        rowCount: 0,
        hasActiveFilter: true,
      }),
    ).toEqual({ kind: "loading" });
  });

  it("prioritizes error over filtered-empty and empty when not loading and rowCount is 0", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: "git rev-list failed",
        rowCount: 0,
        hasActiveFilter: true,
      }),
    ).toEqual({ kind: "error", message: "git rev-list failed" });
  });

  it("ignores empty or whitespace-only error strings", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: "   ",
        rowCount: 0,
        hasActiveFilter: true,
      }),
    ).toEqual({ kind: "filtered-empty" });

    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: "",
        rowCount: 0,
        hasActiveFilter: false,
      }),
    ).toEqual({ kind: "empty" });
  });

  it("prioritizes filtered-empty over empty when filters are active and rowCount is 0", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: null,
        rowCount: 0,
        hasActiveFilter: true,
      }),
    ).toEqual({ kind: "filtered-empty" });
  });

  it("returns empty when not loading, no error, no active filter, and rowCount is 0", () => {
    expect(
      resolveHistoryPaneState({
        isLoading: false,
        error: null,
        rowCount: 0,
        hasActiveFilter: false,
      }),
    ).toEqual({ kind: "empty" });
  });
});
