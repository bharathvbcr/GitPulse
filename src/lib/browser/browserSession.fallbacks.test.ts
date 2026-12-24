// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BrowserElementPick } from "./browserSession";

type Listener = (event: { payload: unknown }) => void;
const listen = vi.hoisted(() => vi.fn<(event: string, handler: Listener) => Promise<() => void>>());
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));

beforeEach(() => {
  vi.resetModules();
  listen.mockReset();
});
afterEach(() => vi.unstubAllGlobals());

describe("a page-event listener that cannot be registered", () => {
  it("does not hold a load back, and is registered again by the next session", async () => {
    const { onPageEvents, pageEventsReady } = await import("./browserSession");
    listen.mockRejectedValueOnce(new Error("no event bridge"));
    const first = vi.fn();
    onPageEvents("first", first);
    await expect(pageEventsReady()).resolves.toBeUndefined();

    listen.mockResolvedValueOnce(() => {});
    const second = vi.fn();
    onPageEvents("second", second);
    await pageEventsReady();
    expect(listen).toHaveBeenCalledTimes(2);
    // The one listener that did register serves the first session too.
    const deliver = listen.mock.calls[1][1];
    deliver({ payload: { id: "first", kind: "loaded", url: "http://localhost:3000/" } });
    deliver({ payload: { id: "second", kind: "terminated" } });
    expect(first).toHaveBeenCalledExactlyOnceWith({ id: "first", kind: "loaded", url: "http://localhost:3000/" });
    expect(second).toHaveBeenCalledExactlyOnceWith({ id: "second", kind: "terminated" });
  });
});

describe("cropSnapshotToElementBase64", () => {
  const pick: BrowserElementPick = {
    selector: "#go",
    tag: "button",
    text: "Go",
    id: "go",
    classes: [],
    url: "http://localhost:3000/",
    rect: { x: 100, y: 50, width: 200, height: 40 },
    viewport_width: 800,
    viewport_height: 600,
  };

  /** A canvas that writes `bytes` as its picture, over a 2x snapshot. */
  function browser(bytes: Uint8Array<ArrayBuffer> | null) {
    const canvas = { width: 0, height: 0 };
    const drawImage = vi.fn();
    const close = vi.fn();
    vi.stubGlobal("fetch", vi.fn(async () => ({ blob: async () => new Blob([]) })));
    vi.stubGlobal("createImageBitmap", vi.fn(async () => ({ width: 1600, height: 1200, close })));
    vi.stubGlobal("document", {
      createElement: () =>
        Object.assign(canvas, {
          getContext: () => ({ drawImage }),
          toBlob: (done: (blob: Blob | null) => void) => done(bytes && new Blob([bytes])),
        }),
    });
    return { canvas, drawImage, close };
  }

  it("answers the picture of the element alone, as the bytes the canvas wrote", async () => {
    const { cropSnapshotToElementBase64 } = await import("./browserSession");
    const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 255, 128]);
    const { canvas, drawImage, close } = browser(bytes);
    const encoded = await cropSnapshotToElementBase64("data:image/png;base64,AA==", pick, 10);
    expect([...Buffer.from(encoded!, "base64")]).toEqual([...bytes]);
    // 200 x 40 with 10 around it, at two pixels to the point.
    expect([canvas.width, canvas.height]).toEqual([440, 120]);
    expect(drawImage.mock.calls[0].slice(1)).toEqual([180, 80, 440, 120, 0, 0, 440, 120]);
    expect(close).toHaveBeenCalledOnce();
  });

  it("answers null when nothing can be cropped, so that the whole snapshot is sent", async () => {
    const { cropSnapshotToElementBase64 } = await import("./browserSession");
    expect(await cropSnapshotToElementBase64("data:image/png;base64,AA==", pick)).toBeNull();
    const { close } = browser(null);
    expect(await cropSnapshotToElementBase64("data:image/png;base64,AA==", pick)).toBeNull();
    expect(close).toHaveBeenCalledOnce();
  });
});
