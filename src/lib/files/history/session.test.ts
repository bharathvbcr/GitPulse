// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it, vi, type Mock } from "vitest";
import type { FileBlob } from "../types";
import { createFileHistorySession, shownIndex, type FileHistoryReads } from "./session";
import type { FileHistoryEntry } from "./types";

const entry = (n: number, extra: Partial<FileHistoryEntry> = {}): FileHistoryEntry => ({
  commit_id: `c${n}`, author: "Ada", timestamp: n, summary: `change ${n}`, path: "b.ts", previous_path: null, change: "modified", additions: 1, deletions: 0, ...extra,
});
const blob = (text: string) => ({ path: "b.ts", is_binary: false, is_image: false, mime: "", text, invalid_utf8_bytes: 0 }) as FileBlob;
/** Newest first, `count` commits, renamed from a.ts at c3. */
const commits = (count: number) =>
  Array.from({ length: count }, (_, i) => count - i).map((n) =>
    entry(n, n < 3 ? { path: "a.ts", ...(n === 1 ? { change: "added" } : {}) } : n === 3 ? { change: "renamed", previous_path: "a.ts" } : {}),
  );
const flush = async () => { for (let i = 0; i < 40; i += 1) await Promise.resolve(); };

function setup(list = commits(7), pageSize = 3, over: { page?: Mock<FileHistoryReads["page"]>; blob?: Mock<FileHistoryReads["blob"]> } = {}) {
  const history = { list };
  const reads = {
    page: vi.fn<FileHistoryReads["page"]>(async ({ limit, skip }) => ({
      entries: history.list.slice(skip, skip + limit), has_more: skip + limit < history.list.length,
    })),
    blob: vi.fn<FileHistoryReads["blob"]>(async (path, commitId) => blob(`${path}@${commitId}`)),
    ...over,
  };
  const session = createFileHistorySession("b.ts", reads, { head: "h1", pageSize });
  return { session, reads, history, state: () => get(session) };
}
const deferred = <T>() => {
  let resolve!: (value: T) => void, reject!: (cause: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};

describe("reading the list", () => {
  it("pages from one commit, by what the backend counted, once per page", async () => {
    const { session, reads, state } = setup();
    expect(state().status).toBe("loading");
    await flush();
    expect(state()).toMatchObject({ status: "ready", hasMore: true });
    void session.loadMore();
    await session.loadMore();
    expect(reads.page.mock.calls.map(([options]) => options)).toEqual([
      { path: "b.ts", revision: "h1", limit: 3, skip: 0 }, { path: "b.ts", revision: "h1", limit: 3, skip: 3 },
    ]);
    await session.loadMore();
    await session.loadMore();
    expect(state().entries).toHaveLength(7);
    expect(state().hasMore).toBe(false);
    expect(reads.page).toHaveBeenCalledTimes(3);
  });

  it("states a failed read, never an empty history, and reads again when asked", async () => {
    const page = vi.fn().mockRejectedValueOnce(new Error("git log failed")).mockResolvedValue({ entries: [], has_more: false });
    const { session, state } = setup([], 3, { page });
    await flush();
    expect(state()).toMatchObject({ status: "error", error: expect.stringContaining("git log failed") });
    await session.reload();
    expect(state()).toMatchObject({ status: "ready", error: null, entries: [] });
  });

  it("shows a first page that is shorter than asked for, whatever becomes of the next", async () => {
    const page = vi.fn<FileHistoryReads["page"]>()
      .mockResolvedValueOnce({ entries: [entry(9)], has_more: true })
      .mockRejectedValue(new Error("gone"));
    const { session, state } = setup([], 3, { page });
    await flush();
    expect(state()).toMatchObject({ status: "ready", hasMore: true });
    await session.loadMore();
    expect(state().entries).toHaveLength(1);
  });

  it("keeps what was read when an older page fails", async () => {
    const { session, reads, state } = setup();
    await flush();
    reads.page.mockRejectedValueOnce(new Error("gone"));
    await session.loadMore();
    expect(state()).toMatchObject({ status: "ready", loadingMore: false, moreError: expect.stringContaining("gone") });
    expect(state().entries).toHaveLength(3);
    await session.loadMore();
    expect(state().moreError).toBeNull();
    expect(state().entries).toHaveLength(6);
  });

  it("treats an empty page that promises more as a failure, not a loop", async () => {
    const { state } = setup([], 3, { page: vi.fn(async () => ({ entries: [], has_more: true })) });
    await flush();
    expect(state().status).toBe("error");
  });

  it("reads as far again when HEAD moves, keeping the version on screen and its place", async () => {
    const { session, reads, history, state } = setup();
    await flush();
    await session.loadMore();
    session.select(state().entries[4]);
    await flush();
    expect(shownIndex(state())).toBe(4);
    history.list = commits(8);
    session.setHead("h2");
    session.setHead("h2");
    expect(state().entries).toHaveLength(6);
    await flush();
    expect(reads.page.mock.calls.slice(2).map(([options]) => [options.revision, options.skip])).toEqual([["h2", 0], ["h2", 3]]);
    expect(state().entries[0].commit_id).toBe("c8");
    expect(state().shown?.entry.commit_id).toBe("c3");
    expect(shownIndex(state())).toBe(5);
  });

  it("keeps the old list, marked, when that read fails", async () => {
    const { session, reads, state } = setup();
    await flush();
    reads.page.mockRejectedValueOnce(new Error("locked"));
    session.setHead("h2");
    await flush();
    expect(state()).toMatchObject({ status: "ready", staleError: expect.stringContaining("locked") });
    expect(state().entries).toHaveLength(3);
  });

  it("drops a page that HEAD moved past", async () => {
    const { session, reads, history, state } = setup();
    await flush();
    const late = deferred<{ entries: FileHistoryEntry[]; has_more: boolean }>();
    reads.page.mockReturnValueOnce(late.promise as never);
    void session.loadMore();
    history.list = [entry(9)];
    session.setHead("h2");
    await flush();
    late.resolve({ entries: commits(7).slice(3, 6), has_more: true });
    await flush();
    expect(state().entries.map((e) => e.commit_id)).toEqual(["c9"]);
    expect(state()).toMatchObject({ hasMore: false, loadingMore: false });
  });
});

describe("showing versions", () => {
  it("reads each version under the name it had, and from memory the second time", async () => {
    const { session, reads, state } = setup(commits(3));
    await flush();
    for (const at of [1, 0, 1]) {
      session.select(state().entries[at]);
      await flush();
    }
    expect(reads.blob.mock.calls).toEqual([["a.ts", "c2"], ["b.ts", "c3"]]);
    expect(state().shown?.blob?.text).toBe("a.ts@c2");
  });

  it("drops answers that arrive out of order, and shows the last one asked for", async () => {
    const waits = new Map<string, ReturnType<typeof deferred<FileBlob>>>();
    const { session, state } = setup(commits(3), 3, {
      blob: vi.fn((_path: string, commitId: string) => { const wait = deferred<FileBlob>(); waits.set(commitId, wait); return wait.promise; }),
    });
    await flush();
    void session.step(1);
    void session.step(1);
    expect(state().selected?.commit_id).toBe("c2");
    waits.get("c2")!.resolve(blob("two"));
    await flush();
    waits.get("c3")!.resolve(blob("three"));
    await flush();
    expect(state().shown).toMatchObject({ entry: { commit_id: "c2" }, blob: { text: "two" } });
  });

  it("does not come back to an old version after the way back was taken, or after it was closed", async () => {
    const wait = deferred<FileBlob>();
    const { session, state } = setup(commits(3), 3, { blob: vi.fn(() => wait.promise) });
    await flush();
    session.select(state().entries[1], "changes");
    session.backToCurrent();
    wait.resolve(blob("late"));
    await flush();
    expect(state()).toMatchObject({ selected: null, shown: null, view: "file" });
    session.dispose();
    session.select(entry(1));
    expect(state().selected).toBeNull();
  });

  it("names the version a failed read was for and reads it again", async () => {
    const read = vi.fn().mockRejectedValueOnce(new Error("bad object")).mockResolvedValue(blob("ok"));
    const { session, state } = setup(commits(3), 3, { blob: read });
    await flush();
    session.select(state().entries[0]);
    await flush();
    expect(state().shown).toMatchObject({ entry: { commit_id: "c3" }, blob: null, error: expect.stringContaining("bad object") });
    session.retryVersion();
    await flush();
    expect(state().shown).toMatchObject({ blob: { text: "ok" }, error: null });
  });

  it("asks for no file from the commit that deleted it", async () => {
    const { session, reads, state } = setup([entry(2, { change: "deleted" }), entry(1)]);
    await flush();
    session.select(state().entries[0]);
    expect(state().shown).toMatchObject({ blob: null, error: null });
    expect(reads.blob).not.toHaveBeenCalled();
  });
});

describe("stepping", () => {
  it("reads on when Older passes the last loaded commit, and stops at the first one", async () => {
    const { session, state } = setup(commits(4));
    await session.step(1);
    expect(state().selected?.commit_id).toBe("c4");
    for (const id of ["c3", "c2", "c1", "c1"]) {
      await session.step(1);
      expect(state().selected?.commit_id).toBe(id);
    }
    for (const id of ["c2", "c3", "c4"]) {
      await session.step(-1);
      expect(state().selected?.commit_id).toBe(id);
    }
    await session.step(-1);
    expect(state().selected).toBeNull();
  });

  it("keeps the chosen view from version to version", async () => {
    const { session, state } = setup();
    await flush();
    session.select(state().entries[0], "changes");
    await session.step(1);
    expect(state().view).toBe("changes");
  });

  it("opens a listed commit's version without another read", async () => {
    const { session, reads, state } = setup();
    await flush();
    await session.openAt("c6", "b.ts");
    expect(state()).toMatchObject({ finding: false, selected: { commit_id: "c6" } });
    expect(reads.page).toHaveBeenCalledTimes(1);
  });

  it("shows the version a commit had when the commit itself did not touch the file, then finds its place", async () => {
    const { session, reads, state } = setup();
    await flush();
    reads.page.mockResolvedValueOnce({ entries: [entry(2, { path: "a.ts" })], has_more: true });
    const opening = session.openAt("other", "a.ts");
    await flush();
    await opening;
    expect(reads.page.mock.calls[1]).toEqual([{ path: "a.ts", revision: "other", limit: 1, skip: 0 }]);
    expect(state()).toMatchObject({ finding: false, note: null, selected: { commit_id: "c2", path: "a.ts" } });
    expect(shownIndex(state())).toBe(5);
  });

  it("works before the list has been read", async () => {
    const { session, state } = setup();
    await session.openAt("c7", "b.ts");
    await flush();
    expect(state()).toMatchObject({ status: "ready", finding: false, selected: { commit_id: "c7" } });
  });

  it("says when no commit has the file, or the read failed, and stays where it is", async () => {
    const { session, reads, state } = setup();
    await flush();
    reads.page.mockResolvedValueOnce({ entries: [], has_more: false });
    await session.openAt("abcdef1234", "z.ts");
    expect(state()).toMatchObject({ selected: null, finding: false, note: "No commit up to abcdef1 has z.ts." });
    reads.page.mockRejectedValueOnce(new Error("disk"));
    await session.openAt("abcdef1234", "z.ts");
    expect(state().note).toContain("disk");
  });

  it("gives way to a choice made meanwhile", async () => {
    const { session, state } = setup();
    await flush();
    const search = session.openAt("other", "a.ts");
    session.select(state().entries[0]);
    await search;
    await flush();
    expect(state()).toMatchObject({ finding: false, note: null, selected: { commit_id: "c7" } });
  });
});
