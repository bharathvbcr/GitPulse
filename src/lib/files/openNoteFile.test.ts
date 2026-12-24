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

import { openFileFromNote, openLinkFromNote } from "./openNoteFile";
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
