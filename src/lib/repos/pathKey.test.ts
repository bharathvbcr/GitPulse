// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { diffCommentDraftKey, maviNewThreadDraftKey, prCreateDraftKey, prReviewDraftKey } from "../stores/composerDraftStore";
import { movedPathKey } from "./pathKey";

describe("a key that names a repository's folder", () => {
  it("names the new folder in every form that is in use", () => {
    const keys = (path: string) => [
      maviNewThreadDraftKey(path),
      prCreateDraftKey(path, "topic"),
      prReviewDraftKey(path, 7),
      diffCommentDraftKey(`diff:${path}\u0000abc\u0000`, "src/x.ts", "new", 1, 2),
      `pr:${path}:7:abc`,
    ];
    expect(keys("/w/a").map((key) => movedPathKey(key, "/w/a", "/w/b"))).toEqual(keys("/w/b"));
    expect(keys("C:\\w\\a").map((key) => movedPathKey(key, "C:\\w\\a", "D:\\b"))).toEqual(keys("D:\\b"));
  });

  it("leaves another repository's key", () => {
    for (const other of ["/w/ab", "/w/a/inner", "/x/w/a"]) expect(movedPathKey(maviNewThreadDraftKey(other), "/w/a", "/w/b")).toBeNull();
  });
});
