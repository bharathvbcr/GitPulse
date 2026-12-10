<script lang="ts">
  import { untrack } from "svelte";
  import type { BlameLine, BlameOptions } from "../files/types";
  import type { LineHistoryReport } from "../investigation/types";
  import { cancelCodeintelQuery, newCodeintelCancelToken } from "../codeintel/client";
  import { interfaceStore } from "../stores/interfaceStore";
  import { resolveRowHeight } from "../ui/density";
  import { effectiveCssScale } from "../ui/uiScale";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import { Bug, CornerLeftUp, FileCode, History, ScanSearch, Search, Undo2, X } from "@lucide/svelte";
  import { openSuspectsFor } from "../codeintel/openSuspects";
  import { openInvestigation } from "../investigation/openInvestigation";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { formatError } from "../ui/formatError";
  import { coverageHitClass } from "../coverage/format";
  import { buildHitMap, fetchFileCoverage, hitBadgeClass } from "../coverage/fileCoverage";
  import { plural, shortHash } from "../format";
  import { timestampFormat } from "../ui/timestampFormat";
  import {
    bandColor,
    blameRowTint,
    buildAgeTicks,
    areBlameLinesEqual,
    buildBlameTimeline,
    columnHeight,
    describePeriod,
    formatShare,
    granularityLabel,
    isUncommittedLine,
    sameSelection,
    selectionLabel,
    selectionMatches,
    toneColor,
    type BandShare,
    type BlamePeriod,
    type BlameSelection,
  } from "../metrics/blameTimeline";
  // The rail is a map of a scrolling list, which the diff minimap already
  // solved. Same geometry, same centring rule, no second copy.
  import { ratioFromPointer, scrollForRatio, viewportBand } from "../diff/minimap";
  import { reportPanelError } from "../diagnostics/report";
  import { paneDetails } from "../diagnostics/paneCrash";
  import VirtualList from "./VirtualList.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import FindField from "./FindField.svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { debounce } from "../async/debounce";
  import { SEARCH_DEBOUNCE_MS } from "../files/searchLimits";
  import {
    EMPTY_SEARCH,
    findMatches,
    firstMatchFrom,
    matchLabel,
    sliceTokensWithMatches,
    stepMatch,
    type LineMatchRange,
  } from "../text/lineSearch";
  import { goToLineTarget } from "../files/revealRequests";
  import { extractSelectionSeed } from "../files/fileSearchTarget";
  import { describeFailure } from "../ui/copy/describeFailure";

  /** Tallest timeline column, in px. The strip is chrome, not a chart pane. */
  const AXIS_HEIGHT = 30;

  let filePath = $state("");
  // Raw: replaced wholesale with each blame answer (thousands of rows), never
  // edited in place.
  let blameLines: BlameLine[] = $state.raw([]);
  /**
   * The instant this file's blame is measured against.
   *
   * Captured once per load rather than read as `Date.now()` inside the derived
   * timeline: the axis, the row tints and the bucket filter all have to agree
   * on when "now" is, and a clock read per recomputation lets a line drift
   * across a band boundary between the column that counted it and the filter
   * that selects it.
   */
  let blameNow = $state(0);
  /** The one period, off-axis group or age band the gutter is filtered to. */
  let selection = $state<BlameSelection | null>(null);
  /** Two-way with the list, so the rail can drive it and follow it. */
  let listScroll = $state(0);
  /** The rail's height IS the list's viewport height: they are siblings. */
  let railHeight = $state(0);
  /** Commit under the pointer, so a commit's lines highlight as one block. */
  let hoverCommit = $state<string | null>(null);
  let coverageHits = $state<Map<number, number>>(new Map());
  // Distinguishes "file has no coverage data" (dim dots) from "the coverage
  // lookup itself failed" — a silent catch would conflate the two.
  let coverageFailed = $state(false);
  let isLoading = $state(false);
  let errorMsg = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;
  const contentRevisions = repoStore.contentRevisions;
  /** Blame investigation flags; preserved across parent-stepping revisions. */
  let ignoreWhitespace = $state(false);
  let detectMoves = $state(false);
  let detectCopies = $state(false);
  let useIgnoreRevs = $state(false);

  const DEFAULT_IGNORE_REVS_FILE = ".git-blame-ignore-revs";

  function currentBlameOptions(): BlameOptions | null {
    if (!ignoreWhitespace && !detectMoves && !detectCopies && !useIgnoreRevs) {
      return null;
    }
    return {
      ignore_whitespace: ignoreWhitespace,
      detect_moved: detectMoves,
      detect_copied: detectCopies,
      ignore_revs_file: useIgnoreRevs ? DEFAULT_IGNORE_REVS_FILE : null,
    };
  }

  function optionsKey(opts: BlameOptions | null): string {
    if (!opts) return "0000";
    return `${opts.ignore_whitespace ? 1 : 0}${opts.detect_moved ? 1 : 0}${opts.detect_copied ? 1 : 0}${opts.ignore_revs_file ?? ""}`;
  }

  /** Line-range selection and adjacent Line History (`git log -L`) drawer. */
  let selectedRange = $state<{ anchor: number; start: number; end: number } | null>(null);
  let lineHistoryOpen = $state(false);
  let lineHistoryLoading = $state(false);
  let lineHistoryError = $state<string | null>(null);
  let lineHistoryReport = $state.raw<LineHistoryReport | null>(null);
  let lineHistoryGuard: AsyncGuard | null = null;
  let lineHistoryCancelToken: string | null = null;
  /** The path the open Line History was read for; its diffs open at that path. */
  let lineHistoryPath = $state<string | null>(null);

  function cancelLineHistory() {
    lineHistoryGuard?.cancel();
    lineHistoryGuard = null;
    if (lineHistoryCancelToken) {
      const token = lineHistoryCancelToken;
      lineHistoryCancelToken = null;
      void cancelCodeintelQuery(token).catch(() => false);
    }
    lineHistoryLoading = false;
  }

  function closeLineHistory() {
    cancelLineHistory();
    lineHistoryOpen = false;
  }

  function selectBlameLine(lineNo: number, shiftKey: boolean) {
    if (shiftKey && selectedRange) {
      const anchor = selectedRange.anchor;
      selectedRange = {
        anchor,
        start: Math.min(anchor, lineNo),
        end: Math.max(anchor, lineNo),
      };
    } else if (selectedRange && selectedRange.start === lineNo && selectedRange.end === lineNo) {
      selectedRange = null;
      closeLineHistory();
      return;
    } else {
      selectedRange = { anchor: lineNo, start: lineNo, end: lineNo };
    }
    if (lineHistoryOpen) {
      void loadLineHistory();
    }
  }

  async function loadLineHistory() {
    const repo = $currentRepoPath;
    const targetPath = atRevision?.path ?? filePath;
    const range = selectedRange;
    if (!repo || !targetPath || !range) return;
    cancelLineHistory();
    const guard = createAsyncGuard();
    lineHistoryGuard = guard;
    const token = newCodeintelCancelToken();
    lineHistoryCancelToken = token;
    lineHistoryPath = targetPath;
    lineHistoryOpen = true;
    lineHistoryLoading = true;
    lineHistoryError = null;
    try {
      const report = await invoke<LineHistoryReport>("cmd_investigate_line_history", {
        repoPath: repo,
        filePath: targetPath,
        startLine: range.start,
        endLine: range.end,
        options: {
          revision: atRevision?.revision ?? null,
          max_commits: 25,
          skip: 0,
        },
        cancelToken: token,
      });
      if (!guard.isLive()) return;
      lineHistoryReport = report;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      lineHistoryError = formatError(err);
      lineHistoryReport = null;
    } finally {
      if (lineHistoryCancelToken === token) {
        lineHistoryCancelToken = null;
        lineHistoryLoading = false;
      }
    }
  }

  function reloadWithCurrentOptions() {
    const repo = $currentRepoPath;
    const path = atRevision?.path ?? $repoStore.selectedFilePath;
    if (!repo || !path) return;
    void loadBlameFor(repo, path, atRevision?.revision ?? null);
  }

  function toggleBlameOption(kind: "ws" | "moves" | "copies" | "ignoreRevs") {
    if (kind === "ws") ignoreWhitespace = !ignoreWhitespace;
    else if (kind === "moves") detectMoves = !detectMoves;
    else if (kind === "copies") detectCopies = !detectCopies;
    else useIgnoreRevs = !useIgnoreRevs;
    reloadWithCurrentOptions();
  }

  /**
   * One blame request: a path, and the revision it is read at — `null` for
   * the working tree. The path differs from the selected file once a step
   * crosses a rename, which is why it travels with the revision.
   */
  type BlameTarget = { repo: string; path: string; revision: string | null; options: BlameOptions | null };
  let running: BlameTarget | null = null;
  let queued: BlameTarget | null = null;
  /**
   * The steps taken back through history from the selected file, newest
   * last. Empty means the working tree is shown. Owned per selection: picking
   * another file returns to the working tree.
   */
  let revisionTrail = $state<{ revision: string; path: string; from: string }[]>([]);
  /** The selection the trail was started from, so a new pick can clear it. */
  let trailOrigin: string | null = null;
  const atRevision = $derived(revisionTrail.at(-1) ?? null);
  let disposed = false;
  const detailScope = paneDetails.register("blame");
  let requestCount = 0;
  let loadedSubject: string | null = null;

  async function loadBlameFor(
    repo: string,
    path: string,
    revision: string | null = null,
    explicitOptions: BlameOptions | null = currentBlameOptions(),
  ) {
    if (!repo || !path) return;
    const optKey = optionsKey(explicitOptions);
    const subject = `${repo}\u0000${path}\u0000${revision ?? ""}\u0000${optKey}`;
    if (running) {
      // One IPC pair at a time, plus the latest requested refresh. Content
      // storms cannot cancel/restart the same slow request indefinitely.
      if (
        running.repo !== repo ||
        running.path !== path ||
        running.revision !== revision ||
        optionsKey(running.options) !== optKey
      ) {
        inflight?.cancel();
        if (loadedSubject !== subject) {
          blameLines = [];
          selection = null;
          listScroll = 0;
          hoverCommit = null;
          coverageHits = new Map();
          coverageFailed = false;
        }
      }
      queued = { repo, path, revision, options: explicitOptions };
      if (loadedSubject !== subject || blameLines.length === 0) {
        isLoading = true;
      }
      errorMsg = null;
      coverageFailed = false;
      return;
    }
    running = { repo, path, revision, options: explicitOptions };
    detailScope.update(repo, "blame", { blame: ++requestCount });
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    if (loadedSubject !== subject || blameLines.length === 0) {
      isLoading = true;
    }
    errorMsg = null;
    // The previous file's verdict must not bleed into the loading frame:
    // old lines linger until the guard applies, so clear eagerly.
    coverageFailed = false;
    try {
      const blameArgs: Record<string, unknown> = {
        repoPath: repo,
        filePath: path,
        revision,
      };
      if (explicitOptions) {
        blameArgs.options = explicitOptions;
      }
      const [next, coverage] = await Promise.all([
        invoke<BlameLine[]>("cmd_get_file_blame", blameArgs),
        // Coverage describes the working tree; a historical blame has none,
        // and that is not a failed lookup.
        revision !== null
          ? Promise.resolve({ ok: true as const, hits: new Map<number, number>() })
          : fetchFileCoverage(repo, path)
              .then((res) => ({ ok: true as const, hits: buildHitMap(res.lines) }))
              .catch(() => ({ ok: false as const, hits: new Map<number, number>() })),
      ]);
      if (!guard.isLive()) return;
      const isSubjectChange = loadedSubject !== subject;
      const linesChanged = isSubjectChange || !areBlameLinesEqual(blameLines, next);
      if (linesChanged) {
        blameLines = next;
        blameNow = Date.now();
      }
      if (isSubjectChange) {
        // A period selected in the file being replaced says nothing about the
        // one arriving; carrying it over would open the new file pre-filtered.
        selection = null;
        listScroll = 0;
        hoverCommit = null;
        loadedSubject = subject;
      } else if (linesChanged) {
        // Same file, but lines updated: preserve scroll and verify active selection
        if (selection) {
          const nextTimeline = buildBlameTimeline(next, blameNow);
          if (selectionLabel(selection, nextTimeline) === null) {
            selection = null;
          }
        }
      }
      coverageHits = coverage.hits;
      coverageFailed = !coverage.ok;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      errorMsg = reportPanelError("blame", err);
      blameLines = [];
      selection = null;
      listScroll = 0;
      hoverCommit = null;
      coverageHits = new Map();
      coverageFailed = false;
      loadedSubject = null;
    } finally {
      if (guard.isLive()) isLoading = false;
      running = null;
      const next = queued;
      queued = null;
      if (next && !disposed) void loadBlameFor(next.repo, next.path, next.revision, next.options);
    }
  }

  /**
   * Reload the selected file after a failure.
   *
   * Retry used to mean re-typing the path into Blame's own box and pressing
   * Enter — the box was the only way back, and it existed only because Blame
   * was a destination you could arrive at with nothing selected. Code's
   * Explorer owns picking a file now, so what is left here is the one
   * thing a selection cannot express: asking for the same file again. The
   * store does not notify for an unchanged value, so this calls the loader
   * directly.
   */
  function retryBlame() {
    const repo = $repoStore.currentPath;
    const path = $repoStore.selectedFilePath;
    if (!repo || !path) return;
    const at = atRevision;
    void loadBlameFor(repo, at?.path ?? path, at?.revision ?? null);
  }

  /**
   * Blame the file as it stood just before `line`'s commit — the parent git
   * blamed through, at the path the file had there. This is how a reader
   * gets past a reformat or a move to the change that really wrote the line.
   */
  function stepToParent(line: BlameLine) {
    const repo = $repoStore.currentPath;
    const parent = line.previous_commit;
    const parentPath = line.previous_path;
    if (!repo || !parent || !parentPath) return;
    if (revisionTrail.length === 0) trailOrigin = $repoStore.selectedFilePath;
    revisionTrail = [...revisionTrail, { revision: parent, path: parentPath, from: line.commit_id }];
    void loadBlameFor(repo, parentPath, parent);
  }

  /** Undo one step; undoing the first lands back on the working tree. */
  function stepBack() {
    const repo = $repoStore.currentPath;
    const path = $repoStore.selectedFilePath;
    if (!repo || !path || revisionTrail.length === 0) return;
    revisionTrail = revisionTrail.slice(0, -1);
    const at = revisionTrail.at(-1);
    if (!at) trailOrigin = null;
    void loadBlameFor(repo, at?.path ?? path, at?.revision ?? null);
  }

  function returnToWorkingTree() {
    const repo = $repoStore.currentPath;
    const path = $repoStore.selectedFilePath;
    revisionTrail = [];
    trailOrigin = null;
    if (repo && path) void loadBlameFor(repo, path, null);
  }

  $effect(() => {
    return () => {
      disposed = true;
      queued = null;
      inflight?.cancel();
      cancelLineHistory();
      detailScope.dispose();
    };
  });

  // Selection- and freshness-driven blame load, memoized on a fingerprint of
  // its real dependencies. Status-poll emissions only re-evaluate the derived
  // fingerprint unless something that can change blame output moved: the
  // selection, the file's worktree/index status, or the checked-out branch's
  // tip (external commits land through watcher refreshes).
  const blameFingerprint = $derived.by(() => {
    const selected = $repoStore.selectedFilePath;
    const repo = $currentRepoPath;
    const fileStatus = selected
      ? $repoStore.statuses.find((s) => s.path === selected)
      : undefined;
    const statusCode = fileStatus
      ? `${fileStatus.status_code}:${fileStatus.is_staged}:${fileStatus.additions}:${fileStatus.deletions}`
      : "";
    const tip =
      $repoStore.branches.find((b) => b.is_current)?.tip_commit_id ?? "";
    const revision = repo ? ($contentRevisions[repo] ?? "") : "";
    return `${repo ?? ""}\u0000${selected ?? ""}\u0000${statusCode}\u0000${tip}\u0000${revision}`;
  });

  const selectedPath = $derived($repoStore.selectedFilePath);
  $effect(() => {
    // Only a changed fingerprint invalidates this effect. Reading the whole
    // store here used to cancel the live guard on every poll, then skip its
    // replacement behind a hand-kept key: Loading… forever.
    void blameFingerprint;
    untrack(() => {
      const selected = selectedPath;
      const repo = $currentRepoPath;
      filePath = selected ?? "";
      if (revisionTrail.length > 0) {
        // A historical blame is fixed; worktree churn cannot change it. Only
        // a different selection ends the walk back through history.
        if (repo && selected === trailOrigin) return;
        revisionTrail = [];
        trailOrigin = null;
      }
      if (!repo || !selected) {
        queued = null;
        inflight?.cancel();
        blameLines = [];
        selection = null;
        listScroll = 0;
        hoverCommit = null;
        coverageHits = new Map();
        coverageFailed = false;
        errorMsg = null;
        isLoading = false;
        loadedSubject = null;
        return;
      }
      const subject = `${repo}\u0000${selected}\u0000\u0000${optionsKey(currentBlameOptions())}`;
      if (loadedSubject !== subject) {
        blameLines = [];
        selection = null;
        selectedRange = null;
        closeLineHistory();
        listScroll = 0;
        hoverCommit = null;
        coverageHits = new Map();
        coverageFailed = false;
        errorMsg = null;
      }
      void loadBlameFor(repo, selected);
    });
  });

  /**
   * The file's age distribution: one owner for the axis, the row tints and
   * the bucket filter, so a column cannot claim a share it would not select.
   */
  const timeline = $derived(buildBlameTimeline(blameLines, blameNow));

  /**
   * The selection's label, resolved against the timeline that is drawn.
   *
   * Null when the selection names something this file does not have, and then
   * the whole file shows. Filtering to nothing would read as "this file is
   * empty", which is the one thing a stale filter must not say.
   */
  const activeLabel = $derived(selectionLabel(selection, timeline));

  const visibleLines = $derived.by(() => {
    // Bound to a const before the closure reads it: a narrowed `let` does not
    // stay narrowed across one.
    const active = selection;
    if (active === null || activeLabel === null) return blameLines;
    return blameLines.filter((line) => selectionMatches(line, active, timeline));
  });

  const ROW = $derived(
    resolveRowHeight("blame", $interfaceStore.density, $effectiveCssScale),
  );

  let blameRootEl: HTMLDivElement | undefined = $state();
  let blameSearchOpen = $state(false);
  let blameSearchMode = $state<"find" | "line">("find");
  let blameSearchQuery = $state("");
  let blameDebouncedQuery = $state("");
  let blameCaseSensitive = $state(false);
  let blameRegex = $state(false);
  let blameMatchIdx = $state(0);
  let highlightedLineNo = $state<number | null>(null);
  let blameFindFieldRef: ReturnType<typeof FindField> | undefined = $state();
  let blameSearchInputEl: HTMLInputElement | undefined = $state();

  $effect(() => {
    void filePath;
    void atRevision;
    highlightedLineNo = null;
  });

  const applyBlameSearch = debounce((q: string) => (blameDebouncedQuery = q), SEARCH_DEBOUNCE_MS);
  $effect(() => {
    const next = blameSearchQuery;
    if (next === "") {
      applyBlameSearch.cancel();
      blameDebouncedQuery = "";
      return;
    }
    applyBlameSearch(next);
  });

  $effect(() => () => applyBlameSearch.cancel());

  const blameSearchResult = $derived(
    blameSearchOpen && blameDebouncedQuery.trim()
      ? findMatches(
          { length: visibleLines.length, at: (i: number) => visibleLines[i]?.content ?? "" },
          blameDebouncedQuery,
          { caseSensitive: blameCaseSensitive, regex: blameRegex },
        )
      : EMPTY_SEARCH,
  );
  const blameMatches = $derived(blameSearchResult.matches);

  function scrollToBlameRow(rowIndex: number) {
    listScroll = Math.max(0, rowIndex * ROW - 80);
  }

  function stepBlameMatch(delta: 1 | -1) {
    const next = stepMatch(blameMatchIdx, blameMatches.length, delta);
    if (next < 0) return;
    blameMatchIdx = next;
    const match = blameMatches[next];
    if (match) scrollToBlameRow(match.lineIndex);
  }

  let lastBlameSearchSig = "";
  $effect(() => {
    const sig = `${filePath}\u0000${activeLabel ?? ""}\u0000${visibleLines.length}\u0000${blameDebouncedQuery}\u0000${blameCaseSensitive}\u0000${blameRegex}\u0000${blameMatches.length}`;
    if (sig === lastBlameSearchSig) return;
    lastBlameSearchSig = sig;
    if (blameMatches.length === 0) {
      untrack(() => {
        blameMatchIdx = 0;
      });
      return;
    }
    const topRow = Math.max(
      0,
      Math.floor(untrack(() => listScroll) / Math.max(1, untrack(() => ROW))),
    );
    const anchor = firstMatchFrom(blameMatches, topRow);
    const nextIdx = anchor < 0 ? 0 : anchor;
    untrack(() => {
      blameMatchIdx = nextIdx;
      const match = blameMatches[nextIdx];
      if (blameDebouncedQuery.trim().length > 0 && match) {
        scrollToBlameRow(match.lineIndex);
      }
    });
  });

  const blameMatchesByRow = $derived.by(() => {
    const map = new Map<number, LineMatchRange[]>();
    if (!blameSearchOpen || !blameDebouncedQuery.trim()) return map;
    for (let i = 0; i < blameMatches.length; i += 1) {
      const m = blameMatches[i];
      const range: LineMatchRange = {
        start: m.colStart,
        end: m.colStart + m.length,
        active: i === blameMatchIdx,
      };
      const bucket = map.get(m.lineIndex);
      if (bucket) bucket.push(range);
      else map.set(m.lineIndex, [range]);
    }
    return map;
  });

  function handleBlameGoToLine(value: unknown) {
    const target = goToLineTarget(value, blameLines.length);
    if (target === null) return;
    highlightedLineNo = target;
    const inFiltered = selection === null || visibleLines.some((line) => line.line_no === target);
    if (!inFiltered) {
      selection = null;
    }
    const list = inFiltered ? visibleLines : blameLines;
    const rowIndex = list.findIndex((line) => line.line_no === target);
    const index = rowIndex >= 0 ? rowIndex : Math.min(target - 1, Math.max(0, list.length - 1));
    scrollToBlameRow(index);
  }

  function handleBlameKeydown(e: KeyboardEvent) {
    if (e.defaultPrevented) return;
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      e.stopPropagation();
      void blameFindFieldRef?.openFind(extractSelectionSeed(null, blameRootEl));
      return;
    }
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "g") {
      e.preventDefault();
      e.stopPropagation();
      void blameFindFieldRef?.openLine();
      return;
    }
    if (e.key === "F3" && !e.metaKey && !e.ctrlKey && !e.altKey && blameSearchOpen && blameMatches.length > 0) {
      e.preventDefault();
      e.stopPropagation();
      stepBlameMatch(e.shiftKey ? -1 : 1);
      return;
    }
    if (e.key === "Escape" && blameSearchOpen) {
      e.preventDefault();
      e.stopPropagation();
      blameFindFieldRef?.close();
    }
  }

  $effect(() => {
    const el = blameRootEl;
    if (!el) return;
    el.addEventListener("keydown", handleBlameKeydown);
    return () => el.removeEventListener("keydown", handleBlameKeydown);
  });

  /**
   * The rail maps the list ACTUALLY drawn, not the whole file: under a filter
   * the two are different lists, and a map of the other one points every mark
   * at a row that is not there. This is the diff minimap's lesson, restated
   * because the filter makes it easy to get wrong here too.
   */
  const ageTicks = $derived(buildAgeTicks(visibleLines, timeline.nowMs));
  const scrollBand = $derived(viewportBand(listScroll, railHeight, visibleLines.length, ROW));

  const summary = $derived.by(() => {
    const parts = [plural(timeline.totalLines, "line")];
    if (timeline.commits > 0) parts.push(plural(timeline.commits, "commit"));
    if (timeline.authors > 0) parts.push(plural(timeline.authors, "author"));
    if (timeline.medianAgeDays !== null) parts.push(`median age ${timeline.medianAgeDays}d`);
    return parts.join(" · ");
  });

  const axisStartLabel = $derived.by(() => {
    const first = timeline.periods[0];
    if (!first) return "";
    return first.foldedOlder ? `${first.label} or earlier` : first.label;
  });

  /** Click the active one again to clear it — one filter at a time. */
  function toggle(next: BlameSelection) {
    selection = sameSelection(selection, next) ? null : next;
    listScroll = 0;
  }

  function selectPeriod(period: BlamePeriod) {
    // An empty period has nothing to show; selecting it would blank the pane.
    if (period.lines === 0) return;
    toggle({ kind: "bucket", key: period.key });
  }

  function selectBand(share: BandShare) {
    if (share.lines === 0) return;
    toggle({ kind: "band", id: share.band.id });
  }

  const isSelected = $derived((next: BlameSelection) => sameSelection(selection, next));

  /**
   * Scroll the list to where the pointer landed on the rail.
   *
   * `scrollForRatio` centres the target rather than top-aligning it, which is
   * the difference between a map and a scrollbar: aiming at the last mark has
   * to show the last mark, and a top-aligned jump clamps it off screen.
   */
  function onRailPointer(event: PointerEvent) {
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
    const ratio = ratioFromPointer(event.clientY, rect.top, rect.height);
    listScroll = scrollForRatio(ratio, visibleLines.length, ROW, railHeight);
  }
