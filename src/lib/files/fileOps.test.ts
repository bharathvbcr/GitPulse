// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { describeDelete, isAtOrUnder, remapPath } from "./fileOps";

describe("isAtOrUnder", () => {
  it("matches the path and its contents, not a sibling sharing a prefix", () => {
    expect(isAtOrUnder("src", "src")).toBe(true);
    expect(isAtOrUnder("src/a.ts", "src")).toBe(true);
    expect(isAtOrUnder("src-old/a.ts", "src")).toBe(false);
  });
});

describe("remapPath", () => {
  it("follows a moved file and files inside a moved folder", () => {
    expect(remapPath("a.ts", "a.ts", "b/a.ts")).toBe("b/a.ts");
    expect(remapPath("src/x/y.ts", "src", "lib")).toBe("lib/x/y.ts");
    expect(remapPath("srcx/y.ts", "src", "lib")).toBe("srcx/y.ts");
  });
});

describe("describeDelete", () => {
  const files = ["dir/a.ts", "dir/b.ts", "dir/new.ts", "other.ts"];
  const untracked = new Set(["dir/new.ts"]);

  it("splits a folder into restorable tracked files and unrecoverable untracked ones", () => {
    const message = describeDelete("dir", "dir", files, untracked);
    expect(message).toContain("Delete the folder dir and the 3 files it shows here?");
    expect(message).toContain("Tracked (2 files): removed with git rm and staged");
    expect(message).toContain("Untracked (1 file): removed with git clean");
    expect(message).toContain("cannot be undone");
    expect(message).toContain("Ignored files inside it are left in place.");
  });

  it("counts every untracked file the status read reports under the folder, listed or not", () => {
    // The backend's `git clean` takes all of them; a capped or older listing
    // must not make the dialog understate what cannot be undone.
    const reported = new Set(["dir/new.ts", "dir/deep/secret.env", "dir/notes.md", "dir-old/x.ts", "elsewhere.ts"]);
    const message = describeDelete("dir", "dir", files, reported);
    expect(message).toContain("Delete the folder dir and at least 5 files in it?");
    expect(message).not.toContain("it shows here");
    expect(message).toContain("Tracked (2 files): removed with git rm and staged");
    expect(message).toContain("Untracked (3 files, 2 not shown in this list): removed with git clean");
    expect(message).toContain("cannot be undone");
  });

  it("names an untracked file as unrecoverable even when the listing does not hold it", () => {
    const message = describeDelete("dir/gone.ts", "file", files, new Set(["dir/gone.ts"]));
    expect(message).toContain("Untracked (1 file, 1 not shown in this list)");
    expect(message).toContain("cannot be undone");
  });

  it("does not promise a restore for an untracked file, nor warn of loss for a tracked one", () => {
    const lost = describeDelete("dir/new.ts", "file", files, untracked);
    expect(lost).toContain("cannot be undone");
    expect(lost).not.toContain("restorable");
    const kept = describeDelete("other.ts", "file", files, untracked);
    expect(kept).toContain("restorable from HEAD");
    expect(kept).not.toContain("cannot be undone");
  });
});
