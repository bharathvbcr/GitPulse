import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import DiffFileRail from "./DiffFileRail.svelte";
import DiffHistoryGraph from "./DiffHistoryGraph.svelte";
import { buildFileRail, type RailInput } from "../diff/fileRail";
import { densityStore } from "../stores/densityStore";
import type { VisualCommitRow } from "../canvas/GraphRenderer";

function rail(over: Partial<RailInput> = {}) {
  return buildFileRail({
    selectionKind: "commit",
    commitFiles: [
      { path: "src/a.ts", status_code: "M", additions: 10, deletions: 2 },
      { path: "src/b.ts", status_code: "A", additions: 40, deletions: 0 },
    ],
    commitFilesTruncated: false,
    commitFilesTotal: 0,
    statuses: [],
    ...over,
  });
}

const props = (over = {}) => ({
  rail: rail(),
  currentPath: "src/a.ts",
  currentIsStaged: false,
  changeLabel: "Add the parser",
  onOpen: () => {},
  onCollapse: () => {},
  ...over,
});

/** A stand-in History body, so the rail's tab plumbing is tested on its own. */
const historyBody = createRawSnippet(() => ({
  render: () => `<div data-test-history>graph body</div>`,
}));

describe("DiffFileRail", () => {
  it("lists every file with its churn", () => {
    const { body } = render(DiffFileRail, { props: props() });
    expect(body).toContain("a.ts");
    expect(body).toContain("b.ts");
    expect(body).toContain("+10 −2");
  });

  it("renders shared preview markers without a second query path", () => {
    const markers = new Map([
      [
        "src/a.ts",
        {
          kind: "breaks" as const,
          label: "3",
          title: "3 broken callers",
          brokenTotal: 3,
        },
      ],
    ]);
    const { body } = render(DiffFileRail, {
      props: props({ previewMarkers: markers }),
    });
    expect(body).toContain('data-preview-marker="breaks"');
    expect(body).toContain(">3<");
  });

  it("marks the file currently on screen", () => {
    const { body } = render(DiffFileRail, { props: props() });
    expect(body).toContain('aria-current="true"');
    expect(body).toContain('data-selected="true"');
  });

  it("renders file rows through ListRowButton at at least 24px without emitting aria-expanded on files", () => {
    const { body } = render(DiffFileRail, { props: props() });
    expect(body).toContain("gp-row");
    expect(body).toContain("height: 26px;");
    expect(body).toContain("min-height: 26px;");
    expect(body).not.toContain("aria-expanded");
  });

  it("says when the list was cut short, rather than passing it off as whole", () => {
    const { body } = render(DiffFileRail, {
      props: props({ rail: rail({ commitFilesTruncated: true, commitFilesTotal: 312 }) }),
    });
    expect(body).toContain("showing 2 of 312 files");
  });

  it("adds no truncation chrome when the list is complete", () => {
    expect(render(DiffFileRail, { props: props() }).body).not.toContain("showing");
  });

  it("distinguishes the staged side of a worktree file", () => {
    const worktreeRail = buildFileRail({
      selectionKind: "file",
      commitFiles: null,
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [
        { path: "a.ts", status_code: "M", is_staged: true, additions: 1, deletions: 0 },
        { path: "a.ts", status_code: "M", is_staged: false, additions: 2, deletions: 0 },
      ],
    });
    const { body } = render(DiffFileRail, { props: props({ rail: worktreeRail }) });
    expect(body).toContain("staged");
  });

  it("escapes a hostile path rather than emitting it as markup", () => {
    const nasty = buildFileRail({
      selectionKind: "commit",
      commitFiles: [
        { path: "<script>alert(1)</script>.ts", status_code: "M", additions: 0, deletions: 0 },
      ],
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [],
    });
    const { body } = render(DiffFileRail, { props: props({ rail: nasty }) });
    expect(body).not.toContain("<script>alert(1)</script>");
  });

  it("sizes file rows from densityStore with a 24px minimum floor", () => {
    try {
      densityStore.setDensity("comfortable");
      const comfortable = render(DiffFileRail, { props: props() }).body;
      expect(comfortable).toContain("height: 26px;");
      expect(comfortable).toContain("min-h-6");

      densityStore.setDensity("compact");
      const compact = render(DiffFileRail, { props: props() }).body;
      expect(compact).toContain("height: 24px;");
      expect(compact).toContain("min-h-6");
    } finally {
      densityStore.setDensity("comfortable");
    }
  });
});

