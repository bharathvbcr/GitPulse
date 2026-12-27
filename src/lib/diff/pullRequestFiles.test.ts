// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { PullRequestFileEntry } from "../github/types";
import { appendPullRequestFiles, patchFileFromEntry, withLoadedFileDiff } from "./pullRequestFiles";
import { splitUnifiedPatch } from "./unifiedPatch";

function entry(over: Partial<PullRequestFileEntry> = {}): PullRequestFileEntry {
  return {
    filename: "src/a.ts",
    previous_filename: null,
    status: "modified",
    additions: 1,
    deletions: 1,
    patch: "@@ -10,2 +10,2 @@ fn\n keep\n--- old rule\n+++ new rule\n\\ No newline at end of file",
    ...over,
  };
}

const HEADER = "diff --git a/src/a.ts b/src/a.ts\nindex 1..2 100644\n--- a/src/a.ts\n+++ b/src/a.ts\n";

describe("pull request files listed one by one", () => {
  it("gives a listed patch the lines and numbers the whole patch gives", () => {
    const listed = patchFileFromEntry(entry());
    const whole = splitUnifiedPatch(HEADER + entry().patch)[0];
    expect(listed.hunks).toEqual(whole.hunks);
    expect(listed.path).toBe("src/a.ts");
    expect(listed.hunks[0].lines[2]).toMatchObject({ kind: "add", newLine: 11 });
  });

  it("names GitHub's statuses the way a parsed patch does", () => {
    expect(patchFileFromEntry(entry({ status: "removed" })).status).toBe("deleted");
    const renamed = patchFileFromEntry(entry({ status: "renamed", previous_filename: "src/old.ts" }));
    expect(renamed).toMatchObject({ status: "renamed", oldPath: "src/old.ts" });
  });

  it("adds pages, marks files without lines, and keeps what was loaded", () => {
    const first = appendPullRequestFiles([], {}, [entry(), entry({ filename: "big.ts", additions: 3200, patch: null })]);
    expect(first.states).toEqual({ "big.ts": { missing: true } });
    const loaded = { ...first.states, "big.ts": { truncated: false } };
    const second = appendPullRequestFiles(first.files, loaded, [
      entry({ filename: "big.ts", patch: null }),
      entry({ filename: "last.ts" }),
    ]);
    expect(second.files.map((file) => file.path)).toEqual(["src/a.ts", "big.ts", "last.ts"]);
    expect(second.states["big.ts"]).toEqual({ truncated: false });
  });

  it("fills in one file and keeps GitHub's counts for it", () => {
    const { files } = appendPullRequestFiles([], {}, [
      entry({ filename: "other.ts" }),
      entry({ additions: 3200, patch: null }),
    ]);
    const diff = { number: 7, file_path: "src/a.ts", truncated: true, total_bytes: 9, found: true };
    const filled = withLoadedFileDiff(files, { ...diff, patch: `${HEADER}@@ -1 +1 @@\n-a\n+b` });
    expect(filled[0]).toBe(files[0]);
    expect(filled[1].hunks).toHaveLength(1);
    expect(filled[1].additions).toBe(3200);

    const binary = withLoadedFileDiff(files, {
      ...diff,
      patch: "diff --git a/src/a.ts b/src/a.ts\nBinary files a/src/a.ts and b/src/a.ts differ\n",
    });
    expect(binary[1]).toMatchObject({ binary: true, status: "binary", hunks: [] });
  });
});
