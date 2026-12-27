// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { createViewedSync, type ViewedFiles } from "./prViewedSync";
import type { PullRequestViewedFiles } from "./types";

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => ([resolve, reject] = [yes, no]));
  return { promise, resolve, reject };
}

const marks = (files: Record<string, string>): PullRequestViewedFiles => ({
  number: 7,
  pull_request_id: "PR_1",
  files: Object.entries(files).map(([path, state]) => ({ path, state })),
  truncated: false,
});

function setup(read: () => Promise<PullRequestViewedFiles>, kept: string[] = []) {
  const local = new Set(kept);
  const write = vi.fn(async (_id: string, _path: string, _viewed: boolean): Promise<unknown> => "");
  let last: ViewedFiles | null = null;
  const sync = createViewedSync({
    read,
    write,
    local: { paths: () => local, set: (path, viewed) => void (viewed ? local.add(path) : local.delete(path)) },
    onChange: (next) => (last = next),
  });
  return { sync, write, local, now: () => last as unknown as ViewedFiles };
}

describe("createViewedSync", () => {
  it("shows GitHub's marks, and what changed since one was made", async () => {
    const { sync, now } = setup(async () => marks({ "a.ts": "VIEWED", "b.ts": "DISMISSED", "c.ts": "UNVIEWED" }));
    await sync.load();
    expect([...now().viewed]).toEqual(["a.ts"]);
    expect([...now().changed]).toEqual(["b.ts"]);
    expect(now()).toMatchObject({ synced: true, loading: false, error: null, localOnly: [] });
  });

  it("shows a press at once and writes it to GitHub", async () => {
    const { sync, write, local, now } = setup(async () => marks({ "b.ts": "DISMISSED" }));
    await sync.load();
    sync.toggle("b.ts", true);
    expect(now().viewed.has("b.ts")).toBe(true);
    expect(now().changed.size).toBe(0);
    await settle();
    expect(write.mock.calls).toEqual([["PR_1", "b.ts", true]]);
    expect(now().viewed.has("b.ts")).toBe(true);
    expect(local.size).toBe(0);
  });

  it("writes one file at a time, and the last press wins", async () => {
    const { sync, write, now } = setup(async () => marks({ "a.ts": "UNVIEWED" }));
    await sync.load();
    const first = deferred<unknown>();
    write.mockReturnValueOnce(first.promise);
    sync.toggle("a.ts", true);
    sync.toggle("a.ts", false);
    sync.toggle("a.ts", true);
    sync.toggle("a.ts", false);
    expect(write).toHaveBeenCalledTimes(1);
    first.resolve("");
    await settle();
    expect(write.mock.calls.map((call) => call[2])).toEqual([true, false]);
    expect(now().viewed.has("a.ts")).toBe(false);
  });

  it("keeps marks on this computer when GitHub can't be read, and sends them when asked", async () => {
    let online = false;
    const { sync, write, local, now } = setup(async () => {
      if (!online) throw new Error("offline");
      return marks({ "a.ts": "UNVIEWED" });
    });
    await sync.load();
    expect(now()).toMatchObject({ synced: false, error: { action: "read" } });
    sync.toggle("a.ts", true);
    expect(now().viewed.has("a.ts")).toBe(true);
    expect([...local]).toEqual(["a.ts"]);
    expect(write).not.toHaveBeenCalled();

    online = true;
    await sync.load();
    // Reading sends nothing by itself.
    expect(write).not.toHaveBeenCalled();
    expect(now().localOnly).toEqual(["a.ts"]);
    expect(now().viewed.has("a.ts")).toBe(true);
    sync.sendLocal();
    await settle();
    expect(write.mock.calls).toEqual([["PR_1", "a.ts", true]]);
    expect(now().localOnly).toEqual([]);
    expect(local.size).toBe(0);
  });

  it("sends many kept marks one after another, and keeps the ones GitHub refuses", async () => {
    const { sync, write, local, now } = setup(async () => marks({}), ["a.ts", "b.ts", "c.ts"]);
    await sync.load();
    const first = deferred<unknown>();
    write.mockReturnValueOnce(first.promise);
    write.mockRejectedValueOnce(new Error("not permitted"));
    sync.sendLocal();
    await settle();
    expect(write).toHaveBeenCalledTimes(1);
    // Pressed while it waits: refused at once, and its turn must not drop the mark kept for it.
    sync.toggle("b.ts", true);
    await settle();
    first.resolve("");
    await settle();
    expect(write.mock.calls.map((call) => call[1])).toEqual(["a.ts", "b.ts", "c.ts"]);
    expect([...local]).toEqual(["b.ts"]);
    expect(now().localOnly).toEqual(["b.ts"]);
  });

  it("keeps a mark GitHub refused, and puts back one it would not take away", async () => {
    const { sync, write, local, now } = setup(async () => marks({ "a.ts": "UNVIEWED", "b.ts": "VIEWED" }));
    await sync.load();
    write.mockRejectedValue(new Error("not permitted"));
    sync.toggle("a.ts", true);
    await settle();
    expect(now().error).toMatchObject({ action: "write" });
    expect(now().localOnly).toEqual(["a.ts"]);
    expect([...local]).toEqual(["a.ts"]);
    sync.toggle("b.ts", false);
    await settle();
    expect(now().viewed.has("b.ts")).toBe(true);
  });

  it("does not lose a press made before GitHub answered", async () => {
    const answered = deferred<PullRequestViewedFiles>();
    const kept = setup(() => answered.promise);
    void kept.sync.load();
    kept.sync.toggle("a.ts", true);
    expect(kept.now().viewed.has("a.ts")).toBe(true);
    answered.resolve(marks({ "a.ts": "UNVIEWED" }));
    await settle();
    expect(kept.write.mock.calls).toEqual([["PR_1", "a.ts", true]]);

    const failed = deferred<PullRequestViewedFiles>();
    const offline = setup(() => failed.promise);
    void offline.sync.load();
    offline.sync.toggle("a.ts", true);
    failed.reject(new Error("offline"));
    await settle();
    expect([...offline.local]).toEqual(["a.ts"]);

    // The row closed first.
    const closed = setup(() => new Promise(() => {}));
    void closed.sync.load();
    closed.sync.toggle("a.ts", true);
    closed.sync.dispose();
    expect([...closed.local]).toEqual(["a.ts"]);
  });

  it("keeps the marks it has when a refresh fails", async () => {
    const read = vi.fn(async () => marks({ "a.ts": "VIEWED" }));
    const { sync, now } = setup(read);
    await sync.load();
    read.mockRejectedValueOnce(new Error("offline"));
    await sync.load();
    expect(now()).toMatchObject({ synced: true, error: { action: "read" } });
    expect(now().viewed.has("a.ts")).toBe(true);
  });
});
