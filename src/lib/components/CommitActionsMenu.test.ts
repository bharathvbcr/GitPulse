// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import CommitActionsMenu from "./CommitActionsMenu.svelte";

const source = readFileSync(new URL("./CommitActionsMenu.svelte", import.meta.url), "utf8");

describe("CommitActionsMenu", () => {
  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("delegates recovery actions to shared store and commitActions owners", () => {
    expect(source).toContain("await createBranchAt(id, actionLabel)");
    expect(source).toContain("await resetKeepTo(id, actionLabel)");
    expect(source).toContain("await repoStore.checkoutDetached(id)");
    expect(source).toContain('void replayCommit("cherry-pick", id)');
    expect(source).toContain('void replayCommit("cherry-pick", id, true)');
    expect(source).toContain('void replayCommit("revert", id)');
    expect(source).toContain("await startBisectFrom(id, actionLabel)");
  });

  it("is what the sidebar and Diff history graph rows open, by pointer and keyboard", () => {
    const rail = readFileSync(new URL("./DiffHistoryGraph.svelte", import.meta.url), "utf8");
    expect(rail).toContain('import CommitActionsMenu from "./CommitActionsMenu.svelte"');
    expect(rail).toContain("oncontextmenu={onContextMenu}");
    expect(rail).toContain("isContextMenuKey(event)");
    expect(rail).toContain("onClose={closeMenu}");
  });

  it("disables author filtering when authorName is empty while keeping recovery actions enabled", () => {
    const { body } = render(CommitActionsMenu, {
      props: {
        open: true,
        anchor: { x: 10, y: 20 },
        row: {
          id: "0123456789abcdef0123456789abcdef01234567",
          summary: "commit: recover work",
          authorName: "",
        },
        label: "HEAD@{1}",
        onClose: () => {},
      },
    });
    expect(body).toContain("Check out commit");
    expect(body).toContain("Cherry-pick onto current branch");
    expect(body).toContain("Cherry-pick with origin (-x)");
    expect(body).toContain("Revert this commit");
    expect(body).toContain("Start bisect from here…");
    expect(body).toContain("Create branch here…");
    expect(body).toContain("Reset Branch Here (keep changes)…");
    expect(body).toMatch(/disabled[^>]*>[\s\S]*?Filter by this author/);
  });
});
