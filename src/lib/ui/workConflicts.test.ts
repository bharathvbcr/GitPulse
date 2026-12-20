// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { repoStore } from "../stores/repoStore";
import {
  bumpConflictDraftProbe,
  conflictDraftProbe,
  conflictsFocusRequest,
  conflictsPanelOpen,
  conflictsProposalRequest,
  openConflictProposal,
  openConflicts,
  requestConflictsFocus,
  setConflictsPanelOpen,
  takeConflictsFocus,
  takeConflictsProposalRef,
  takeConflictsReveal,
} from "./workConflicts";

const lib = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (path: string) => readFileSync(join(lib, path), "utf8");

describe("the conflict editor's door", () => {
  beforeEach(() => {
    takeConflictsFocus();
    takeConflictsReveal();
    takeConflictsProposalRef();
    setConflictsPanelOpen(false);
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("lands on Overview and leaves both focus and reveal requests for the pane that mounts after", () => {
    const navigate = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    openConflicts();
    expect(navigate).toHaveBeenCalledWith("work", "overview");
    expect(get(conflictsFocusRequest)).toBe(true);
    expect(takeConflictsReveal()).toBe(true);
    expect(takeConflictsReveal()).toBe(false);
  });

  it("clears on read, so a later visit to Overview does not jump to the editor", () => {
    requestConflictsFocus();
    expect(takeConflictsReveal()).toBe(false);
    expect(takeConflictsFocus()).toBe(true);
    expect(takeConflictsFocus()).toBe(false);
    expect(get(conflictsFocusRequest)).toBe(false);
  });

  it("does not clobber a pending reveal when a passive tab focus request arrives", () => {
    requestConflictsFocus({ reveal: true });
    requestConflictsFocus();
    expect(get(conflictsFocusRequest)).toBe(true);
    expect(takeConflictsReveal()).toBe(true);
    expect(takeConflictsFocus()).toBe(true);
  });

  it("clears an orphaned reveal when a passive focus request arrives after focus was taken alone", () => {
    const navigate = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    openConflicts();
    expect(navigate).toHaveBeenCalledWith("work", "overview");
    expect(takeConflictsFocus()).toBe(true);
    // Passive tab focus request when `pending` is already false clears orphaned `pendingReveal`.
    requestConflictsFocus();
    expect(get(conflictsFocusRequest)).toBe(true);
    expect(takeConflictsReveal()).toBe(false);
    expect(takeConflictsFocus()).toBe(true);
  });

  it("bumps conflictDraftProbe to notify draft counters", () => {
    const before = get(conflictDraftProbe);
    bumpConflictDraftProbe();
    expect(get(conflictDraftProbe)).toBe(before + 1);
  });

  it("tracks whether the conflict editor panel is currently open", () => {
    expect(get(conflictsPanelOpen)).toBe(false);
    setConflictsPanelOpen(true);
    expect(get(conflictsPanelOpen)).toBe(true);
    setConflictsPanelOpen(false);
    expect(get(conflictsPanelOpen)).toBe(false);
  });

  it("is the only way the conflict doors navigate", () => {
    // A door that only switched sections did nothing for a reader already on
    // Overview, scrolled into the rows, and from another view the editor did
    // not exist yet when the switch returned.
    const doors = [
      "components/StatusBar.svelte",
      "components/WorkspaceView.svelte",
      "components/MergeBranchDialog.svelte",
      "components/WorkView.svelte",
      "palette/catalog.ts",
    ];
    for (const door of doors) {
      const source = read(door);
      expect(source, door).toMatch(/\bopenConflicts(\(\)|\})/);
      expect(source, door).not.toMatch(/set(ActiveTab|ViewSection)\("work", "overview"\)/);
    }
    // The native tray, status popover and its `3` key reach Overview through
    // App's setTab, which asks for the editor while a merge is stopped.
    expect(read("../App.svelte")).toMatch(/section === "overview" &&[\s\S]{0,200}requestConflictsFocus\(\);/);
  });

  it("is consumed by the pane that renders the editor, which takes it even when nothing is parked", () => {
    const pane = read("components/WorkOverviewPane.svelte");
    const effect = pane.slice(pane.indexOf("if (!$conflictsFocusRequest) return;"));
    expect(effect.indexOf("takeConflictsFocus();")).toBeGreaterThan(-1);
    expect(effect.indexOf("takeConflictsFocus();")).toBeLessThan(effect.indexOf("if (!showEditor) return;"));
    expect(pane).toMatch(/<section id=\{WORK_CONFLICTS_ID\} tabindex="-1"/);
  });

  it("carries a proposalRef through openConflictProposal and clears it once taken", () => {
    const navigate = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const ref = "refs/gitpulse/proposals/0123456789abcdef/deadbeef";
    openConflictProposal(ref);
    expect(navigate).toHaveBeenCalledWith("work", "overview");
    expect(get(conflictsFocusRequest)).toBe(true);
    expect(get(conflictsProposalRequest)).toBe(ref);
    expect(takeConflictsReveal()).toBe(true);
    // Passive focus request while pending must not clobber the proposal handoff.
    requestConflictsFocus();
    expect(get(conflictsProposalRequest)).toBe(ref);
    expect(takeConflictsProposalRef()).toBe(ref);
    expect(takeConflictsProposalRef()).toBeNull();
    expect(get(conflictsProposalRequest)).toBeNull();
  });

  it("ignores whatever a click handler passes to openConflicts", () => {
    vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    // Doors bind `onclick={openConflicts}`, so the DOM event arrives as the
    // first argument; it must never be read as a proposal handoff.
    const asHandler = openConflicts as unknown as (event: unknown) => void;
    asHandler({ type: "click", proposalRef: "refs/gitpulse/proposals/from-event" });
    expect(get(conflictsFocusRequest)).toBe(true);
    expect(get(conflictsProposalRequest)).toBeNull();
    expect(takeConflictsProposalRef()).toBeNull();
  });
});