</script>

<div bind:this={blameRootEl} class="flex-1 flex flex-col bg-background h-full text-xs font-mono select-none overflow-hidden">
  <!-- Toolbar -->
  <div class="px-4 py-2 flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 font-sans shrink-0">
    <div class="flex flex-1 items-center gap-3 min-w-0 basis-56">
      <FileCode size={16} class="text-accent shrink-0" />
      <!-- The file, named rather than typed. Blame is Explorer's other lens
           on the open file and reads the selection its tabs set, so a second
           path box here would be a second way to say the same thing — and the
           one that could disagree. Explorer's tree and its ⌘B toggle sit
           beside this pane; Blame no longer carries a tree of its own. -->
      <span data-blame-path class="truncate font-mono text-xs text-textPrimary" title={filePath || undefined}>
        {filePath || "No file selected"}
      </span>
      {#if filePath}
        <!-- Blame says who last touched each line; Suspects asks which recent
             commit could have broken this file, by what the call graph reaches. -->
        <button
          type="button"
          data-blame-suspects
          onclick={() => openSuspectsFor(filePath)}
          class="shrink-0 flex items-center gap-1 px-1.5 py-0.5 rounded-md font-sans text-meta text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
          title="Find suspects for this file: which commit since the last known good could have broken it, ranked by what the call graph reaches"
        >
          <Bug size={12} /> Suspects
        </button>
        <button
          type="button"
          data-blame-investigate
          onclick={() =>
            openInvestigation({
              mode: "blame",
              filePath: atRevision?.path ?? filePath,
              revision: atRevision?.revision ?? null,
              blameOptions: currentBlameOptions() ?? undefined,
              ...(selectedRange ? { lineStart: selectedRange.start, lineEnd: selectedRange.end } : {}),
              inspectorTab: "blame",
              autoRun: true,
            })}
          class="shrink-0 flex items-center gap-1 px-1.5 py-0.5 rounded-md font-sans text-meta text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
          title="Open this file in the Investigation workbench with filtered blame (-w, -M, -C), rename-following history, and line evolution"
        >
          <ScanSearch size={12} /> Investigate
        </button>
      {/if}
      {#if atRevision}
        <span
          data-blame-revision
          class="gp-chip shrink-0 font-sans"
          data-tone="accent"
          title="Blaming {atRevision.path} as it stood at {atRevision.revision}, the parent of {shortHash(atRevision.from)}"
        >
          at {shortHash(atRevision.revision)}{atRevision.path !== filePath ? ` · ${atRevision.path}` : ""}
        </span>
        <button
          type="button"
          onclick={stepBack}
          class="gp-btn shrink-0 font-sans"
          data-variant="ghost"
          data-size="sm"
          title={revisionTrail.length > 1 ? "Undo the last step back" : "Back to the working tree"}
        >
          <Undo2 size={11} /> Back
        </button>
        {#if revisionTrail.length > 1}
          <button
            type="button"
            onclick={returnToWorkingTree}
            class="gp-btn shrink-0 font-sans"
            data-variant="ghost"
            data-size="sm"
          >
            Working tree
          </button>
        {/if}
      {/if}
    </div>

    <!-- min-w-0 + flex-wrap: the summary and find controls wrap beneath the
         path on a narrow pane rather than squeezing the subject of the pane
         down to nothing. -->
    <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-meta text-textMuted min-w-0 max-w-full">
      {#if filePath}
        <div class="flex items-center gap-1 font-sans shrink-0" role="group" aria-label="Blame options" data-blame-options>
          <button
            type="button"
            data-blame-opt-ws
            aria-pressed={ignoreWhitespace}
            onclick={() => toggleBlameOption("ws")}
            class="gp-btn text-micro! {ignoreWhitespace ? 'bg-accent/15 text-accent border-accent!' : 'text-textMuted'}"
            data-size="sm"
            title="Ignore whitespace changes (-w)"
          >
            -w
          </button>
          <button
            type="button"
            data-blame-opt-moves
            aria-pressed={detectMoves}
            onclick={() => toggleBlameOption("moves")}
            class="gp-btn text-micro! {detectMoves ? 'bg-accent/15 text-accent border-accent!' : 'text-textMuted'}"
            data-size="sm"
            title="Detect moved lines within this file (-M)"
          >
            -M
          </button>
          <button
            type="button"
            data-blame-opt-copies
            aria-pressed={detectCopies}
            onclick={() => toggleBlameOption("copies")}
            class="gp-btn text-micro! {detectCopies ? 'bg-accent/15 text-accent border-accent!' : 'text-textMuted'}"
            data-size="sm"
            title="Detect lines copied from other files (-C)"
          >
            -C
          </button>
          <button
            type="button"
            data-blame-opt-ignore-revs
            aria-pressed={useIgnoreRevs}
            onclick={() => toggleBlameOption("ignoreRevs")}
            class="gp-btn text-micro! {useIgnoreRevs ? 'bg-accent/15 text-accent border-accent!' : 'text-textMuted'}"
            data-size="sm"
            title="Ignore revisions listed in .git-blame-ignore-revs (--ignore-revs-file)"
          >
            Ignore revs
          </button>
          {#if selectedRange}
            <button
              type="button"
              data-blame-line-history-btn
              onclick={() => void loadLineHistory()}
              class="gp-btn text-micro! flex items-center gap-1 {lineHistoryOpen ? 'bg-accent/15 text-accent border-accent!' : 'text-info'}"
              data-size="sm"
              title="Inspect git log -L history for selected lines {selectedRange.start}–{selectedRange.end}"
            >
              <History size={11} />
              <span>L{selectedRange.start}{selectedRange.end !== selectedRange.start ? `–${selectedRange.end}` : ""}</span>
            </button>
          {/if}
        </div>
        <div class="flex min-w-0 shrink items-center gap-1">
          <FindField
            bind:this={blameFindFieldRef}
            bind:open={blameSearchOpen}
            bind:mode={blameSearchMode}
            bind:query={blameSearchQuery}
            bind:caseSensitive={blameCaseSensitive}
            bind:regex={blameRegex}
            bind:input={blameSearchInputEl}
            registerControl
            label="Find in blame"
            placeholder="Find in blame…"
            shortcut={shortcutTextLabel("⌘F", $hostPlatform.os)}
            goToShortcut={shortcutTextLabel("⌘G", $hostPlatform.os)}
            lineCount={blameLines.length}
            status={matchLabel(blameSearchResult, blameMatchIdx)}
            invalid={blameSearchResult.invalid}
            hasMatches={blameMatches.length > 0}
            onstep={stepBlameMatch}
            ongotoline={handleBlameGoToLine}
          />
        </div>
      {/if}
      {#if blameLines.length > 0}
        <span class="tabular-nums truncate max-w-full" title="Across the whole file, not just the selected period">
          {summary}
        </span>
      {/if}
      {#if coverageFailed && blameLines.length > 0}
        <span
          class="flex items-center gap-1 text-warn"
          title="Coverage data couldn't be loaded; hit badges are unavailable."
        >
          <span class="w-2 h-2 rounded-full bg-warn shrink-0"></span> Coverage unavailable
        </span>
      {/if}
    </div>
  </div>

  <!--
    Code age timeline.

    Blame answers "who wrote this line". The strip answers the question the
    gutter could only be scrolled for: how much of this file is actually
    recent. Every column is a share of the WHOLE file, and the lines a time
    axis cannot hold — worktree-only, clock-skewed, undated — ride beside it as
    named chips rather than being quietly left out of the denominator.
  -->
  {#if blameLines.length > 0 && !errorMsg}
    <div class="px-4 py-2 font-sans shrink-0 flex flex-col gap-1.5">
      <div class="flex items-end gap-3">
        {#if timeline.periods.length > 0}
          <div class="flex-1 min-w-0 flex flex-col gap-1">
            <!--
              Tiles, not floating bars. Each period owns a full-height cell with
              a faint back, so the axis reads as one continuous strip and an
              empty month is visibly an empty month rather than a gap in the
              chrome. The fill inside still rises to the period's share, so the
              quantity is read off a height and not off an opacity.
            -->
            <div
              class="flex items-stretch gap-px rounded-sm overflow-hidden ring-1 ring-border/50"
              style:height={`${AXIS_HEIGHT}px`}
              role="group"
              aria-label="Code age timeline: share of the file by when each line last changed"
            >
              {#each timeline.periods as period (period.key)}
                <button
                  type="button"
                  class="flex-1 min-w-[2px] flex items-end transition-colors bg-background/60
                         focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent
                         {isSelected({ kind: 'bucket', key: period.key })
                           ? 'ring-1 ring-inset ring-accent bg-accent/10'
                           : period.lines > 0
                             ? 'hover:bg-surfaceHover'
                             : ''}"
                  aria-pressed={isSelected({ kind: "bucket", key: period.key })}
                  aria-disabled={period.lines === 0}
                  aria-label={describePeriod(period)}
                  title={describePeriod(period)}
                  onclick={() => selectPeriod(period)}
                >
                  {#if period.lines > 0}
                    <span
                      class="block w-full"
                      style:height={`${columnHeight(period.percent, timeline.peakPercent, AXIS_HEIGHT)}px`}
                      style:background-color={bandColor(period.band, "fill")}
                    ></span>
                  {:else}
                    <span class="block w-full h-px bg-border/60"></span>
                  {/if}
                </button>
              {/each}
            </div>
            <div class="flex items-center justify-between text-micro text-faint tabular-nums">
              <span class="truncate">{axisStartLabel}</span>
              <span class="truncate shrink-0 px-2">
                {formatShare(timeline.peakPercent)} peak · {granularityLabel(timeline.granularity)}
              </span>
              <span class="truncate text-right">{timeline.periods[timeline.periods.length - 1].label}</span>
            </div>
          </div>
        {:else}
          <p class="flex-1 min-w-0 text-meta text-textMuted leading-tight">
            No dated lines to place on a timeline.
          </p>
        {/if}

        <!--
          The legend, carrying the distribution and selecting on it.

          It was four static swatches restating a colour scale already visible
          in the rows. Each one now states its band's share of the file and
          filters to it, which is how "what in here has not been touched in
          three months" becomes a glance and a click. Both these and the chips
          come from the one age scale, and both partition the same file.
        -->
        <div class="shrink-0 flex flex-col items-end gap-1.5 text-micro text-textMuted">
          <div class="flex items-center gap-1" role="group" aria-label="Filter by code age">
            {#each timeline.bands as share (share.band.id)}
              <button
                type="button"
                aria-pressed={isSelected({ kind: "band", id: share.band.id })}
                aria-disabled={share.lines === 0}
                aria-label="{share.band.label}: {formatShare(share.percent)} of the file, {plural(share.lines, 'line')}"
                title="{formatShare(share.percent)} of the file is {share.band.label}{share.lines > 0 ? ' — click to show only those lines' : ''}"
                onclick={() => selectBand(share)}
                class="gp-chip cursor-pointer tabular-nums
                       {isSelected({ kind: 'band', id: share.band.id })
                         ? ''
                         : share.lines > 0
                           ? 'hover:bg-surfaceHover'
                           : 'opacity-45'}"
                data-tone={isSelected({ kind: "band", id: share.band.id }) ? "accent" : undefined}
              >
                <span class="w-2.5 h-2.5 rounded-full shrink-0" style:background-color={bandColor(share.band, "fill")}></span>
                <span>{share.band.label}</span>
                <span class="text-textMuted">{formatShare(share.percent)}</span>
              </button>
            {/each}
          </div>
          {#if timeline.extras.length > 0}
            <div class="flex items-center gap-1.5">
              {#each timeline.extras as extra (extra.key)}
                <button
                  type="button"
                  aria-pressed={isSelected({ kind: "bucket", key: extra.key })}
                  title={extra.explanation}
                  onclick={() => toggle({ kind: "bucket", key: extra.key })}
                  class="gp-chip cursor-pointer tabular-nums
                         {isSelected({ kind: 'bucket', key: extra.key }) ? '' : 'hover:bg-surfaceHover'}"
                  data-tone={isSelected({ kind: "bucket", key: extra.key }) ? "accent" : undefined}
                >
                  {extra.label} {formatShare(extra.percent)}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      </div>

      {#if activeLabel !== null}
        <div class="flex items-center gap-2 text-meta text-textMuted">
          <span class="tabular-nums">
            Showing {plural(visibleLines.length, "line")} of {timeline.totalLines} — {activeLabel}
          </span>
          <button
            type="button"
            onclick={() => { selection = null; listScroll = 0; }}
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
          >
            <X size={11} /> Clear
          </button>
        </div>
      {/if}
    </div>
  {/if}

  <!-- Body -->
  <div class="flex-1 min-h-0 flex">
    <!-- Blame Lines -->
    <div class="flex-1 min-w-0 flex flex-col">
      {#if isLoading && blameLines.length === 0}
        <div class="h-full p-3 overflow-hidden">
          <!-- No hold: this branch names the file being loaded, and a held
               outro would keep the previous file's name on screen after a
               selection change or clear. -->
          <Skeleton variant="code-lines" count={16} />
          <span class="sr-only">Loading blame for {filePath}…</span>
        </div>
      {:else if errorMsg}
        <div class="h-full flex flex-col items-center justify-center gap-3 text-danger font-sans text-xs p-4 text-center">
          <span class="max-w-md"><span class="font-medium">{describeFailure({ verb: "load", object: "blame" }, errorMsg).headline}</span> {errorMsg}</span>
          <button type="button" onclick={retryBlame} class="gp-btn" data-size="sm">
            Try again
          </button>
        </div>
      {:else if blameLines.length > 0}
      <div class="flex-1 min-h-0 flex">
        <!-- contentWidth: blame rows are source, and a long line used to be
             clipped at the pane edge with no way to reach the rest of it. One
             shared horizontal scrollbar, with every row's age tint running the
             full width of it.

             No vertical padding: the rail beside it measures its own height and
             calls it the list's viewport, and padding inside the scroller would
             make the two disagree by exactly that much. -->
        <VirtualList
          items={visibleLines}
          contentWidth
          bind:scrollTop={listScroll}
          rowHeight={ROW}
          overscan={15}
          focusable
          ariaLabel={filePath ? `Blame annotations for ${filePath}` : "Blame annotations"}
          class="flex-1 min-w-0 h-full px-1.5"
        >
          {#snippet row(line, index)}
            {#if line}
              {@const uncommitted = isUncommittedLine(line)}
              <!-- Consecutive lines from one commit are one block: the hash and
                   author are stated once at its head and the rest of the block
                   stays quiet, which is what lets the eye see the block at all.
                   The hash stays reachable on every line — hover or focus — so
                   grouping never costs a reader the way back to the commit. -->
              {@const grouped = index > 0 && visibleLines[index - 1]?.commit_id === line.commit_id}
              {@const inHoveredCommit = !uncommitted && hoverCommit === line.commit_id}
              {@const isTargetLine = highlightedLineNo === line.line_no}
              {@const isRangeSelected = selectedRange !== null && line.line_no >= selectedRange.start && line.line_no <= selectedRange.end}
              {@const rowMatches = blameMatchesByRow.get(index) ?? []}
              {@const contentSpans = rowMatches.length > 0
                ? sliceTokensWithMatches(line.content, [{ text: line.content }], rowMatches, (text) => ({ text }))
                : null}
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <!-- Justified: the pointer handlers activate nothing. They tint
                   the rest of the hovered commit's lines, which a reader who
                   is not pointing at a row cannot be missing. Every action in
                   the row is on a real button, and the same grouping is
                   already stated without a pointer — a continuation line
                   leaves its hash and author cells empty.

                   The mark is a bar down the left edge rather than a ring per
                   row: a commit is one block, and fifteen boxes do not read as
                   one. A background class would be dead here anyway — the age
                   tint is inline and would win. -->
              <div
                data-blame-line={line.line_no}
                data-blame-grouped={grouped ? "true" : undefined}
                data-blame-block={inHoveredCommit ? "true" : undefined}
                data-blame-target-line={isTargetLine ? "true" : undefined}
                data-blame-range-selected={isRangeSelected ? "true" : undefined}
                data-blame-ignored={line.ignored ? "true" : undefined}
                data-blame-origin={line.origin_path ?? undefined}
                class="flex items-center w-full rounded-r-md pl-0.5 pr-1"
                style:height={`${ROW}px`}
                style:box-shadow={isRangeSelected ? "inset 2px 0 0 rgb(var(--c-info))" : isTargetLine ? "inset 2px 0 0 rgb(var(--c-accent))" : inHoveredCommit ? "inset 2px 0 0 rgb(var(--c-accent) / 0.7)" : undefined}
                style:background-color={isRangeSelected ? "rgb(var(--c-info) / 0.14)" : isTargetLine ? "rgb(var(--c-accent) / 0.14)" : blameRowTint(line, timeline.nowMs)}
                onmouseenter={() => (hoverCommit = line.commit_id)}
                onmouseleave={() => (hoverCommit = null)}
              >
                {#if uncommitted}
                  <span
                    class="w-16 px-2 text-micro font-mono text-faint italic text-left shrink-0 truncate"
                    title="Not committed yet"
                  >{grouped ? "" : "uncommitted"}</span>
                {:else}
                  <button
                    type="button"
                    class="w-16 px-2 text-micro text-accent font-mono select-none cursor-pointer hover:underline text-left shrink-0 transition-opacity
                           {grouped ? 'opacity-0 hover:opacity-100 focus-visible:opacity-100' : ''}"
                    title="{shortHash(line.commit_id)} — {line.author_name}, {$timestampFormat.title(line.timestamp)}{line.origin_path ? ` (from ${line.origin_path})` : ''}{line.ignored ? ' · ignored revision bypassed' : ''}"
                    onclick={() => {
                      repoStore.inspectCommitInHistory(line.commit_id);
                    }}
                  >{shortHash(line.commit_id)}{line.ignored ? "*" : ""}</button>
                {/if}
                {#if line.previous_commit && !grouped}
                  <button
                    type="button"
                    data-blame-parent
                    class="w-4 shrink-0 flex items-center justify-center text-faint hover:text-accent focus-visible:text-accent"
                    title="Blame the parent of {shortHash(line.commit_id)} ({shortHash(line.previous_commit)}{line.previous_path && line.previous_path !== (atRevision?.path ?? filePath) ? `, ${line.previous_path}` : ''})"
                    aria-label="Blame the parent of commit {shortHash(line.commit_id)}"
                    onclick={() => stepToParent(line)}
                  ><CornerLeftUp size={11} /></button>
                {:else}
                  <span class="w-4 shrink-0"></span>
                {/if}
                <span class="w-24 px-2 text-micro text-textMuted truncate font-sans shrink-0">
                  {grouped ? "" : line.author_name}
                  {#if !grouped && line.origin_path}
                    <span class="text-info font-mono ml-1" title="Origin: {line.origin_path}">←</span>
                  {/if}
                </span>
                <span
                  class="w-[74px] px-1.5 text-micro text-textMuted truncate font-sans shrink-0 tabular-nums"
                  title={$timestampFormat.title(line.timestamp) || undefined}
                >{grouped ? "" : $timestampFormat.text(line.timestamp)}</span>
                {#if uncommitted}
                  <span class="w-8 px-2 text-right text-micro text-textMuted select-none shrink-0">{line.line_no}</span>
                {:else}
                  <button
                    type="button"
                    data-blame-line-select={line.line_no}
                    class="w-8 px-2 text-right text-micro select-none shrink-0 cursor-pointer hover:text-accent {isRangeSelected ? 'text-info font-semibold' : 'text-textMuted'}"
                    title="Click to select line {line.line_no} (Shift+click to extend range for Line History)"
                    onclick={(e) => selectBlameLine(line.line_no, e.shiftKey)}
                  >{line.line_no}</button>
                {/if}
                <span class={hitBadgeClass(coverageHits.get(line.line_no))}>{coverageHits.get(line.line_no) ?? "·"}</span>
                <span class="gp-diff-text px-3 whitespace-pre text-textPrimary {coverageHitClass(coverageHits.get(line.line_no))}">{#if contentSpans}{#each contentSpans as span}<span class={span.match === 'active' ? 'rounded-sm bg-warn text-onWarn' : span.match === 'match' ? 'rounded-sm bg-warn/30' : ''}>{span.text}</span>{/each}{:else}{line.content}{/if}</span>
              </div>
            {/if}
          {/snippet}
        </VirtualList>

        <!--
          The age rail: the whole file's age, as one heat strip.

          The timeline says how much of this file is recent; only the rail says
          WHERE. A virtual list has a screenful rendered at any moment, so no
          amount of looking at the gutter could answer that — you had to
          scroll, and lose your place. Every line of the list being drawn is
          projected here, freshest tone winning each bucket and the intensity
          saying how much of the bucket that tone really is.
        -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <!-- Justified: pointer-only by design and marked presentation so
             assistive tech skips it, exactly as the diff map is. It activates
             nothing a keyboard cannot already do — the list scrolls, and every
             region it points at is reachable from the timeline's own buttons,
             which are focusable and say what they hold. -->
        <div
          data-blame-rail
          bind:clientHeight={railHeight}
          class="group/rail relative h-full w-3 shrink-0 cursor-pointer select-none overflow-hidden
                 bg-surface/90 hover:w-4"
          title="Code age map — click or drag to navigate"
          role="presentation"
          onpointerdown={(e) => {
            (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
            onRailPointer(e);
          }}
          onpointermove={(e) => {
            if (e.buttons === 1) onRailPointer(e);
          }}
        >
          {#if scrollBand}
            <div
              data-blame-rail-band
              class="pointer-events-none absolute inset-x-0 rounded-sm bg-accent/10 ring-1 ring-inset ring-accent/40"
              style:top={`${scrollBand.topPct}%`}
              style:height={`${scrollBand.heightPct}%`}
            ></div>
          {/if}
          <!-- Square marks, unlike the diff map's sparse rounded ticks: these
               tile the whole rail, and rounding every 6px mark notches a run
               of forty same-age lines into a dotted line. -->
          {#each ageTicks as tick (tick.key)}
            <div
              data-blame-tick={tick.tone}
              class="pointer-events-none absolute left-0.5 right-0.5"
              style:top={`${tick.topPct}%`}
              style:height={`${tick.heightPct}%`}
              style:background-color={toneColor(tick.tone, tick.weight)}
            ></div>
          {/each}
        </div>
      </div>
      {:else}
        <EmptyState
          icon={Search}
          title={filePath ? "Empty file" : "No blame loaded"}
          hint={filePath
            ? "This file has no lines to annotate."
            : "Open a file in Explorer to see line authorship and code age."}
        />
      {/if}
    </div>

    {#if lineHistoryOpen && selectedRange}
      <aside
        data-blame-line-history-drawer
        aria-label="Line history for lines {selectedRange.start} to {selectedRange.end}"
        class="w-96 max-w-[45%] shrink-0 bg-surface flex flex-col min-h-0 font-sans"
      >
        <div class="px-3 py-2 flex items-center justify-between gap-2 shrink-0">
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary truncate">
              Line History · L{selectedRange.start}{selectedRange.end !== selectedRange.start ? `–${selectedRange.end}` : ""}
            </div>
            <div class="text-micro font-mono text-textMuted truncate">{atRevision?.path ?? filePath}</div>
          </div>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            aria-label="Close line history"
            onclick={closeLineHistory}
          >
            <X size={12} />
          </button>
        </div>

        <div class="flex-1 min-h-0 overflow-auto p-2 flex flex-col gap-2">
          {#if lineHistoryLoading}
            <p class="text-meta text-textMuted px-1" role="status">Loading line history…</p>
          {:else if lineHistoryError}
            <div class="p-2 text-meta text-danger" role="alert">{lineHistoryError}</div>
          {:else if lineHistoryReport}
            {#if lineHistoryReport.truncated && lineHistoryReport.truncated_reason}
              <div class="px-2 py-1 rounded bg-warn/10 text-warn text-micro" role="status">
                Partial history: {lineHistoryReport.truncated_reason}
              </div>
            {/if}
            {#if lineHistoryReport.entries.length === 0}
              <p class="text-meta text-textMuted px-1">No commits found for this line range.</p>
            {:else}
              {#each lineHistoryReport.entries as entry (entry.id)}
                <article class="rounded border border-edge bg-background/60 overflow-hidden" data-line-history-entry={entry.id}>
                  <div class="px-2.5 py-1.5 bg-surface/60 flex items-center justify-between gap-2">
                    <button
                      type="button"
                      class="font-mono text-micro text-accent hover:underline font-semibold shrink-0"
                      title="Open commit diff for {lineHistoryPath ?? filePath}"
                      onclick={() => void repoStore.selectCommitFileDiff(entry.id, lineHistoryPath ?? filePath)}
                    >
                      {entry.short_id || shortHash(entry.id)}
                    </button>
                    <span class="text-micro text-textMuted truncate">{entry.author_name}</span>
                    <span class="text-micro text-faint tabular-nums shrink-0">{$timestampFormat.text(entry.timestamp)}</span>
                  </div>
                  <div class="px-2.5 py-1 text-meta text-textPrimary truncate" title={entry.summary}>
                    {entry.summary || "(no message)"}
                  </div>
                  {#if entry.patch}
                    <pre class="px-2 py-1.5 text-micro font-mono overflow-x-auto bg-background/90 leading-relaxed select-text">{#each entry.patch.split("\n") as patchLine}<div class={patchLine.startsWith("+") && !patchLine.startsWith("+++") ? "text-success" : patchLine.startsWith("-") && !patchLine.startsWith("---") ? "text-danger" : patchLine.startsWith("@@") ? "text-accent" : "text-textMuted"}>{patchLine}</div>{/each}</pre>
                  {/if}
                </article>
              {/each}
            {/if}
          {/if}
        </div>
      </aside>
    {/if}
  </div>
</div>
