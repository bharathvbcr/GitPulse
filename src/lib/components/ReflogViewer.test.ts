// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { functionBody } from "../stores/sourceScan";

const source = readFileSync(new URL("./ReflogViewer.svelte", import.meta.url), "utf8");

describe("ReflogViewer interaction contract", () => {
  it("keeps the entry table inside a scrollable body", () => {
    const tableBranch = source.slice(
      source.indexOf("{:else if entries.length === 0}"),
      source.indexOf("</table>"),
    );

    expect(tableBranch).toContain('class="flex-1 min-h-0 overflow-auto"');
    expect(tableBranch).toContain('<thead class="sticky top-0');
  });

  it("provides a real action control without assigning interactive behavior to a table row", () => {
    const row = source.slice(
      source.indexOf("{#each shown as entry (entry.selector)}"),
      source.indexOf("{/each}", source.indexOf("{#each shown as entry (entry.selector)}")),
    );

    expect(row).toContain('<button\n                    type="button"');
    expect(row).toContain("aria-label={`Inspect ${entry.selector}");
    expect(row).toContain("onclick={() => inspectEntry(entry)}");
    expect(row).toContain("focus-visible:ring-accent");
    expect(row).not.toContain('tabindex="0"');
    expect(row).not.toContain("onkeydown=");
    expect(row).not.toContain('<tr\n                aria-label=');
  });

  it("leaves branch-here and reset-here to the details pane below", () => {
    // They lived on every row here and again in the graph's row menu. The
    // details pane sits under every Graph list and acts on whichever commit it
    // describes, through branches/commitActions.ts (tested there).
    expect(source).not.toContain("branchHere(");
    expect(source).not.toContain("resetHere(");
    expect(source).not.toContain("cmd_reset_preview");
    expect(source).not.toContain("repoStore.createBranch(");
    expect(source).not.toContain("repoStore.resetTo(");
    // The selector still reaches the prompts, as the label of the selection.
    expect(functionBody(source, "inspectEntry")).toContain("label: entry.selector");
    const details = readFileSync(new URL("./CommitDetails.svelte", import.meta.url), "utf8");
    expect(details).toContain("createBranchAt(selectedCommit.id, actionLabel)");
    expect(details).toContain("resetKeepTo(selectedCommit.id, actionLabel)");
    const row = readFileSync(new URL("./CommitRow.svelte", import.meta.url), "utf8");
    expect(row).toContain("await createBranchAt(row.id)");
    expect(row).toContain("await resetKeepTo(row.id)");
    expect(row).not.toContain("askText(");
  });

  it("reloads when HEAD moves in the same repository", () => {
    // A reset from the details pane (or a commit made in the terminal) adds an
    // entry; the list used to reload only on its own row actions.
    // Through a strictly-equal derived, so a graphStore publish that left HEAD
    // where it was does not re-run the comparison.
    expect(source).toContain("const graphHeadId = $derived($graphStore.headId);");
    expect(source).toContain("const head = graphHeadId;");
    // Not on the graph's first head after a cold mount: that is a load, not a move.
    expect(source).toContain("if (prev && prev.repo === repo && prev.head && head && prev.head !== head) void load();");
  });

  it("discloses when the 200-entry request ceiling may hide older history", () => {
    expect(source).toContain("const REFLOG_ENTRY_LIMIT = 200;");
    expect(source).toContain("maxEntries: REFLOG_ENTRY_LIMIT");
    expect(source).toContain("entries.length >= REFLOG_ENTRY_LIMIT");
    expect(source).toContain("Showing the 200 most recent reflog entries");
    expect(source).toContain("Older reflog history may exist");
  });

  it("offers Operations snapshot listing and CAS undo review without auto-overwriting dirty worktrees", () => {
    expect(source).toContain('label: "Operations"');
    expect(source).toContain('invoke<OpSnapshotList>("cmd_list_op_snapshots"');
    expect(source).toContain('invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot"');
    expect(source).toContain("expected_refs: snap.refs.map((r) => ({");
    expect(source).toContain("expected_oid: r.current_oid");
    expect(source).toContain("confirm_dirty: confirmDirty");
    expect(source).toContain("<Checkbox");
    expect(source).toContain("checked={confirmDirty}");
    // No backup or stash is made of what the undo discards, and HEAD need not
    // move for it to discard.
    expect(source).toContain(`label="Allow this undo to discard my uncommitted changes. They can't be restored."`);
    expect(source).toContain('onclick={confirmUndo}');
  });

  it("exposes a per-branch ref selector over local branches and forwards refName to cmd_get_reflog", () => {
    expect(source).toContain('let selectedRef = $state("HEAD");');
    expect(source).toContain("const branchesStore = repoStore.branches;");
    expect(source).toContain("let localBranches = $derived($branchesStore.filter((b) => !b.is_remote));");
    expect(source).toContain('class="gp-select');
    expect(source).toContain('<option value="HEAD">HEAD</option>');
    expect(source).toContain('<option value={`refs/heads/${branch.name}`}>{branch.name}</option>');
    expect(source).toContain("refName: ref");
    expect(source).toContain("return `${repo}\\0${ref}`;");
    expect(source).toContain("prev.tip !== match.tip_commit_id");
    expect(source).toContain("selectedRef = \"HEAD\";");
  });

  it("opens CommitActionsMenu from reflog rows on context menu and via a dedicated action button", () => {
    expect(source).toContain('import CommitActionsMenu from "./CommitActionsMenu.svelte";');
    const row = source.slice(
      source.indexOf("{#each shown as entry (entry.selector)}"),
      source.indexOf("{/each}", source.indexOf("{#each shown as entry (entry.selector)}")),
    );
    expect(row).toContain("oncontextmenu={(e) => handleRowContextMenu(e, entry)}");
    expect(row).toContain("aria-label={`Actions for ${entry.selector}`}");
    expect(row).toContain("onclick={(e) => openRowMenuFromButton(e, entry)}");
    expect(source).toContain("<CommitActionsMenu");
    expect(source).toContain('row={{ id: menuState.entry.commit_id, summary: menuState.entry.message, authorName: "" }}');
  });
});
