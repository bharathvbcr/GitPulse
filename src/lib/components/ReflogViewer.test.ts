import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { functionBody } from "../stores/sourceScan";

const source = readFileSync(new URL("./ReflogViewer.svelte", import.meta.url), "utf8");

describe("ReflogViewer interaction contract", () => {
  it("keeps the entry table inside a scrollable body", () => {
    const tableBranch = source.slice(
      source.indexOf("{#if reflogPaneState.kind !== \"ready\"}"),
      source.indexOf("</table>"),
    );

    expect(tableBranch).toContain('class="flex-1 min-h-0 overflow-auto"');
    expect(tableBranch).toContain('<thead class="sticky top-0');
  });

  it("provides a real action control without assigning interactive behavior to a table row", () => {
    const row = source.slice(
      source.indexOf("{#each visibleEntries as entry (entry.selector)}"),
      source.indexOf("{/each}", source.indexOf("{#each visibleEntries as entry (entry.selector)}")),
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
    expect(details).toContain("resetToCommit(selectedCommit.id, actionLabel)");
    const row = readFileSync(new URL("./CommitRow.svelte", import.meta.url), "utf8");
    expect(row).toContain("await createBranchAt(row.id)");
    expect(row).toContain("await resetToCommit(row.id)");
    expect(row).not.toContain("askText(");
  });

  it("reloads when HEAD moves in the same repository", () => {
    // A reset from the details pane (or a commit made in the terminal) adds an
    // entry; the list used to reload only on its own row actions.
    expect(source).toContain("const head = $graphStore.headId;");
    // Not on the graph's first head after a cold mount: that is a load, not a move.
    expect(source).toContain("if (prev && prev.repo === repo && prev.head && head && prev.head !== head) void load();");
  });

  it("pages through reflog entries with load-more and collapses long tables with ListPreviewToggle", () => {
    expect(source).toContain("const REFLOG_ENTRY_LIMIT = 200;");
    expect(source).toContain('invoke<ReflogPage>("cmd_get_reflog_page"');
    expect(source).toContain("limit: REFLOG_ENTRY_LIMIT");
    expect(source).toContain("offset: nextOffset");
    expect(source).toContain("Load older entries");
    expect(source).toContain("Load older snapshots");
    expect(source).toContain("<ListPreviewToggle");
    expect(source).toContain("previewSlice(");
    expect(source).not.toContain("Showing the 200 most recent reflog entries");
  });

  it("offers Agent ops snapshot listing and CAS undo review without a nested SettingSegment", () => {
    expect(source).not.toContain("SettingSegment");
    expect(source).toContain('let { mode = "reflog" }: { mode?: ReflogMode } = $props();');
    expect(source).toContain('invoke<OpSnapshotList>("cmd_list_op_snapshots"');
    expect(source).toContain('invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot"');
    expect(source).toContain("expected_refs: snap.refs.map((r) => ({");
    expect(source).toContain("expected_oid: r.current_oid");
    expect(source).toContain("confirm_dirty: confirmDirty");
    expect(source).toContain("<Checkbox");
    expect(source).toContain("checked={confirmDirty}");
    expect(source).toContain('onclick={confirmUndo}');
    // Both HEAD moves and Agent ops render filtered-empty Clear filter actions through HistoryPaneStatus.
    expect(source.match(/clearLabel="Clear filter"/g)).toHaveLength(2);
    expect(source.match(/onClearFilter=\{\(\) => filterStore\.clear\(\)\}/g)).toHaveLength(2);
  });

  it("does not repeat HEAD moves inside the reflog viewer: the source is chosen by HistoryView's tabs", () => {
    // Earlier the nested toggle was relabelled "Git reflog" to avoid the
    // duplicate; with navigation flattened there is no nested toggle at all.
    expect(source).not.toContain("const MODE_OPTIONS");
    expect(source).not.toContain('label: "HEAD moves"');
  });

  it("offers a Clear filter action on both filtered reflog and agent ops empty states", () => {
    const reflogFiltered = source.slice(
      source.indexOf('{#if reflogPaneState.kind !== "ready"}'),
      source.indexOf("{#if entries.length >= REFLOG_ENTRY_LIMIT}"),
    );
    expect(reflogFiltered).toContain('clearLabel="Clear filter"');
    expect(reflogFiltered).toContain("filterStore.clear()");

    const opsFiltered = source.slice(
      source.indexOf('{#if opsPaneState.kind !== "ready"}'),
      source.indexOf('aria-label="Agent operation snapshots"'),
    );
    expect(opsFiltered).toContain('clearLabel="Clear filter"');
    expect(opsFiltered).toContain("filterStore.clear()");
  });

  it("gates Agent ops tooltip and empty-state guidance on hostPlatform.agent_op_hooks", () => {
    expect(source).toContain("$hostPlatform.agent_op_hooks");
    // The Agent ops tab moved to HistoryView's list switcher (flattened reflog navigation).
    const historyView = readFileSync(new URL("./HistoryView.svelte", import.meta.url), "utf8");
    expect(historyView).toContain("agentOpsTabTitle(agentOpHooksSupported)");
    expect(source).toContain("agentOpsEmptyHint(agentOpHooksSupported)");
  });
});
