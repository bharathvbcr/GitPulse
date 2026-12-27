// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { filePageOf, webFilePage } from "./webPage";

const remote = (name: string, fetch_url: string | null, is_default = false) => ({
  name, fetch_url, push_url: null, has_credentials: false, tracking_branches: 0, is_default,
});

describe("a file's web page at a commit", () => {
  it.each([
    ["https://github.com/o/r.git", "https://github.com/o/r/blob/abc/src/a%20b%23.ts"],
    ["git@github.com:o/r.git", "https://github.com/o/r/blob/abc/src/a%20b%23.ts"],
    ["ssh://git@github.com:22/o/r", "https://github.com/o/r/blob/abc/src/a%20b%23.ts"],
    ["https://user@gitlab.com/g/sub/r/", "https://gitlab.com/g/sub/r/-/blob/abc/src/a%20b%23.ts"],
    ["git@bitbucket.org:o/r.git", "https://bitbucket.org/o/r/src/abc/src/a%20b%23.ts"],
    ["https://codeberg.org/o/r", "https://codeberg.org/o/r/src/commit/abc/src/a%20b%23.ts"],
  ])("reads %s", (url, page) => expect(webFilePage(url, "abc", "src/a b#.ts")).toBe(page));

  it("guesses no address for a host it does not know, a path or a lookalike", () => {
    for (const url of ["https://git.example.com/o/r.git", "/srv/repo.git", "../repo", "C:\\repo", "https://github.com.evil.test/o/r", "https://github.com/o"]) {
      expect(webFilePage(url, "abc", "a.ts"), url).toBeNull();
    }
  });

  it("prefers the default remote and passes over those without a page", () => {
    const remotes = [remote("fork", "https://github.com/fork/r"), remote("origin", "https://github.com/o/r", true)];
    expect(filePageOf(remotes, "c", "a.ts")).toBe("https://github.com/o/r/blob/c/a.ts");
    expect(filePageOf([remote("x", null, true), remotes[0]], "c", "a.ts")).toContain("/fork/");
    expect(filePageOf([], "c", "a.ts")).toBeNull();
  });
});
