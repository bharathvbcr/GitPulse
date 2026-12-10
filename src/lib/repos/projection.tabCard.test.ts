import { describe, expect, it } from "vitest";
import { createSession, project } from "./projection";
import { EMPTY_SESSION_SUMMARY } from "./sessionSummary";
import type { InternalState } from "./storeTypes";

// The tab hover card reads ahead/behind and the last fetch from the hovered
// tab's own session summary, so any tab that has been read answers for itself
// and one that has not says so (undefined / null), without retaining heavy
// branch arrays on background tabs.

function stateWith(sessions: ReturnType<typeof createSession>[], activeId: string): InternalState {
  return {
    workspace: {
      tabs: sessions.map((session) => ({ id: session.id, path: session.path, pinned: false })),
      activeId,
      recents: [],
      lastClosed: [],
    },
    sessions: Object.fromEntries(sessions.map((session) => [session.id, session])),
    activePayload: null,
    workspaceError: null,
  };
}

describe("a tab's own sync and last fetch", () => {
  it("projects them for a background tab that has been read", () => {
    const active = createSession(
      { id: "a", path: "/code/a", pinned: false },
      { hasHydrated: true, currentBranch: "main", summary: { ...EMPTY_SESSION_SUMMARY, sync: { ahead: 0, behind: 0 } } },
    );
    const background = createSession(
      { id: "b", path: "/code/b", pinned: false },
      {
        hasHydrated: true,
        currentBranch: "dev",
        summary: { ...EMPTY_SESSION_SUMMARY, sync: { ahead: 3, behind: 1 } },
        fetchedAt: 1_700_000_000_000,
      },
    );
    const state = project(stateWith([active, background], "a"), { caseInsensitive: false });
    const row = state.openTabs.find((tab) => tab.id === "b");
    expect(row?.isActive).toBe(false);
    expect(row?.sync).toEqual({ ahead: 3, behind: 1 });
    expect(row?.fetchedAt).toBe(1_700_000_000_000);
  });

  it("says unread, not clean, for a tab that has not been read", () => {
    const active = createSession({ id: "a", path: "/code/a", pinned: false }, { hasHydrated: true });
    const parked = createSession({ id: "p", path: "/code/p", pinned: false }, { hasHydrated: false });
    const state = project(stateWith([active, parked], "a"), { caseInsensitive: false });
    const row = state.openTabs.find((tab) => tab.id === "p");
    expect(row?.sync).toBeNull();
    expect(row?.fetchedAt).toBeUndefined();
  });

  it("keeps a recorded absence of fetch distinct from unread", () => {
    const read = createSession(
      { id: "a", path: "/code/a", pinned: false },
      { hasHydrated: true, fetchedAt: null, currentBranch: "main", summary: { ...EMPTY_SESSION_SUMMARY, sync: { ahead: 0, behind: 0 } } },
    );
    const row = project(stateWith([read], "a"), { caseInsensitive: false }).openTabs[0];
    expect(row.fetchedAt).toBeNull();
    expect(row.sync).toEqual({ ahead: 0, behind: 0 });
  });
});
