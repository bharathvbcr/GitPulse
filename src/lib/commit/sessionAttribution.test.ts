// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  resolveCommitSession,
  sessionDisplayLabel,
  sessionsForCheckout,
} from "./sessionAttribution";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

function makeSession(overrides: Partial<TerminalSessionRecord>): TerminalSessionRecord {
  return {
    key: overrides.key ?? "term-1",
    repoPath: overrides.repoPath ?? "/repo/app",
    label: overrides.label ?? "Claude",
    launcher: overrides.launcher ?? "claude",
    status: overrides.status ?? "running",
    sessionId: overrides.sessionId ?? "sess-1",
    close: async () => {},
    ...overrides,
  };
}

describe("sessionAttribution", () => {
  it("defaults to the sole running session for the checkout", () => {
    const records = [
      makeSession({ key: "k1", sessionId: "sess-a", label: "Claude", title: "fix auth" }),
      makeSession({ key: "k2", repoPath: "/repo/other", sessionId: "sess-other" }),
    ];
    const resolved = resolveCommitSession("auto", records, "/repo/app");
    expect(resolved.ambiguous).toBe(false);
    expect(resolved.candidates).toHaveLength(1);
    expect(resolved.context).toEqual({
      sessionId: "sess-a",
      actorKind: "claude",
      summary: "fix auth",
    });
  });

  it("picks the uniquely focused active session when multiple sessions run in one checkout", () => {
    const records = [
      makeSession({ key: "k1", sessionId: "sess-a", label: "Claude", isActive: false }),
      makeSession({ key: "k2", sessionId: "sess-b", label: "Codex", launcher: "codex", isActive: true, title: "refactor" }),
    ];
    const resolved = resolveCommitSession("auto", records, "/repo/app");
    expect(resolved.ambiguous).toBe(false);
    expect(resolved.context).toEqual({
      sessionId: "sess-b",
      actorKind: "codex",
      summary: "refactor",
    });
  });

  it("returns unattributed and marks ambiguous when multiple sessions run with no unique focus", () => {
    const records = [
      makeSession({ key: "k1", sessionId: "sess-a", label: "Claude", isActive: false }),
      makeSession({ key: "k2", sessionId: "sess-b", label: "Codex", launcher: "codex", isActive: false }),
    ];
    const resolved = resolveCommitSession("auto", records, "/repo/app");
    expect(resolved.ambiguous).toBe(true);
    expect(resolved.context).toBeNull();
    expect(resolved.selectedSession).toBeNull();
    expect(resolved.candidates).toHaveLength(2);
  });

  it("honors explicit session selection and explicit unattributed override", () => {
    const records = [
      makeSession({ key: "k1", sessionId: "sess-a", label: "Claude", isActive: true }),
      makeSession({ key: "k2", sessionId: "sess-b", label: "Codex", launcher: "codex", isActive: false }),
    ];

    const switched = resolveCommitSession("sess-b", records, "/repo/app");
    expect(switched.ambiguous).toBe(false);
    expect(switched.context).toEqual({
      sessionId: "sess-b",
      actorKind: "codex",
      summary: "Codex",
    });

    const unattributed = resolveCommitSession("unattributed", records, "/repo/app");
    expect(unattributed.ambiguous).toBe(false);
    expect(unattributed.context).toBeNull();
    expect(unattributed.selectedSession).toBeNull();
  });

  it("matches hosted sessions by checkout path and formats display labels", () => {
    const hosted = makeSession({
      key: "k-host",
      repoPath: "/repo/main",
      checkout: "/repo/wt-feature",
      sessionId: "sess-wt",
      label: "Claude",
      title: "worktree task",
    });
    expect(sessionsForCheckout([hosted], "/repo/wt-feature")).toHaveLength(1);
    expect(sessionDisplayLabel(hosted)).toBe("Claude · worktree task");
  });
});
