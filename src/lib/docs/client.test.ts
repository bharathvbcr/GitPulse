// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  docsRefresh,
  docsSearch,
  docsBrokenLinks,
  docsBacklinks,
  docsGraph,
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

  it("invokes refresh / search / broken / backlinks / graph", async () => {
    invoke.mockResolvedValue({});
    await docsRefresh("/r");
    expect(invoke).toHaveBeenCalledWith("cmd_docs_refresh", { repoPath: "/r" });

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
  });
});
