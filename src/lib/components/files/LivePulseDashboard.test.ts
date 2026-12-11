import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { functionBody } from "../../stores/sourceScan";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "LivePulseDashboard.svelte"), "utf8");

describe("LivePulseDashboard", () => {
  it("computes live uncommitted modifications from repoStore statuses", () => {
    expect(source).toContain("stagedFiles");
    expect(source).toContain("unstagedFiles");
    expect(source).toContain("untrackedFiles");
    expect(source).toContain("conflictedFiles");
    expect(source).toContain("totalAdditions");
    expect(source).toContain("totalDeletions");
  });

  it("provides quick stage, unstage, and discard actions", () => {
    expect(source).toContain("stageAll");
    expect(source).toContain("unstageAll");
    expect(source).toContain("stageFile");
    expect(source).toContain("discardFile");
  });

  it("detects language and loads file history for active file", () => {
    // The payload was an anonymous object type here until it was named, which
    // is what puts it under check:types — assert the named type, so reverting
    // to an inline shape (and out of the contract) fails.
    expect(source).toContain("invoke<LanguageInfo>");
    expect(source).toContain('import type { LanguageInfo } from "../../files/types"');
    expect(source).toContain('"cmd_detect_language"');
    // File history goes through the one owner (`files/fileHistory.ts`), which
    // reads `cmd_get_commit_graph` and keeps a failed read distinct from none.
    expect(source).toContain("loadFileHistory(invoke, repo, path, 6)");
  });

  it("invalidates prior file details synchronously when the async selection identity changes", () => {
    const loader = source.slice(
      source.indexOf("async function loadFileDetails"),
      source.indexOf("$effect(() =>", source.indexOf("async function loadFileDetails")),
    );
    const firstAwait = loader.indexOf("await invoke");
    expect(firstAwait).toBeGreaterThan(-1);
    expect(loader.indexOf("detectedLang = null")).toBeGreaterThan(-1);
    expect(loader.indexOf("detectedLang = null")).toBeLessThan(firstAwait);
    expect(loader.indexOf("recentCommits = []")).toBeGreaterThan(-1);
    expect(loader.indexOf("recentCommits = []")).toBeLessThan(firstAwait);

    const selectionEffect = source.slice(
      source.lastIndexOf("$effect(() =>"),
      source.indexOf("</script>"),
    );
    expect(selectionEffect).toContain("const repo = $currentRepoPath;");
    expect(selectionEffect).toContain("commitGuard?.cancel()");
    expect(selectionEffect).toContain("isLoadingCommits = false");
  });

  it("links to Diff, Blame, and Graph via inspectCommitInHistory", () => {
    // Diff is addressed as a section of History now, not as a tab of its own.
    expect(source).toContain("repoStore.setActiveTab('history', 'diff')");
    expect(source).toContain("repoStore.setActiveTab('code', 'blame')");
    expect(source).toContain("inspectCommitInHistory");
    expect(source).toContain("statusLiveKey");
    expect(source).toContain("lastRefreshed");
  });

  it("renders LanguageLogo for modified files and in the file inspector", () => {
    expect(source).toContain("LanguageLogo");
    expect(source).toContain("language={detectedLang.name}");
    expect(source).toContain("filePath={s.path}");
  });

  it("does not constrain the Active Changes list to a fixed small height window", () => {
    expect(source).not.toContain("max-h-64");
  });

  it("caps Active changes with previewSlice and ListPreviewToggle while keeping full summary counts", () => {
    expect(source).toContain('import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";');
    expect(source).toContain('import ListPreviewToggle from "../ListPreviewToggle.svelte";');
    expect(source).toContain("uniqueRowKeys");
    expect(source).toContain("let showAllChanges = $state(false);");
    expect(source).toContain("previewSlice(statuses, showAllChanges, LIST_PREVIEW_ROWS)");
    expect(source).toContain("uniqueRowKeys(visibleStatuses.map((s) => s.path))");
    expect(source).toContain("{#each visibleStatuses as s, i (visibleStatusKeys[i])}");
    expect(source).toContain(
      '<ListPreviewToggle total={statuses.length} noun="changes" bind:expanded={showAllChanges} class="mt-2" />',
    );
    expect(source).toContain("showAllChanges = false");
    // Exact totals remain derived from the full statuses array, not the sliced preview.
    expect(source).toContain("let dash = $derived(summarizeStatuses(statuses));");
    expect(source).toContain('let stagedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "staged"));');
    expect(source).toContain('let unstagedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "unstaged"));');
    expect(source).toContain('let untrackedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "untracked"));');
    expect(source).toContain('let conflictedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "conflict"));');
    expect(source).toContain("Active changes ({statuses.length})");
  });


  /**
   * The selection effect reads `$repoStore`, which publishes on every draft
   * keystroke and status poll; without a key each publish cancelled and
   * re-issued the history read for the file already shown. A moved HEAD is in
   * the key so a commit, pull, or checkout still refreshes the history.
   */
  it("reloads file details only when repository, selection, or HEAD changes", () => {
    const selectionEffect = source.slice(
      source.lastIndexOf("$effect(() =>"),
      source.indexOf("</script>"),
    );
    // Keyed by value on the repository, the selection and HEAD, so the
    // effect runs only when one of them changes; the load runs untracked.
    expect(selectionEffect).toContain("const repo = $currentRepoPath;");
    expect(selectionEffect).toContain("const file = selectedFile;");
    expect(selectionEffect).toContain("void $currentHeadTip;");
    expect(selectionEffect.indexOf("untrack(() => {")).toBeLessThan(selectionEffect.indexOf("loadFileDetails(repo, file)"));
    expect(source).not.toContain("lastDetailsKey");
    // No teardown: `loadFileDetails` cancels its own predecessor.
    expect(selectionEffect).not.toMatch(/return \(\) =>/);
  });

  it("reloads file details on a checkout between commits with a detached HEAD", () => {
    // No current branch means an empty branch tip; the graph store's HEAD
    // (for the repository it shows) is the fallback. No new IPC is polled.
    const selectionEffect = source.slice(
      source.lastIndexOf("$effect(() =>"),
      source.indexOf("</script>"),
    );
    // headTip.test.ts drives the fallback itself.
    expect(source).toContain('import { currentHeadTip } from "../../stores/headTip";');
    expect(selectionEffect).toContain("void $currentHeadTip;");
    expect(source).not.toContain("cmd_get_head_id");
  });

  it("discards against the repository it asked about, and keeps every index outcome", () => {
    const discard = functionBody(source, "discardFile");
    expect(discard.indexOf("repoStore.captureTarget()")).toBeGreaterThan(-1);
    expect(discard.indexOf("repoStore.captureTarget()")).toBeLessThan(discard.indexOf("await askConfirm("));
    expect(discard).toContain("repoStore.discardChanges(path, target)");
    expect(discard).toContain("reportFailure(");
    for (const [fn, call] of [
      ["stageAll", "repoStore.stageAll()"],
      ["unstageAll", "repoStore.unstageAll()"],
      ["stageFile", "repoStore.stageFile(path)"],
      ["unstageFile", "repoStore.unstageFile(path)"],
    ]) {
      expect(functionBody(source, fn)).toContain(`return await ${call};`);
    }
  });
});
