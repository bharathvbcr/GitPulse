// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import type { AutoResolvedFile } from "../branches/types";
import type { PostLandRestackStep } from "../workbench/postLandRestack";
import PostLandRestackSteps from "./PostLandRestackSteps.svelte";
import SettledFiles from "./SettledFiles.svelte";

const settled = (...paths: string[]): AutoResolvedFile[] => paths.map((path) => ({ path, tier: "Tier1Imports" }));
const many = settled(...Array.from({ length: 64 }, (_, i) => `src/file-${i}.rs`));
const source = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");

describe("SettledFiles", () => {
  it("lists every file, folded behind a summary that says how many", () => {
    const { body } = render(SettledFiles, { props: { files: many } });
    expect(body).toMatch(/<details(?![^>]*\sopen)[^>]*>\s*<summary/);
    expect(body).toContain("All files settled by rule (64)");
    for (const { path } of many) expect(body).toContain(`>${path}</li>`);
  });

  it("shows names from the repository as text, with unseen characters written out", () => {
    const files = settled("<img src=x onerror=alert(1)>.rs", "a\u202e.rs");
    const { body } = render(SettledFiles, { props: { files, branch: "feat/<b>x" } });
    expect(body).not.toContain("<img");
    expect(body).not.toContain("<b>");
    expect(body).toContain("&lt;img src=x onerror=alert(1)>.rs");
    expect(body).toContain("a\\u{202e}.rs");
  });

  it("shows nothing when nothing was settled", () => {
    for (const files of [undefined, null, []]) {
      expect(render(SettledFiles, { props: { files } }).body).not.toContain("<details");
    }
  });
});

describe("where settled files are listed", () => {
  it("lists all of them under each restacked branch", () => {
    const step: PostLandRestackStep = {
      branch: "feat/a",
      onto: "main",
      fork_point: "f".repeat(40),
      old_tip: "a".repeat(40),
      new_tip: "b".repeat(40),
      status: "restacked",
      note: "Conflicts were settled by rule.",
      settled: many,
    };
    const { body } = render(PostLandRestackSteps, { props: { steps: [step] } });
    for (const { path } of many) expect(body).toContain(`>${path}</li>`);
  });

  // These rows come from an answer of the host, which a server render does not have.
  it.each([
    ["./WorktreesPanel.svelte", "files={mergeSettled.files}", "files: merged.auto_resolved }"],
    // Kept when the merged worktree's own tab closes, for a tab of the same repository only.
    ["./WorktreesPanel.svelte", "files={mergeSettled.files}", 'if (settled && family.has($repoStore.currentPath ?? "")) mergeSettled = settled;'],
    ["./WorktreesPanel.svelte", "files={out.auto_resolved}", "out.auto_resolved?.length"],
    ["./CodeStackViewer.svelte", "files={move.settled} branch={move.branch}", "restackMoved = done.flatMap((one) => one.moved);"],
    ["./campaigns/CampaignsMatrixPanel.svelte", "files={settled}", "settled = outcome.settled;"],
    ["./TaskAgentPanel.svelte", "files={message.settled}", 'say(run.id, "note", result.message, result.settled);'],
    ["./AttemptReview.svelte", "files={settled}", "settled = result.settled ?? [];"],
  ])("%s lists them with %s", (file, shown, filled) => {
    expect(source(file)).toContain(`<SettledFiles ${shown} />`);
    expect(source(file)).toContain(filled);
  });

  it("knows the merged repository's worktrees before it waits for anything", () => {
    const panel = source("./WorktreesPanel.svelte");
    const merge = panel.slice(0, panel.indexOf("repoStore.worktreeMergeTeardown("));
    const body = merge.slice(merge.lastIndexOf("async function "));
    const family = body.indexOf("const family = new Set(worktrees.map((one) => one.path));");
    expect(family).toBeGreaterThan(-1);
    expect(family).toBeLessThan(body.indexOf("await "));
    expect(panel.split("const family = ")).toHaveLength(2);
  });
});
