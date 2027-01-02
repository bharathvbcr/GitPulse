// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { COMMIT_FILTER_VIEW } from "../views/commitFilter";
import { VIEW_REGISTRY } from "../views/viewRegistry";
import { FIXED_SHORTCUT_CATALOG } from "../keyboard/keymap";
import { keymapStore } from "../stores/keymapStore";
import { render } from "svelte/server";
import ShortcutsModal from "./ShortcutsModal.svelte";

describe("ShortcutsModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: false } });
    expect(body).not.toContain('role="dialog"');
  });

  it("renders modal dialog with shortcut categories and keycaps when open", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-label="Keyboard shortcuts"');
    expect(body).toContain("Workspace");
    expect(body).toContain("Navigation");
    expect(body).toContain("Open Command Palette");
  });

  it("documents the same Open, Clone, and Work accelerators the native menu binds", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Open Repository…");
    expect(body).toContain("Clone repository…");
    expect(body).toContain("Open Work");
    expect(body).toContain("F10");
    // Native File menu binds CmdOrCtrl+O and CmdOrCtrl+Shift+O; the sheet
    // used to list only ⌘T, so asking for help hid the chords the menu uses.
    expect(body).toContain("O");
  });

  it("documents where commit search actually lands, not where it used to", () => {
    // The sheet said "switches to Graph" long after Graph stopped being a
    // view; COMMIT_FILTER_VIEW is the fact, so assert against that rather
    // than against a second hand-written copy of it.
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Search commits");
    const label = VIEW_REGISTRY[COMMIT_FILTER_VIEW].label;
    expect(body).toContain(`switches to ${label}`);
  });

  it("names the views ⌘-digit actually reaches", () => {
    // The sheet listed nine retired views — "Files, Graph, Diff, Resolve,
    // Blame, Stack, GitHub, Coverage, Health" — long after the consolidation
    // left three digits bound to three views.
    // The list is derived from the registry now rather than written out, so
    // each view is named beside the digit that actually reaches it — a prose
    // list could go stale again; a per-row mapping cannot.
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Open Code");
    expect(body).toContain("Open History");
    expect(body).toContain("Open Insights");
    expect(body).not.toContain("Resolve, Blame, Stack");
    expect(body).not.toContain("⌘1–9");
  });

  it("gives the plain command digits to repository tabs and the views their own chord", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Jump to a repository tab; 9 is the last one");
    // The old binding, Ctrl+Alt+digit, is AltGr on many layouts and is gone.
    expect(body).not.toMatch(/<kbd[^>]*>Alt<\/kbd>\s*<kbd[^>]*>1–9<\/kbd>/);
    const source = readFileSync(new URL("./ShortcutsModal.svelte", import.meta.url), "utf8");
    expect(source).not.toContain('"Ctrl", "Alt", "1–9"');
    expect(source).toContain('{ keys: ["⌘", "1–9"], description: "Jump to a repository tab; 9 is the last one" }');
  });

  it("documents the diff's own chords, which have no menu entry to find them by", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Find in this diff");
    expect(body).toContain("Previous / next block of changes");
    expect(body).toContain("Previous / next file in this change");
    expect(body).toContain("F3");
  });

  it("includes the terminal chords that used to live on the dock", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Terminal");
    expect(body).toContain("New shell in the directory of the shell beside it");
    expect(body).toContain("Find in the terminal");
    expect(body).toContain("Close session");
  });

  it("documents how to reorder repository tabs from the keyboard", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Move the focused repository tab left or right");
  });

  it("documents native menu accelerators, every palette mode, Tasks Board, and Fleet shortcuts", () => {
    const { body } = render(ShortcutsModal, { props: { isOpen: true } });
    expect(body).toContain("Reopen closed repository tab");
    expect(body).toContain("Open Settings");
    expect(body).toContain("Toggle dark / light appearance");
    expect(body).toContain("Fetch remotes");
    expect(body).toContain("Pull from remote");
    expect(body).toContain("Push to remote");
    expect(body).toContain("Tasks Board");
    expect(body).toContain("Fleet");
    expect(body).toContain("::");
    expect(body).toContain("Repositories — Switch tabs or open a recent repository");
    expect(body).toContain("Symbols — Search");
    expect(body).toContain("Files — File name or path");
  });

  describe("Fixed badges and live keymapStore updates", () => {
    afterEach(() => {
      keymapStore.resetToDefaults();
    });

    it("renders Fixed badges for FIXED_SHORTCUT_CATALOG entries", () => {
      const { body } = render(ShortcutsModal, { props: { isOpen: true } });
      expect(body).toContain("System &amp; Fixed");
      expect(body).toContain("data-fixed-shortcut");
      for (const entry of FIXED_SHORTCUT_CATALOG) {
        expect(body, entry.id).toContain(entry.label);
        expect(body, entry.id).toContain(`Fixed · ${entry.reason}`);
      }
    });

    it("reflects live rebinds and unbinds for newly catalogued File, View, Repository, and Diff actions", () => {
      keymapStore.rebindAction("global", "appearance.toggle_theme", "CmdOrCtrl+Alt+T");
      keymapStore.unbindAction("global", "repo.reopen_tab");
      keymapStore.rebindAction("diff", "diff.find", "CmdOrCtrl+Alt+F");

      const { body } = render(ShortcutsModal, { props: { isOpen: true } });
      expect(body).toContain("Unbound");
      expect(body).toContain("Toggle dark / light appearance");
      expect(body).toContain("Find in this diff");
    });

    it("wires Reset all to resetKeymapWithUndo instead of a direct unrecoverable reset", () => {
      const source = readFileSync(new URL("./ShortcutsModal.svelte", import.meta.url), "utf8");
      expect(source).toContain("resetKeymapWithUndo()");
      expect(source).not.toContain("keymapStore.resetToDefaults()");
    });

    it("renders live catalog sections and supports rebinding/unbinding across all six view panels", () => {
      const initial = render(ShortcutsModal, { props: { isOpen: true } }).body;
      expect(initial).toContain("Code editor");
      expect(initial).toContain("Tasks Board");
      expect(initial).toContain("Conflict Editor");
      expect(initial).toContain("GitHub &amp; Pull Requests");
      expect(initial).toContain("Manvi");
      expect(initial).toContain("Show or hide the file explorer sidebar");
      expect(initial).toContain("Save resolved conflict file");
      expect(initial).toContain("Focus pull request filter input");
      expect(initial).toContain("Find in the active Manvi conversation");
      expect(initial).toContain("Focus next thread in the Manvi rail");

      keymapStore.rebindAction("view:code", "code.toggle_explorer", "CmdOrCtrl+Alt+E");
      keymapStore.rebindAction("tasks", "tasks.create", "c");
      keymapStore.rebindAction("view:conflicts", "conflicts.save", "CmdOrCtrl+Alt+S");
      keymapStore.unbindAction("view:github", "github.next_pr");
      keymapStore.rebindAction("view:mavi", "mavi.rail_next_thread", "n");

      const updated = render(ShortcutsModal, { props: { isOpen: true } }).body;
      expect(updated).toContain("Unbound");
      expect(updated).toContain("Toggle file explorer");
      expect(updated).toContain("Create new task");
      expect(updated).toContain("Save resolved conflicts");
      expect(updated).toContain("Next thread in rail");
    });
  });
});
