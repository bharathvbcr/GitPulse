// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  initialState,
  openAttachedChildTab,
  openTab,
  setTabAutoWake,
  setTabKickoffId,
  setTabPermissionMode,
  setTabResume,
  tabFor,
  type TabState,
} from "./tabs";

const SESSION = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";

function activeTab(state: TabState) {
  const tab = state.tabs.find((item) => item.id === state.activeId);
  if (!tab) throw new Error("no active tab");
  return tab;
}

describe("launch metadata set on a freshly opened tab", () => {
  it("arms auto-wake on one tab only and leaves the state alone for an unknown id", () => {
    const state = openTab(openTab(initialState(), "claude"), "codex");
    const id = state.activeId!;
    const armed = setTabAutoWake(state, id, true);
    expect(armed.tabs.find((t) => t.id === id)?.autoWake).toBe(true);
    expect(armed.tabs.filter((t) => t.id !== id).every((t) => t.autoWake === undefined)).toBe(true);
    expect(setTabAutoWake(armed, id, false).tabs.find((t) => t.id === id)?.autoWake).toBe(false);
    expect(setTabAutoWake(state, "missing", true)).toBe(state);
  });

  it("records the requested permission mode on one tab and ignores an unknown id", () => {
    const state = openTab(initialState(), "claude");
    const id = state.activeId!;
    expect(setTabPermissionMode(state, id, "inspect").tabs.find((t) => t.id === id)?.permissionMode).toBe("inspect");
    expect(setTabPermissionMode(state, "missing", "inspect")).toBe(state);
    expect(setTabKickoffId(state, id, "kick_1").tabs.find((t) => t.id === id)?.kickoffId).toBe("kick_1");
    expect(setTabKickoffId(state, "missing", "kick_1")).toBe(state);
  });

  it("sets resume metadata with a cleaned launch name, and keeps a name the reader chose", () => {
    const state = openTab(initialState(), "claude");
    const id = state.activeId!;
    const resume = { sessionId: SESSION, mode: "edit" as const, ledgerRowId: "row-7" };
    const resumed = setTabResume(state, id, resume, "Fix\u0007 the importer");
    const tab = resumed.tabs.find((t) => t.id === id)!;
    expect(tab.resume).toEqual(resume);
    expect(tab.resume).not.toBe(resume);
    expect(tab.launchName).toBe("Fix the importer");
    expect(tab.name).toBe("Fix the importer");

    // Without a name only the resume record changes.
    const unnamed = setTabResume(state, id, resume);
    expect(unnamed.tabs.find((t) => t.id === id)?.launchName).toBeUndefined();

    // A tab the reader renamed keeps that name; the launch name is still recorded.
    const renamed: TabState = {
      ...state,
      tabs: state.tabs.map((t) => (t.id === id ? { ...t, name: "Mine", userNamed: true } : t)),
    };
    const kept = setTabResume(renamed, id, resume, "Launch name").tabs.find((t) => t.id === id)!;
    expect(kept.name).toBe("Mine");
    expect(kept.launchName).toBe("Launch name");

    expect(setTabResume(state, "missing", resume, "x")).toBe(state);
  });
});

describe("tabFor finds the tab already showing a resumed session", () => {
  it("matches a reopened ledger row by its row id, whatever session it carries", () => {
    const opened = openTab(initialState(), "claude");
    const id = opened.activeId!;
    const state = setTabResume(opened, id, { sessionId: SESSION, mode: null, ledgerRowId: "row-1" });
    const launch = { runId: "r", title: "t", resume: { sessionId: SESSION, mode: null, ledgerRowId: "row-1" } };
    expect(tabFor(state, launch)?.id).toBe(id);
    expect(tabFor(state, { ...launch, resume: { ...launch.resume, ledgerRowId: "row-2" } })).toBeUndefined();
  });

  it("matches a fork only to a fork of the same session in the same checkout", () => {
    const opened = openTab(initialState(), "claude");
    const id = opened.activeId!;
    const fork = { sessionId: SESSION, mode: null, fork: true };
    const state = setTabResume(opened, id, fork);
    expect(tabFor(state, { runId: "r", title: "t", resume: fork })?.id).toBe(id);
    expect(tabFor(state, { runId: "r", title: "t", resume: fork, checkout: "feature-x" })).toBeUndefined();
    // A plain resume of the same session is not the fork's tab.
    expect(tabFor(state, { runId: "r", title: "t", resume: { sessionId: SESSION, mode: null } })).toBeUndefined();
  });
});

describe("re-adopting an attached child tab", () => {
  it("records a parent session and alias learned after adoption without opening a second tab", () => {
    const first = openAttachedChildTab(initialState(), { sessionId: "term-5-child", focus: false });
    expect(first.opened).toBe(true);
    const again = openAttachedChildTab(first.state, {
      sessionId: "term-5-child",
      parentSessionId: " term-1-parent ",
      name: " reviewer ",
    });
    expect(again.opened).toBe(false);
    expect(again.id).toBe(first.id);
    expect(again.state.tabs).toHaveLength(first.state.tabs.length);
    const child = again.state.tabs.find((t) => t.id === first.id)!;
    expect(child.parentSessionId).toBe("term-1-parent");
    expect(child.childAlias).toBe("reviewer");
    // Nothing new to record hands back the same state.
    const same = openAttachedChildTab(again.state, { sessionId: "term-5-child", parentSessionId: "term-1-parent" });
    expect(same.state).toBe(again.state);
    expect(activeTab(again.state).id).toBe(activeTab(first.state).id);
  });
});

describe("a tab on a session whose output is already bound (a remote runner's)", () => {
  it("carries the session's acknowledgement beside its id, with the launcher and title it was given", () => {
    const spawned = { id: "term-runner-7", shell: "ssh", cwd: "/repo" };
    const opened = openAttachedChildTab(initialState(), {
      sessionId: spawned.id,
      spawned,
      launcher: "codex",
      title: "codex · Mac mini",
      focus: true,
    });
    expect(opened.opened).toBe(true);
    const tab = opened.state.tabs.find((t) => t.id === opened.id)!;
    expect(tab.attachSessionId).toBe("term-runner-7");
    expect(tab.attachSpawned).toEqual(spawned);
    expect(tab.launcher).toBe("codex");
    expect(tab.name).toBe("codex · Mac mini");
    expect(opened.state.activeId).toBe(opened.id);
    // An ordinary adoption has none: its tab attaches through the host.
    const plain = openAttachedChildTab(initialState(), { sessionId: "term-5-child" });
    expect(plain.state.tabs.find((t) => t.id === plain.id)!.attachSpawned).toBeUndefined();
  });
});