describe("DiffFileRail tells its files apart", () => {
  const sameName = buildFileRail({
    selectionKind: "commit",
    commitFiles: [
      { path: "src/analyzer/mod.rs", status_code: "M", additions: 1, deletions: 0 },
      { path: "src/codeintel/mod.rs", status_code: "M", additions: 2, deletions: 0 },
      { path: "docs/README.md", status_code: "M", additions: 3, deletions: 0 },
    ],
    commitFilesTruncated: false,
    commitFilesTotal: 0,
    statuses: [],
  });

  it("qualifies rows whose basenames collide", () => {
    // The regression: this repository's own head commit listed `mod.rs` eight
    // times and `plugin.json` three times, all identical, in a 224px column.
    const { body } = render(DiffFileRail, {
      props: props({ rail: sameName, currentPath: "src/analyzer/mod.rs" }),
    });
    expect(body).toContain("analyzer/");
    expect(body).toContain("codeintel/");
  });

  it("leaves a unique basename alone rather than qualifying everything", () => {
    const { body } = render(DiffFileRail, { props: props({ rail: sameName }) });
    // Scoped to the dimmed prefix span: the full path is still in the row's
    // title attribute, which is where it belongs.
    const prefixes = [...body.matchAll(/opacity-55[^>]*>([^<]*)</g)].map((m) => m[1]);
    expect(prefixes).toContain("analyzer/");
    expect(prefixes).toContain("codeintel/");
    expect(prefixes).not.toContain("docs/");
  });

  it("keeps the full path available as the row's tooltip", () => {
    const { body } = render(DiffFileRail, { props: props({ rail: sameName }) });
    expect(body).toContain('title="src/analyzer/mod.rs"');
  });

  it("offers a filter and a tree, because a two-hundred-file list needs both", () => {
    const { body } = render(DiffFileRail, { props: props({ rail: sameName }) });
    expect(body).toContain('aria-label="Filter files in this diff"');
    expect(body).toContain('aria-label="File list layout"');
  });

  it("can be resized, so a fixed column is not a fixed cost", () => {
    const { body } = render(DiffFileRail, {
      props: props({ rail: sameName, onResize: () => {} }),
    });
    expect(body).toContain('aria-label="Resize the file list"');
    expect(body).toContain('aria-valuenow');
  });

  it("says so when the change has no files at all", () => {
    const empty = buildFileRail({
      selectionKind: "commit",
      commitFiles: [],
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [],
    });
    const { body } = render(DiffFileRail, { props: props({ rail: empty }) });
    expect(body).toContain("No files in this change.");
  });
});

describe("DiffViewer wiring", () => {
  const source = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");

  it("carries its own file list so reading a second file is not a round trip", () => {
    // The regression: a commit's files are listed by CommitDetails, which
    // lives only in the Graph view, so opening one switched views and the
    // list vanished with the view that owned it.
    expect(source).toContain("DiffFileRail");
    expect(source).toContain("buildFileRail");
  });

  it("does not depend on the Graph view having run first", () => {
    // A restored session opens straight onto a persisted commit selection
    // with the graph store empty; the rail must fetch the list itself.
    expect(source).toContain("cmd_get_commit_files");
  });

  it("owns the rail's tab so it survives a file switch", () => {
    expect(source).toContain("bind:tab={railTab}");
  });

  it("reads a range selection's kind from the store, not from which ids are set", () => {
    // The regression: `commitId ? "commit" : filePath ? "file" : "range"` read
    // a range selection (filePath `from...to`, no commit) as a worktree file,
    // and offered the working tree's files beside a branch comparison.
    expect(source).toContain("selectionKind: $repoStore.selectionKind,");
    expect(source).not.toMatch(/selectedFilePath\s*\?\s*"file"\s*:\s*"range"/);
  });

  it("lists a comparison's files from the comparison, not from either commit", () => {
    expect(source).toContain('"cmd_get_compare_files"');
    expect(source).toContain("selectCompareFileDiff(compareBase, commitId, entry.path, compareMode)");
  });

  it("toggles the History tab with ⌥H by physical key", () => {
    // Option+H types "˙" on macOS; matching `event.key` would never fire there.
    expect(source).toContain('event.code === "KeyH"');
  });

  it("gates RungFilterControl on file selection and impact availability", () => {
    expect(source).toContain("{#if currentFilePath && impactAvailable}");
    expect(source).toContain("<RungFilterControl");
  });

  it("mounts BlastRadiusPanel inside the right-hand diff column after DiffFileRail", () => {
    const railIdx = source.indexOf("</DiffFileRail>");
    const blastIdx = source.indexOf("<BlastRadiusPanel");
    expect(railIdx).toBeGreaterThan(-1);
    expect(blastIdx).toBeGreaterThan(railIdx);
  });
});

