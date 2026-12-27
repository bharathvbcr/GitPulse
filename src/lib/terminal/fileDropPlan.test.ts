// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { describeFileDrop, locateSoleFile, planFileDrop, type FileDropInput } from "./fileDropPlan";

const plan = (over: Partial<FileDropInput>) =>
  planFileDrop({ launcher: "shell", paths: ["/repo/a.ts"], filesOnly: true, region: "center", checkouts: ["/repo"], ...over });
const shell = { launcher: "shell" as const, label: "Shell" };

describe("planFileDrop", () => {
  it("splits at an edge for one file of a known checkout", () => {
    expect(plan({ region: "left" })).toEqual({ kind: "split", path: "a.ts", checkout: "/repo", direction: "row", position: "before" });
    expect(plan({ region: "bottom" })).toMatchObject({ kind: "split", direction: "col", position: "after" });
  });

  it("types a folder, several paths or a path from outside instead", () => {
    expect(plan({ region: "left", filesOnly: false })).toEqual({ kind: "insert" });
    expect(plan({ region: "left", paths: ["/repo/a", "/repo/b"] })).toEqual({ kind: "insert" });
    expect(plan({ region: "left", paths: ["/tmp/a"] })).toEqual({ kind: "insert" });
    expect(plan({ paths: ["/repo"] })).toEqual({ kind: "insert" });
  });

  it("opens a file in a file pane, and passes on what neither it nor a browser can take", () => {
    expect(plan({ launcher: "file" })).toEqual({ kind: "open", path: "a.ts", checkout: "/repo" });
    expect(plan({ launcher: "file", paths: ["/tmp/a"] })).toEqual({ kind: "send" });
    expect(plan({ launcher: "browser" })).toEqual({ kind: "send" });
  });

  it("finds the worktree a file is in, inside the repository or beside it", () => {
    const checkouts = ["/repo", "/repo/.worktrees/x", "/other"];
    expect(locateSoleFile(["/repo/.worktrees/x/a.ts"], true, checkouts)).toEqual({ checkout: "/repo/.worktrees/x", path: "a.ts" });
    expect(locateSoleFile(["/other/b.ts"], true, checkouts)).toEqual({ checkout: "/other", path: "b.ts" });
    expect(locateSoleFile(["/repo-2/b.ts"], true, checkouts)).toBeNull();
  });

  it("says what the drop will do", () => {
    expect(describeFileDrop(plan({ region: "top" }), 1, shell)).toBe("Split & open file");
    expect(describeFileDrop(plan({ launcher: "file" }), 1, shell)).toBe("Open file in pane");
    expect(describeFileDrop({ kind: "send" }, 2, shell)).toBe("Send 2 paths to a session");
    expect(describeFileDrop({ kind: "insert" }, 1, shell)).toBe("Insert path into shell");
    expect(describeFileDrop({ kind: "insert" }, 1, { launcher: "claude", label: "Claude" })).toBe("Attach @path to Claude");
  });
});
