// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  docsRefresh,
  docsStatus,
  docsSearch,
  docsBrokenLinks,
  docsBacklinks,
  docsGraph,
  docsRename,
} from "./client";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invoke(...args),
}));

beforeEach(() => invoke.mockReset());

describe("docs client", () => {
  it("marks watcher refreshes as background work without demoting explicit refreshes", async () => {
    invoke.mockResolvedValue({});
    await docsRefresh("/r", { background: true });
    expect(invoke).toHaveBeenLastCalledWith("cmd_docs_refresh", { repoPath: "/r", background: true });
    await docsRefresh("/r");
    expect(invoke).toHaveBeenLastCalledWith("cmd_docs_refresh", { repoPath: "/r" });
  });

  it("invokes refresh / status / search / broken / backlinks / graph / rename", async () => {
    invoke.mockResolvedValue({});
    await docsRefresh("/r");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_refresh", { repoPath: "/r" });

    await docsStatus("/r");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_status", { repoPath: "/r" });

    await docsSearch("/r", "q", 10);
    expect(invoke).toHaveBeenCalledWith("cmd_docs_search", {
      repoPath: "/r",
      query: "q",
      limit: 10,
    });

    await docsBrokenLinks("/r");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_broken_links", { repoPath: "/r" });

    await docsBacklinks("/r", "docs/a.md");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_backlinks", {
      repoPath: "/r",
      path: "docs/a.md",
    });

    await docsGraph("/r", { focus: "docs/a.md", depth: 2 });
    expect(invoke).toHaveBeenCalledWith("cmd_docs_graph", {
      repoPath: "/r",
      focus: "docs/a.md",
      depth: 2,
      tag: null,
      folder: null,
    });

    await docsRename("/r", "a.md", "b.md");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_rename", {
      repoPath: "/r",
      from: "a.md",
      to: "b.md",
    });
  });

  it("hands a rename's per-file results and coverage through unchanged", async () => {
    const output = {
      from: "a.md",
      to: "b.md",
      rewrittenPaths: ["c.md"],
      linksRewritten: 1,
      complete: false,
      skippedConflict: ["d.md"],
      failed: [{ path: "e.md", error: "disk full" }],
      leftBroken: [{ source: "f.md", target: "a.md" }],
      scan: { noteCount: 3, truncated: true, skippedOversized: 0, skippedUnreadable: 0, notScanned: 2 },
    };
    invoke.mockResolvedValue({ policy: null, output });
    const result = await docsRename("/r", "a.md", "b.md");
    expect(result.output.complete).toBe(false);
    expect(result.output.skippedConflict).toEqual(["d.md"]);
    expect(result.output.failed[0].path).toBe("e.md");
    expect(result.output.scan.notScanned).toBe(2);
  });
});
