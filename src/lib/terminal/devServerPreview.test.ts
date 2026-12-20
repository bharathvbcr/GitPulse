// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createDevServerPreview, MISSES_TO_CLEAR, urlPort } from "./devServerPreview";

describe("the Preview chip", () => {
  it("shows nothing for a URL the output names when the session listens on nothing", () => {
    // An agent quoting localhost:5173, or a server that already stopped.
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/");
    expect(preview.url).toBeNull();
    expect(preview.answer([])).toBeNull();
    expect(preview.url).toBeNull();
  });

  it("shows nothing for a hinted port the session does not listen on, and the listening one instead", () => {
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/");
    expect(preview.answer([3000])).toBe("http://localhost:3000");
  });

  it("keeps the hinted URL, path and all, once its port is listening", () => {
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/app");
    expect(preview.answer([3000, 5173])).toBe("http://localhost:5173/app");
  });

  it("shows the first listening port when nothing was hinted", () => {
    const preview = createDevServerPreview();
    expect(preview.answer([4000, 8080])).toBe("http://localhost:4000");
  });

  it("comes down after consecutive answers without its port, not after one", () => {
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/");
    expect(preview.answer([5173])).toBe("http://localhost:5173/");
    for (let miss = 1; miss < MISSES_TO_CLEAR; miss++) {
      expect(preview.answer([])).toBe("http://localhost:5173/");
    }
    expect(preview.answer([])).toBeNull();
    expect(preview.url).toBeNull();
  });

  it("comes down on one miss asked for when a command ended", () => {
    const preview = createDevServerPreview();
    preview.answer([5173]);
    expect(preview.answer([], { commandEnded: true })).toBeNull();
  });

  it("keeps the chip when the command that ended was not the server", () => {
    const preview = createDevServerPreview();
    preview.answer([5173]);
    expect(preview.answer([5173], { commandEnded: true })).toBe("http://localhost:5173");
  });

  it("forgives a single miss when the port answers again", () => {
    const preview = createDevServerPreview();
    preview.answer([5173]);
    preview.answer([]);
    preview.answer([5173]);
    for (let miss = 1; miss < MISSES_TO_CLEAR; miss++) preview.answer([]);
    expect(preview.url).toBe("http://localhost:5173");
  });

  it("moves to another listening port when its own one closed", () => {
    const preview = createDevServerPreview();
    preview.answer([5173]);
    for (let miss = 0; miss < MISSES_TO_CLEAR - 1; miss++) preview.answer([5174]);
    expect(preview.answer([5174])).toBe("http://localhost:5174");
  });

  it("comes back with the printed URL when the same server listens again", () => {
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/app");
    preview.answer([5173]);
    for (let miss = 0; miss < MISSES_TO_CLEAR; miss++) preview.answer([]);
    expect(preview.url).toBeNull();
    expect(preview.answer([5173])).toBe("http://localhost:5173/app");
  });

  it("ignores ports that are not ports", () => {
    const preview = createDevServerPreview();
    expect(preview.answer([0, -1, 70_000, 1.5, Number.NaN])).toBeNull();
  });

  it("forgets everything on reset", () => {
    const preview = createDevServerPreview();
    preview.hint("http://localhost:5173/app");
    preview.answer([5173]);
    preview.reset();
    expect(preview.url).toBeNull();
    expect(preview.answer([5173])).toBe("http://localhost:5173");
  });

  it("ignores a hint that names no port", () => {
    const preview = createDevServerPreview();
    preview.hint("not a url");
    expect(preview.answer([3000])).toBe("http://localhost:3000");
  });
});

describe("urlPort", () => {
  it("reads explicit and default ports", () => {
    expect(urlPort("http://localhost:5173/")).toBe(5173);
    expect(urlPort("http://localhost/")).toBe(80);
    expect(urlPort("https://localhost/")).toBe(443);
    expect(urlPort("http://[::1]:4000/")).toBe(4000);
    expect(urlPort("about:blank")).toBeNull();
    expect(urlPort("")).toBeNull();
  });
});