describe("DiffFileRail tabs", () => {
  it("offers Files and History when a history body is given", () => {
    const { body } = render(DiffFileRail, { props: props({ history: historyBody }) });
    expect(body).toContain('role="tablist"');
    expect(body).toContain("Files");
    expect(body).toContain("History");
    // Files is the default: the file list shows, the history body does not.
    expect(body).toContain('aria-label="Filter files in this diff"');
    expect(body).not.toContain("data-test-history");
  });

  it("gives the History tab the whole column, with no file list beside it", () => {
    // Two stacked scrollers in one narrow column fought over every wheel
    // event; one tab owns the height at a time.
    const { body } = render(DiffFileRail, { props: props({ history: historyBody, tab: "history" }) });
    expect(body).toContain("data-test-history");
    expect(body).not.toContain('aria-label="Filter files in this diff"');
  });

  it("offers no tabs when there is no history to show", () => {
    const { body } = render(DiffFileRail, { props: props({ tab: "history" }) });
    expect(body).not.toContain('role="tablist"');
    expect(body).toContain('aria-label="Filter files in this diff"');
  });

  it("names the change on screen from either tab, so neither has to be opened", () => {
    for (const tab of ["files", "history"] as const) {
      const { body } = render(DiffFileRail, { props: props({ history: historyBody, tab }) });
      expect(body, tab).toContain("Add the parser");
    }
  });

  it("names a comparison and offers the way out of it", () => {
    const { body } = render(DiffFileRail, {
      props: props({ comparing: "abc1234..def5678", onExitCompare: () => {} }),
    });
    expect(body).toContain("abc1234..def5678");
    expect(body).toContain("data-exit-compare");
  });

  it("heads a comparison's file list as compared files", () => {
    const compared = buildFileRail({
      selectionKind: "compare",
      commitFiles: [{ path: "src/a.ts", status_code: "M", additions: 1, deletions: 1 }],
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [],
    });
    expect(render(DiffFileRail, { props: props({ rail: compared }) }).body).toContain("Compared files");
  });

  it("consolidates the rail header to two compact rows with a single file count", () => {
    const tabbed = render(DiffFileRail, { props: props({ history: historyBody }) }).body;
    expect(tabbed.match(/data-testid="rail-file-count"/g)?.length).toBe(1);
    expect(tabbed).not.toContain("Commit files");
    expect(tabbed).toContain('data-testid="rail-controls-row"');
    // Filter input and list/tree toggle share the second compact row.
    const controlsStart = tabbed.indexOf('data-testid="rail-controls-row"');
    const filterIdx = tabbed.indexOf('aria-label="Filter files in this diff"');
    const layoutIdx = tabbed.indexOf('aria-label="File list layout"');
    expect(filterIdx).toBeGreaterThan(controlsStart);
    expect(layoutIdx).toBeGreaterThan(filterIdx);

    const untabbed = render(DiffFileRail, { props: props() }).body;
    expect(untabbed.match(/data-testid="rail-file-count"/g)?.length).toBe(1);
    expect(untabbed.match(/Commit files/g)?.length).toBe(1);
  });
});

const graphRow = (id: string, over: Partial<VisualCommitRow> = {}): VisualCommitRow => ({
  id,
  parent_ids: [],
  summary: `summary ${id}`,
  author_name: "Ada",
  author_email: "ada@example.com",
  timestamp: 1_700_000_000,
  lane: 0,
  color_index: 0,
  active_lanes: [0],
  active_lane_colors: [0],
  connections: [],
  is_merge: false,
  is_root: false,
  ...over,
});

