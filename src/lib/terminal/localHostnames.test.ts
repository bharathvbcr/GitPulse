// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { createHostnameCache, createOsc7Tracker, parseLocalHostnames } from "./localHostnames";

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe("parseLocalHostnames", () => {
  it("accepts a list of names, lowercased", () => {
    expect(parseLocalHostnames(["Dev-Mac", "dev-mac.local"])).toEqual(["dev-mac", "dev-mac.local"]);
    expect(parseLocalHostnames([])).toEqual([]);
  });

  it("refuses anything else", () => {
    expect(parseLocalHostnames(null)).toBeNull();
    expect(parseLocalHostnames("dev-mac")).toBeNull();
    expect(parseLocalHostnames(["dev-mac", 7])).toBeNull();
    expect(parseLocalHostnames([""])).toBeNull();
    expect(parseLocalHostnames(["a\0b"])).toBeNull();
    expect(parseLocalHostnames(["x".repeat(256)])).toBeNull();
    expect(parseLocalHostnames(Array.from({ length: 17 }, (_, i) => `h${i}`))).toBeNull();
  });
});

describe("createHostnameCache", () => {
  it("shares one request between concurrent refreshes", async () => {
    const load = vi.fn(async () => ["dev-mac"]);
    const cache = createHostnameCache(load);
    expect(cache.now()).toBeNull();
    const [a, b] = await Promise.all([cache.refresh(), cache.refresh()]);
    expect(load).toHaveBeenCalledTimes(1);
    expect(a).toEqual(["dev-mac"]);
    expect(b).toEqual(["dev-mac"]);
    await cache.refresh();
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("keeps what it knew when a refresh fails or is malformed", async () => {
    const answers: Array<() => Promise<unknown>> = [
      async () => ["dev-mac"],
      async () => {
        throw new Error("ipc down");
      },
      async () => "garbage",
    ];
    const cache = createHostnameCache(() => answers.shift()!());
    await cache.refresh();
    expect(await cache.refresh()).toEqual(["dev-mac"]);
    expect(await cache.refresh()).toEqual(["dev-mac"]);
  });

  it("is not wedged by a loader that throws synchronously", async () => {
    let calls = 0;
    const cache = createHostnameCache(() => {
      calls += 1;
      if (calls === 1) throw new Error("sync throw");
      return Promise.resolve(["dev-mac"]);
    });
    expect(await cache.refresh()).toBeNull();
    expect(await cache.refresh()).toEqual(["dev-mac"]);
  });
});

describe("createOsc7Tracker", () => {
  function setup(answers: unknown[], live = () => true) {
    const queue = [...answers];
    const load = vi.fn(async () => queue.shift());
    const cache = createHostnameCache(load);
    const applied: string[] = [];
    const tracker = createOsc7Tracker(cache, (path) => applied.push(path), live);
    return { cache, load, applied, tracker };
  }

  it("does not check the host before the names are known, and asks for them", async () => {
    const { tracker, applied, load } = setup([["dev-mac"]]);
    tracker.onPayload("file://dev-mac/Users/dev/repo");
    expect(applied).toEqual(["/Users/dev/repo"]);
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("applies this machine's own name and drops a foreign host", async () => {
    const { cache, tracker, applied } = setup([["dev-mac", "dev-mac.local"], ["dev-mac", "dev-mac.local"]]);
    await cache.refresh();
    tracker.onPayload("file://Dev-Mac.local/Users/dev/repo");
    tracker.onPayload("file://build-box.example.com/home/ci/repo");
    await flush();
    expect(applied).toEqual(["/Users/dev/repo"]);
  });

  it("asks again on a miss, so a renamed Mac keeps the new shell's folder", async () => {
    const { cache, tracker, applied, load } = setup([["old-mac"], ["new-mac"]]);
    await cache.refresh();
    tracker.onPayload("file://new-mac/Users/dev/repo");
    expect(applied).toEqual([]);
    await flush();
    expect(load).toHaveBeenCalledTimes(2);
    expect(applied).toEqual(["/Users/dev/repo"]);
  });

  it("lets a newer OSC 7 supersede a retry still waiting", async () => {
    let release: (names: string[]) => void = () => {};
    const answers: Array<() => Promise<unknown>> = [
      async () => ["old-mac"],
      () => new Promise((resolve) => (release = resolve)),
    ];
    const cache = createHostnameCache(() => answers.shift()!());
    const applied: string[] = [];
    const tracker = createOsc7Tracker(cache, (path) => applied.push(path), () => true);
    await cache.refresh();
    tracker.onPayload("file://new-mac/Users/dev/stale");
    tracker.onPayload("file://old-mac/Users/dev/fresh");
    release(["old-mac", "new-mac"]);
    await flush();
    expect(applied).toEqual(["/Users/dev/fresh"]);
  });

  it("applies nothing once the tab is gone", async () => {
    let live = true;
    const { cache, tracker, applied } = setup([["old-mac"], ["new-mac"]], () => live);
    await cache.refresh();
    tracker.onPayload("file://new-mac/Users/dev/repo");
    live = false;
    await flush();
    expect(applied).toEqual([]);
  });

  it("treats an unreadable hostname (an empty list) as known: only empty and localhost are local", async () => {
    const { cache, tracker, applied } = setup([[], []]);
    await cache.refresh();
    tracker.onPayload("file://dev-mac/Users/dev/repo");
    tracker.onPayload("file://localhost/Users/dev/local");
    tracker.onPayload("file:///Users/dev/bare");
    await flush();
    expect(applied).toEqual(["/Users/dev/local", "/Users/dev/bare"]);
  });

  it("does not ask again for a payload that is malformed rather than foreign", async () => {
    const { cache, tracker, load } = setup([["dev-mac"]]);
    await cache.refresh();
    tracker.onPayload("https://evil.example/Users/dev");
    await flush();
    expect(load).toHaveBeenCalledTimes(1);
  });
});
