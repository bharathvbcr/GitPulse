// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  state: { openTabs: [{ id: "t1", path: "/work/repo" }], activeTabId: "t1" },
  selectFilePath: vi.fn(),
  setActiveTab: vi.fn(),
}));

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe(run: (value: unknown) => void) {
      run(store.state);
      return () => {};
    },
    selectFilePath: store.selectFilePath,
    setActiveTab: store.setActiveTab,
  },
}));
vi.mock("./explorerFolder", () => ({ resolvePathTarget: vi.fn() }));

import { openFileFromNote, openLinkFromNote, probeReadsNameAsWritten } from "./openNoteFile";
import { clearReveal, consumeReveal } from "./revealRequests";

const note = { repoPath: "/work/repo", path: "docs/README.md" };

describe("openLinkFromNote", () => {
  beforeEach(() => {
    store.selectFilePath.mockClear();
    store.setActiveTab.mockClear();
    clearReveal();
  });

  /** `[docs](docs)` was handed to a viewer as a file and replaced the note with a read error. */
  it("answers a link to a folder where it was clicked, and opens nothing", async () => {
    const host = vi.fn();
    const probe = vi.fn(async () => ({ exists: true, targetKind: "directory" }));
    expect(await openLinkFromNote(note, { path: "docs", fragment: null }, host, probe)).toBe(
      "docs is a folder; Waylode opens files.",
    );
    expect(probe).toHaveBeenCalledWith("docs", "/work/repo");
    expect(host).not.toHaveBeenCalled();
    expect(store.selectFilePath).not.toHaveBeenCalled();
  });

  it("answers a link to a file that is not there, and opens nothing", async () => {
    const host = vi.fn();
    const probe = vi.fn(async () => ({ exists: false, targetKind: "missing" }));
    expect(await openLinkFromNote(note, { path: "old/guide.md", fragment: null }, host, probe)).toBe(
      "old/guide.md isn't in this repository.",
    );
    expect(host).not.toHaveBeenCalled();
  });

  it("opens a file that is there, in the host, with the line the link named", async () => {
    const host = vi.fn();
    const probe = vi.fn(async () => ({ exists: true, targetKind: "file" }));
    expect(await openLinkFromNote(note, { path: "src/main.rs", fragment: null, line: 10, column: null }, host, probe)).toBeNull();
    expect(host).toHaveBeenCalledWith("src/main.rs", 10, null);
  });

  it("a probe that could not run decides nothing: the file is opened and its own read reports", async () => {
    const host = vi.fn();
    const probe = vi.fn(async () => {
      throw new Error("ipc down");
    });
    expect(await openLinkFromNote(note, { path: "docs/setup.md", fragment: null }, host, probe)).toBeNull();
    expect(host).toHaveBeenCalledWith("docs/setup.md", null, null);
  });

  /** The file opened after the wait whatever had happened meanwhile: only the notice was held back. */
  it("opens nothing and says nothing once the click is no longer the reader's latest", async () => {
    const host = vi.fn();
    let latest = true;
    const answers: Array<(found: { exists: boolean; targetKind: string }) => void> = [];
    const probe = vi.fn(() => new Promise<{ exists: boolean; targetKind: string }>((resolve) => answers.push(resolve)));

    const first = openLinkFromNote(note, { path: "a.md", fragment: null }, host, probe, () => latest);
    // The note on screen changed, or another link was clicked, before the answer.
    latest = false;
    answers[0]({ exists: true, targetKind: "file" });
    expect(await first).toBeNull();
    expect(host).not.toHaveBeenCalled();

    const missing = openLinkFromNote(note, { path: "gone.md", fragment: null }, host, probe, () => false);
    answers[1]({ exists: false, targetKind: "missing" });
    expect(await missing).toBeNull();

    latest = true;
    const second = openLinkFromNote(note, { path: "b.md", fragment: null }, host, probe, () => latest);
    answers[2]({ exists: true, targetKind: "file" });
    expect(await second).toBeNull();
    expect(host.mock.calls).toEqual([["b.md", null, null]]);
  });

  /**
   * The probe is the explorer's resolver for a pasted path, which reads more
   * than plain names. A link is looked up only as a name inside the repository.
   */
  it("never shows the probe a name it would read as a path outside the repository", async () => {
    const outside = ['"~/x"', "'~/x'", "~/x", "~", "~other/x", "/etc/hosts", "\\\\server\\share", "C:\\Users\\x", "c:/x", "file:///etc/hosts", "FILE://localhost/etc/hosts", "../sibling/a.md", "docs/../../a.md", "docs\\..\\..\\a.md", " a.md", "a.md ", 'a.md"', ""];
    for (const path of outside) {
      expect(probeReadsNameAsWritten(path), path).toBe(false);
      const host = vi.fn();
      const probe = vi.fn(async () => ({ exists: false, targetKind: "missing" }));
      // Opened by the read that is confined to the repository, which reports for itself.
      expect(await openLinkFromNote(note, { path, fragment: null }, host, probe), path).toBeNull();
      expect(probe, path).not.toHaveBeenCalled();
      expect(host, path).toHaveBeenCalledWith(path, null, null);
    }
    for (const path of ["docs/guide.md", "a.md", "src/lib/~scratch.ts", "notes/it's.md", "docs/a..b.md", ".github/x.yml", "dir with space/a.md"]) {
      expect(probeReadsNameAsWritten(path), path).toBe(true);
    }
  });
});

describe("openFileFromNote", () => {
  beforeEach(() => {
    store.selectFilePath.mockClear();
    store.setActiveTab.mockClear();
    clearReveal();
  });

  it("without a host, selects the file on the Code page and asks it for the line", () => {
    expect(openFileFromNote(note, { path: "src/main.rs", fragment: null, line: 10, column: 2 })).toBeNull();
    expect(store.selectFilePath).toHaveBeenCalledWith("src/main.rs");
    expect(store.setActiveTab).toHaveBeenCalledWith("code");
    // Unscoped: the Code page's viewer is the one that may collect it.
    expect(consumeReveal("src/main.rs", undefined, "terminal-file:1")).toBeNull();
    expect(consumeReveal("src/main.rs")).toMatchObject({ line: 10, column: 2 });
  });

  it("refuses a note of another checkout than the Code page's", () => {
    expect(openFileFromNote({ repoPath: "/work/other", path: "a.md" }, { path: "b.md", fragment: null })).toBe(
      "Switch to this note's repository to open its files.",
    );
    expect(store.selectFilePath).not.toHaveBeenCalled();
  });
});