const historyRows = [
  graphRow("a1b2c3d4e5f6", { summary: "Add the parser" }),
  graphRow("b2c3d4e5f6a1", { summary: "", author_name: "Bob", is_merge: true }),
];

const historyProps = (over = {}) => ({
  rows: historyRows,
  refsByCommit: new Map([["a1b2c3d4e5f6", [{ name: "main", kind: "current-branch" as const }]]]),
  closeTargets: new Map(),
  authorCounts: new Map(),
  selectedCommitId: "a1b2c3d4e5f6",
  workingTreeCount: 3,
  width: 248,
  hover: null,
  freshness: {},
  onHover: () => {},
  onVisible: () => {},
  onLoadMore: () => {},
  onOpenCommit: () => {},
  onCompare: () => {},
  onExitCompare: () => {},
  onPickWorkingTree: () => {},
  ...over,
});

describe("DiffHistoryGraph", () => {
  it("lists the graph's commits so switching change needs no trip to Graph", () => {
    const { body } = render(DiffHistoryGraph, { props: historyProps() });
    expect(body).toContain("Add the parser");
    expect(body).toContain("a1b2c3d");
    expect(body).toContain("Ada");
    // The branch that points at a commit is on its row.
    expect(body).toContain(">main<");
  });

  it("marks the commit currently on screen", () => {
    const { body } = render(DiffHistoryGraph, { props: historyProps() });
    expect(body).toMatch(/data-commit-id="a1b2c3d4e5f6"[^>]*aria-selected="true"|aria-selected="true"[^>]*data-commit-id="a1b2c3d4e5f6"/);
  });

  it("offers uncommitted work as a first-class entry", () => {
    // It is the one thing a reader returns to most, and the only entry that
    // is not in the graph at all.
    const { body } = render(DiffHistoryGraph, { props: historyProps({ selectedCommitId: null }) });
    expect(body).toContain("Uncommitted changes");
    expect(body).toContain('aria-current="true"');
  });

  it("says a clean tree is clean rather than showing a zero", () => {
    expect(render(DiffHistoryGraph, { props: historyProps({ workingTreeCount: 0 }) }).body).toContain("clean");
  });

  it("shows neither count nor 'clean' when the tree was not counted", () => {
    // -1 is "not counted"; rendering it as clean would assert something the
    // app does not know.
    const { body } = render(DiffHistoryGraph, { props: historyProps({ workingTreeCount: -1 }) });
    const entry = body.slice(body.indexOf("Uncommitted changes"), body.indexOf("Uncommitted changes") + 200);
    expect(entry).not.toContain("clean");
  });

  it("names an empty commit message instead of rendering a blank row", () => {
    expect(render(DiffHistoryGraph, { props: historyProps() }).body).toContain("(no commit message)");
  });

  it("says a merge is a merge in words, not only as a canvas shape", () => {
    expect(render(DiffHistoryGraph, { props: historyProps() }).body).toContain("merge commit");
  });

  it("marks the comparison's base on its row", () => {
    const { body } = render(DiffHistoryGraph, { props: historyProps({ compareBase: "b2c3d4e5f6a1" }) });
    expect(body).toContain(">base<");
  });

  it("says where the loaded history ends, and offers Try again when older history failed", () => {
    expect(render(DiffHistoryGraph, { props: historyProps() }).body).toContain("Start of the loaded history");
    const failed = render(DiffHistoryGraph, {
      props: historyProps({ hasMore: true, loadError: "git exploded" }),
    }).body;
    expect(failed).toContain("Couldn't load older history. git exploded");
    expect(failed).toContain("Try again");
  });

  it("is one listbox the keyboard can drive", () => {
    const { body } = render(DiffHistoryGraph, { props: historyProps() });
    expect(body).toContain('role="listbox"');
    expect(body).toContain('role="option"');
  });

  it("scopes its row ids, so the sidebar's copy and the Diff view's never share an id", () => {
    expect(render(DiffHistoryGraph, { props: historyProps() }).body).toContain('id="diff-history-a1b2c3d4e5f6"');
    const scoped = render(DiffHistoryGraph, { props: historyProps({ idPrefix: "sidebar-graph" }) }).body;
    expect(scoped).toContain('id="sidebar-graph-a1b2c3d4e5f6"');
    expect(scoped).not.toContain('id="diff-history-');
  });

  it("renders four mutually exclusive zero-row states outside the hidden scroller", () => {
    const loadingBody = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], isLoading: true }),
    }).body;
    expect(loadingBody).toContain("data-diff-history-loading");
    expect(loadingBody).toContain('aria-busy="true"');
    expect(loadingBody).not.toContain("No commits loaded yet.");
    expect(loadingBody).not.toContain("No commits yet");

    const errorBody = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], error: "git log failed", onRetry: () => {} }),
    }).body;
    expect(errorBody).toContain("data-diff-history-error");
    expect(errorBody).toContain('role="alert"');
    expect(errorBody).toContain("git log failed");
    expect(errorBody).toContain("Try again");
    expect(errorBody).not.toContain("data-diff-history-loading");
    expect(errorBody).not.toContain("No commits match the filters");

    const filteredBody = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], hasActiveFilter: true, onClearFilter: () => {} }),
    }).body;
    expect(filteredBody).toContain("data-diff-history-filtered-empty");
    expect(filteredBody).toContain("No commits match the filters");
    expect(filteredBody).toContain("Clear filters");
    expect(filteredBody).not.toContain("data-diff-history-error");

    const emptyBody = render(DiffHistoryGraph, {
      props: historyProps({ rows: [] }),
    }).body;
    expect(emptyBody).toContain("data-diff-history-empty");
    expect(emptyBody).toContain("No commits yet");
    expect(emptyBody).not.toContain("Clear filters");
    expect(emptyBody).not.toContain("No commits loaded yet.");
  });

  it("renders non-zero-row store errors outside the scroller footer without duplicating loadError", () => {
    const body = render(DiffHistoryGraph, {
      props: historyProps({ error: "refresh failed", loadError: "refresh failed", onRetry: () => {} }),
    }).body;
    expect(body).toContain("data-diff-history-stale-error");
    expect(body).toContain('role="alert"');
    expect(body).toContain("Couldn't load commits. refresh failed");
    expect(body).toContain("Try again");
    expect(body.indexOf("data-diff-history-stale-error")).toBeLessThan(body.indexOf('role="listbox"'));
    expect(body).not.toContain("Couldn't load older history.");
  });

  it("renders loading skeleton, error alert with Try again, filtered-empty with Clear filters, and true-empty via HistoryPaneStatus", () => {
    const loading = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], isLoading: true }),
    }).body;
    expect(loading).toContain('role="status"');
    expect(loading).toContain("data-skeleton-shown");
    expect(loading).not.toContain("No commits loaded yet.");

    const failed = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], error: "git rev-list failed", onRetry: () => {} }),
    }).body;
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("Couldn't load commits.");
    expect(failed).toContain("git rev-list failed");
    expect(failed).toContain("Try again");

    const filteredEmpty = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], hasActiveFilter: true, onClearFilter: () => {} }),
    }).body;
    expect(filteredEmpty).toContain("No commits match the filters");
    expect(filteredEmpty).toContain("Clear filters");

    const trueEmpty = render(DiffHistoryGraph, {
      props: historyProps({ rows: [], hasActiveFilter: false }),
    }).body;
    expect(trueEmpty).toContain("No commits yet");
    expect(trueEmpty).not.toContain("Clear filters");
  });
});

