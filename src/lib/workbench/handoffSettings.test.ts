import { describe, expect, it } from "vitest";
import {
  defaultHandoff,
  isAgentProvider,
  isRunKind,
  reconcileHandoff,
  RUN_START_FAILED_LABEL,
  runStateLabel,
  sanitizeHandoff,
} from "./handoffSettings";

describe("workbench handoffSettings", () => {
  it("returns expected defaults and validates providers and run kinds", () => {
    expect(defaultHandoff()).toEqual({
      provider: "claude",
      kind: "external_terminal",
      permission: "ask",
    });
    expect(isAgentProvider("claude")).toBe(true);
    expect(isAgentProvider("unknown-provider")).toBe(false);
    expect(isRunKind("external_terminal")).toBe(true);
    expect(isRunKind("managed")).toBe(true);
    expect(isRunKind("other")).toBe(false);
  });

  it("sanitizes persisted handoff settings and strips bypass/unsupported managed modes", () => {
    expect(sanitizeHandoff(null)).toEqual(defaultHandoff());
    expect(
      sanitizeHandoff({
        provider: "claude",
        kind: "managed",
        permission: "ask",
        keepWarm: true,
      }),
    ).toEqual({
      provider: "claude",
      kind: "managed",
      permission: "ask",
      keepWarm: true,
    });
    expect(
      sanitizeHandoff({
        provider: "claude",
        kind: "managed",
        permission: "bypass",
        keepWarm: false,
      }).permission,
    ).toBe("ask");
  });

  it("reconciles managed keepWarm flags", () => {
    expect(
      reconcileHandoff({
        provider: "claude",
        kind: "managed",
        permission: "ask",
        keepWarm: true,
      }),
    ).toEqual({
      provider: "claude",
      kind: "managed",
      permission: "ask",
      keepWarm: true,
    });
    expect(
      reconcileHandoff({
        provider: "claude",
        kind: "external_terminal",
        permission: "ask",
        keepWarm: true,
      }),
    ).toEqual({
      provider: "claude",
      kind: "external_terminal",
      permission: "ask",
    });
  });

  it("maps every run state to a human-readable label", () => {
    expect(runStateLabel("prepared")).toBe("Prepared");
    expect(runStateLabel("starting")).toBe("Starting");
    expect(runStateLabel("running")).toBe("Running");
    expect(runStateLabel("exited")).toBe("Exited");
    expect(runStateLabel("failed")).toBe(RUN_START_FAILED_LABEL);
    expect(runStateLabel("cancelled")).toBe("Canceled");
    expect(runStateLabel("unresolved")).toBe("Unresolved");
    expect(runStateLabel("custom_state")).toBe("custom_state");
  });
});
