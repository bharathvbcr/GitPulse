// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createPreviewFeed, type PreviewFeedState } from "./previewFeed";
import type { FilePreview } from "./types";

const answer = (reason: string): FilePreview => ({ kind: "unreadable", reason });

function deferred() {
  let resolve!: (value: FilePreview) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<FilePreview>((yes, no) => ([resolve, reject] = [yes, no]));
  return { promise, resolve, reject };
}

function setup() {
  const states: PreviewFeedState[] = [];
  const feed = createPreviewFeed((state) => states.push(state), (error) => `E:${String(error)}`);
  return { feed, states, last: () => states[states.length - 1] };
}

describe("createPreviewFeed", () => {
  it("drops an answer that a newer request has overtaken", async () => {
    const { feed, last } = setup();
    const slow = deferred();
    const first = feed.load("a", () => slow.promise);
    await feed.load("b", async () => answer("b"));
    slow.resolve(answer("a"));
    await first;
    expect(last()).toMatchObject({ key: "b", preview: { reason: "b" }, loading: false });
  });

  it("drops a late failure too", async () => {
    const { feed, last } = setup();
    const slow = deferred();
    const first = feed.load("a", () => slow.promise);
    await feed.load("a", async () => answer("new"));
    slow.reject("gone");
    await first;
    expect(last()).toMatchObject({ error: null, preview: { reason: "new" } });
  });

  it("keeps the old version of the same file while the new one is read, never another file's", async () => {
    const { feed, last } = setup();
    await feed.load("a", async () => answer("v1"));
    const next = deferred();
    const refresh = feed.load("a", () => next.promise);
    expect(last()).toMatchObject({ loading: true, preview: { reason: "v1" } });
    next.resolve(answer("v2"));
    await refresh;
    expect(last()).toMatchObject({ loading: false, preview: { reason: "v2" } });
    void feed.load("b", () => deferred().promise);
    expect(last()).toMatchObject({ key: "b", preview: null });
  });

  it("reports a failed refresh instead of showing the version before it", async () => {
    const { feed, last } = setup();
    await feed.load("a", async () => answer("v1"));
    await feed.load("a", async () => Promise.reject("no"));
    expect(last()).toEqual({ key: "a", preview: null, error: "E:no", loading: false });
  });

  it("publishes nothing after it is cancelled", async () => {
    const { feed, states } = setup();
    const slow = deferred();
    const read = feed.load("a", () => slow.promise);
    feed.cancel();
    const before = states.length;
    slow.resolve(answer("a"));
    await read;
    expect(states).toHaveLength(before);
  });
});