describe("CommitGraphRail state propagation", () => {
  const railSource = readFileSync(new URL("./CommitGraphRail.svelte", import.meta.url), "utf8");

  it("forwards graphStore loading/error (retry replays errorRequest) and filterStore active state with retry and clear callbacks", () => {
    expect(railSource).toContain("$graphStore.isLoading");
    expect(railSource).toContain("$graphStore.error");
    expect(railSource).toContain('$filterStore.searchQuery.trim() !== "" || Boolean($filterStore.selectedBranch)');
    expect(railSource).toContain("graphStore.retry(");
    expect(railSource).toContain("filterStore.clear()");
    expect(railSource).toContain("onRetry={retryLoad}");
    expect(railSource).toContain("onClearFilter={clearFilter}");
  });
});

describe("DiffFileRail resize handle", () => {
  const source = readFileSync(new URL("./DiffFileRail.svelte", import.meta.url), "utf8");

  it("is a real window splitter, not a pointer-only grab strip", () => {
    // A drag handle with no keyboard path is unreachable without a mouse, and
    // one that does not report its bounds cannot be read by a screen reader.
    const { body } = render(DiffFileRail, { props: props({ onResize: () => {} }) });
    expect(body).toContain('role="separator"');
    expect(body).toContain('aria-orientation="vertical"');
    expect(body).toContain('tabindex="0"');
    expect(body).toMatch(/aria-valuenow="\d+"/);
    expect(body).toContain('aria-valuemin="180"');
    expect(body).toContain('aria-valuemax="520"');
  });

  it("draws no handle at all when the caller cannot resize", () => {
    expect(render(DiffFileRail, { props: props() }).body).not.toContain('role="separator"');
  });

  it("answers to every key the splitter pattern defines", () => {
    // Arrows step; Home/End jump to narrowest and widest. Stepping alone
    // makes "as narrow as it goes" a dozen keypresses.
    for (const key of ["ArrowLeft", "ArrowRight", "Home", "End"]) {
      expect(source, key).toContain(`event.key === "${key}"`);
    }
  });

  it("clamps every keyboard move to the handle's own bounds", () => {
    // The reported aria-valuemin/max and the values the keys produce have to
    // be the same two numbers, or the control lies about its range.
    expect(source).toContain("Math.max(MIN_WIDTH, width - step)");
    expect(source).toContain("Math.min(MAX_WIDTH, width + step)");
    expect(source).toContain("onResize(MIN_WIDTH)");
    expect(source).toContain("onResize(MAX_WIDTH)");
    expect(source).toContain("Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, next))");
  });

  it("memoizes tree preparation separately from folder collapse state", () => {
    // Toggling a folder mutates `collapsed`; tree construction must stay in
    // its own `$derived` so folder toggles only re-flatten rows.
    expect(source).toMatch(/const preparedTree = \$derived\([\s\S]*prepareRailTree\(visibleEntries, query\)/);
    expect(source).toContain("flattenPreparedRailTree(preparedTree, (dir) => collapsed.has(dir))");
  });
});

describe("DiffFileRail row height floor", () => {
  it("sizes rows from densityStore and keeps every row at least 24px tall", () => {
    try {
      densityStore.setDensity("spacious");
      const spaciousBody = render(DiffFileRail, { props: props() }).body;
      expect(spaciousBody).toContain("height: 30px");
      expect(spaciousBody).not.toContain("height: 22px");

      densityStore.setDensity("compact");
      const compactBody = render(DiffFileRail, { props: props() }).body;
      expect(compactBody).toContain("height: 24px");
      expect(compactBody).not.toContain("height: 22px");
    } finally {
      densityStore.setDensity("comfortable");
    }
  });
});

describe("DiffFileRail single-file discard", () => {
  it("renders a Discard changes button only for unstaged worktree rows when onDiscard is provided", () => {
    const worktreeRail = buildFileRail({
      selectionKind: "file",
      commitFiles: null,
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [
        { path: "src/staged.ts", status_code: "M ", is_staged: true, additions: 1, deletions: 0 },
        { path: "src/unstaged.ts", status_code: " M", is_staged: false, additions: 2, deletions: 0 },
      ],
    });
    const { body } = render(DiffFileRail, {
      props: props({ rail: worktreeRail, onDiscard: () => {} }),
    });
    expect(body.match(/aria-label="Discard changes"/g)).toHaveLength(1);
    expect(body).toContain('title="Discard changes"');
  });

  it("never renders Discard changes on commit or compare rails", () => {
    const commitBody = render(DiffFileRail, {
      props: props({ onDiscard: () => {} }),
    }).body;
    expect(commitBody).not.toContain('aria-label="Discard changes"');

    const compareRail = buildFileRail({
      selectionKind: "compare",
      commitFiles: [{ path: "src/a.ts", status_code: "M", additions: 1, deletions: 1 }],
      commitFilesTruncated: false,
      commitFilesTotal: 0,
      statuses: [],
    });
    const compareBody = render(DiffFileRail, {
      props: props({ rail: compareRail, onDiscard: () => {} }),
    }).body;
    expect(compareBody).not.toContain('aria-label="Discard changes"');
  });
});
