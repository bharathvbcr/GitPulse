// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { viewedFilesStore } from "./viewedFiles";

describe("clearing one diff scope's viewed files", () => {
  it("forgets that scope only, and publishes nothing for a scope it never had", () => {
    viewedFilesStore.setViewed("repo|abc|base|0", "src/a.ts", true);
    viewedFilesStore.setViewed("repo|def|base|0", "src/b.ts", true);
    const published: number[] = [];
    const stop = viewedFilesStore.subscribe((record) => published.push(Object.keys(record).length));
    try {
      viewedFilesStore.clearScope("repo|abc|base|0");
      expect(viewedFilesStore.getSet("repo|abc|base|0").size).toBe(0);
      expect([...viewedFilesStore.getSet("repo|def|base|0")]).toEqual(["src/b.ts"]);
      const count = published.length;
      viewedFilesStore.clearScope("never-seen");
      expect(published.length).toBe(count);
    } finally {
      stop();
      viewedFilesStore.clearScope("repo|def|base|0");
    }
  });
});
