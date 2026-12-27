// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { readable } from "svelte/store";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import FileHistoryPanel from "./FileHistoryPanel.svelte";
import type { FileHistorySession, FileHistoryState } from "../../files/history/session";
import type { FileHistoryEntry } from "../../files/history/types";

const source = readFileSync(new URL("./FileHistoryPanel.svelte", import.meta.url), "utf8");
const entry = (id: string, extra: Partial<FileHistoryEntry> = {}): FileHistoryEntry => ({
  commit_id: id.repeat(40), author: "Ada", timestamp: 1_700_000_000, summary: `change ${id}`, path: "src/b.ts", previous_path: null, change: "modified", additions: 3, deletions: 1, ...extra,
});
const entries = [entry("a"), entry("b"), entry("c")];
const blob = { path: "src/b.ts", is_binary: false, is_image: false, mime: "", text: "one\ntwo\n", base64: null, invalid_utf8_bytes: 0 };

function draw(state: Partial<FileHistoryState>, props: Record<string, unknown> = {}) {
  const full: FileHistoryState = {
    status: "ready", error: null, entries, hasMore: false, loadingMore: false, moreError: null, staleError: null,
    selected: null, shown: null, view: "file", finding: false, note: null, ...state,
  };
  const session = { ...readable(full), loadMore: async () => {}, reload: async () => {} } as unknown as FileHistorySession;
  return render(FileHistoryPanel, {
    props: { session, repoPath: "/r", path: "src/b.ts", onOpenChanges: () => {}, onOpenCurrentLine: () => {}, onClose: () => {}, ...props },
  }).body;
}

describe("FileHistoryPanel", () => {
  it("compiles without warnings", () => {
    // Svelte 5.63 deprecated `{@const}` and `use:`, which the whole app uses, so those are not a fault of one file.
    expect(compile(source, { filename: "FileHistoryPanel.svelte" }).warnings.map((warning) => warning.code).filter((code) => !code.endsWith("_deprecated"))).toEqual([]);
  });

  it("keeps loading, failure and no commits apart", () => {
    expect(draw({ status: "loading", entries: [] })).toContain("Reading this file's history…");
    const failed = draw({ status: "error", entries: [], error: "git log failed" });
    expect(failed).toContain("Couldn't read this file's history: git log failed");
    expect(failed).toContain("Try again");
    expect(failed).not.toContain("No commits have changed");
    expect(draw({ entries: [] })).toContain("No commits have changed this file yet.");
    expect(draw({ staleError: "locked" })).toContain("may be out of date: locked");
  });

  it("says that more commits exist past the loaded ones", () => {
    expect(draw({ hasMore: true })).toMatch(/3\+\s+commits changed this file/);
    expect(draw({})).toMatch(/3\s+commits changed this file/);
    expect(source).toContain("Older ones are not searched.");
  });

  it("names the version on screen, that it is old and read-only, and the way back", () => {
    const body = draw({ selected: entries[2], shown: { entry: entries[2], blob: blob as never, error: null }, hasMore: true });
    expect(body).toContain("Version 3 of 3+");
    expect(body).toContain("Old version, read-only");
    expect(body).toContain("ccccccc");
    expect(body).toContain("Back to current");
    expect(body).toContain('aria-readonly="true"');
    expect(body).not.toMatch(/>\s*Save\s*</);
    expect(draw({})).toContain("Current file");
  });

  it("keeps the last version under its own name while the next one is read", () => {
    const body = draw({ selected: entries[1], shown: { entry: entries[2], blob: blob as never, error: null } });
    expect(body).toContain("Opening version 2 of 3…");
    expect(body).toContain(`data-file-version="${entries[2].commit_id}"`);
  });

  it("states a version that could not be read, and one the commit deleted", () => {
    expect(draw({ selected: entries[0], shown: { entry: entries[0], blob: null, error: "bad object" } })).toContain("bad object");
    const gone = entry("d", { change: "deleted" });
    expect(draw({ selected: gone, shown: { entry: gone, blob: null, error: null } })).toContain("This commit deleted the file");
  });

  it("has nothing that can write over an old version", () => {
    const viewer = source.slice(source.indexOf("<MediaViewer"), source.indexOf("/>", source.indexOf("onOpenRevision=")));
    expect(viewer).toMatch(/^\s*readOnly$/m);
    expect(viewer).toContain('throw new Error("An old version is read-only")');
    for (const prop of ["draftContent", "onDraftChange", "onRequestDiscard", "onSendSelectionToAgent"]) expect(viewer).not.toContain(prop);
    expect(viewer).toContain("revision={shown.entry.commit_id}");
    expect(viewer).toContain("previousRevision={before?.revision ?? null}");
    expect(viewer).toContain("previousPath={before?.path ?? null}");
  });

  it("docks beside the editor, or below it when narrow", () => {
    expect(draw({})).toContain('data-docked="beside"');
    expect(draw({}, { narrow: true })).toContain('data-docked="below"');
  });

  // Moved here from the History menu, whose commits these were.
  it("exposes a per-commit restore action wired through restoreFileFromCommitAction", () => {
    expect(source).toContain('import { restoreFileFromCommitAction } from "../../branches/commitActions"');
    expect(source).toContain("function restoreAt(commitId: string)");
    expect(source).toContain("restoreFileFromCommitAction(commitId, path, false)");
    expect(source).toContain('label: "Restore file at this commit"');
    // Under another name it would write the old file beside this one.
    expect(source).toContain("disabled: gone || renamed");
    expect(source).toContain("data-file-history-actions={entry.commit_id}");
  });

  it("opens a commit's change of this file on the History page, under the name it had", () => {
    expect(source).toContain("repoStore.selectCommitFileDiff(entry.commit_id, entry.path)");
  });

  it("preserves keyboard arrow navigation across commit rows, as one tab stop", () => {
    expect(source).toContain("data-file-history-commit={entry.commit_id}");
    for (const key of ["ArrowDown", "ArrowUp", "Home", "End"]) expect(source).toContain(key);
    expect(source).toContain("tabindex={row.key === cursorKey ? 0 : -1}");
  });
});
