// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { invoke, ipcErrorKind } from "../ipc/invoke";
import { formatError, formatErrorRaw } from "../ui/formatError";
import { diagnostics, type DiagnosticsStore } from "../diagnostics/diagnostics";
import type { VisualCommitRow, LaneConnection } from "../canvas/GraphRenderer";
import {
  DEFAULT_MAX_COMMITS,
  GRAPH_CACHE_LIMIT,
  nextLoadLimit,
} from "./graphLimits";
import { normalizeGraphQuery } from "../graph/graphFetchScheduler";
import {
  decodeBinaryCommitGraphSlice,
  decodeCommitGraphBinary,
  getBinaryRowsSignature,
  isBinaryCommitGraph,
} from "../graph/binaryGraph";
import {
  isGraphRefCap,
  isLinearRunCollapseMode,
  isRefScope,
  linearRunCollapseToArg,
  refCapToArg,
  type GraphRefCap,
  type LinearRunCollapseMode,
  type RefScope,
} from "../graph/refScope";
import {
  DEFAULT_GRAPH_LANE_LAYOUT,
  DEFAULT_GRAPH_ORDER,
  graphOrderToArg,
  isGraphLaneLayout,
  isGraphOrder,
  laneLayoutToArg,
  type LaneLayout,
  type GraphOrder,
} from "../graph/graphOrder";
import { interfaceStore } from "./interfaceStore";
import type { CommitSignatureCheck } from "../pulse/types";
import type { CommitGraphState } from "../storage/types";
import { COMPACT_BUDGETS } from "../resourceBudgets";

export type InvokeFn = <T>(
  cmd: string,
  args?: Record<string, unknown>,
  /** Only `signal` is honoured: aborting it is this caller leaving (see `ipc/invoke.ts`). */
  options?: { signal?: AbortSignal },
) => Promise<T>;

export interface CommitFileChange {
  path: string;
  status_code: string;
  additions: number;
  deletions: number;
}

export interface CommitDetails {
  id: string;
  parent_ids: string[];
  author_name: string;
  author_email: string;
  author_date: string;
  committer_name: string;
  committer_email: string;
  committer_date: string;
  summary: string;
  body: string;
  co_authors: string[];
  changed_files: CommitFileChange[];
  total_additions: number;
  total_deletions: number;
  /**
   * Present only when the backend capped the changed-file list for a massive
   * commit; absent otherwise, so every consumer must default gracefully.
   */
  files_total_count?: number;
  files_list_truncated?: boolean;
  /**
   * Present when git's own output was cut at the backend's byte budget (a
   * clause such as "git output exceeded 4 MB"). Everything derived from the
   * file records is then a lower bound: the list, the count and the +/-
   * totals. Absent when git was read to the end.
   */
  numstat_truncation_reason?: string;
}

/**
 * The details as the panes hold them: the wire payload plus the verdict of the
 * one-commit signature check, which the store attaches after the details land
 * (the verifier can take seconds, so it never gates them). `signature_check` is
 * absent while it runs and `null` when it could not be run. The details
 * themselves carry no signature verdict, which is why this is not part of the
 * wire `CommitDetails` above.
 */
export type SelectedCommitDetails = CommitDetails & {
  signature_check?: CommitSignatureCheck | null;
};

/** A file left out of a truncated commit diff, stats only. */
export interface SkippedFileStat {
  path: string;
  additions: number;
  deletions: number;
}

/** Wire shape of `cmd_get_commit_diff` (snake_case over IPC). */
export interface GraphDiffPayload {
  content: string;
  truncated: boolean;
  included_files: number;
  skipped_files: SkippedFileStat[];
  total_files: number;
  total_additions: number;
  total_deletions: number;
}

function coerceCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? value
    : 0;
}

function coerceSkippedFiles(value: unknown): SkippedFileStat[] {
  if (!Array.isArray(value)) return [];
  const files: SkippedFileStat[] = [];
  for (const entry of value) {
    if (entry === null || typeof entry !== "object" || Array.isArray(entry)) continue;
    const record = entry as Record<string, unknown>;
    if (typeof record.path !== "string") continue;
    files.push({
      path: record.path,
      additions: coerceCount(record.additions),
      deletions: coerceCount(record.deletions),
    });
  }
  return files;
}

function emptyDiffPayload(): GraphDiffPayload {
  return {
    content: "",
    truncated: false,
    included_files: 0,
    skipped_files: [],
    total_files: 0,
    total_additions: 0,
    total_deletions: 0,
  };
}

/**
 * Defensively turns whatever crossed `invoke()` into a `GraphDiffPayload`. The
 * backend is transitioning from a bare diff string to this object, and other
 * stores still hold `string | null`-typed diff state, so every wrong shape
 * degrades to a safe default instead of throwing downstream: a legacy string
 * becomes an untruncated payload; null, arrays and other junk become empty.
 */
export function normalizeDiffPayload(raw: unknown): GraphDiffPayload {
  if (typeof raw === "string") {
    return { ...emptyDiffPayload(), content: raw };
  }
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
    return emptyDiffPayload();
  }
  const record = raw as Record<string, unknown>;
  return {
    content: typeof record.content === "string" ? record.content : "",
    truncated: record.truncated === true,
    included_files: coerceCount(record.included_files),
    skipped_files: coerceSkippedFiles(record.skipped_files),
    total_files: coerceCount(record.total_files),
    total_additions: coerceCount(record.total_additions),
    total_deletions: coerceCount(record.total_deletions),
  };
}

/** A branch, remote branch, tag or detached HEAD pointing at a row. */
/**
 * Mirrors Rust's `RefKind` enum, which carries
 * `#[serde(rename_all = "lowercase")]`. Named rather than inlined so the
 * enum-variant contract can compare the two sides: a renamed variant would
 * otherwise leave TypeScript compiling while the comparison stopped matching.
 */
export type RefKind = "local" | "remote" | "tag" | "head" | "other";

/**
 * Re-exported, not redeclared. A second copy of the union here would be a
 * third place the scope is written down, and the whole point of
 * `graph/refScope.ts` is that there is one.
 */
export type { RefScope } from "../graph/refScope";

export interface RefDecoration {
  name: string;
  kind: RefKind;
  commit_id: string;
  is_head: boolean;
  /** Owning remote of a remote-tracking ref (longest configured name). */
  remote?: string;
}

/**
 * An edge whose child sits above a viewport slice (`child_row < start_row`)
 * and whose target lands inside or crosses past the slice (`target_row >= start_row`).
 */
export interface CrossingEdge {
  child_row: number;
  target_row: number;
  from_lane: number;
  to_lane: number;
  color_index: number;
  is_merge: boolean;
}

/** Wire payload returned by `cmd_get_commit_graph_slice`. */
export interface CommitGraphSlice {
  handle: string;
  start_row: number;
  total_rows: number;
  max_lane: number;
  rows: VisualCommitRow[];
  boundary_active_lanes: number[];
  boundary_active_lane_colors: number[];
  crossing_edges: CrossingEdge[];
}

export interface CommitGraphPayload {
  rows: VisualCommitRow[];
  head_id: string | null;
  /**
   * Refs resolved by the backend in one pass over `for-each-ref`, rather than
   * derived in the UI from the branch list: an annotated tag has to be peeled
   * to the commit it points at before it can decorate a row, and a detached
   * HEAD belongs to no branch at all, so neither survives a derivation from
   * branch tips.
   */
  refs: RefDecoration[];
  /** True when older commits exist beyond this page. */
  has_more: boolean;
  /**
   * Degradations the backend hit while assembling this page (HEAD resolution
   * or ref decoration listing failing without failing the load). Optional:
   * payloads from before the field existed omit it.
   */
  warnings?: string[];
  /**
   * What this graph deliberately does not draw: history outside the walked
   * ref scope, a capped label set. NOT failures — nothing went wrong, so
   * these belong on screen rather than in the diagnostics ring. Optional:
   * payloads from before the field existed omit it.
   */
  notices?: string[];
  /**
   * The commit at the top of the pinned mainline — the straight column-0
   * rail the solver keeps for the default branch. Absent on payloads from
   * before the field existed; null only when the graph has no rows.
   */
  mainline_id?: string | null;
  /**
   * The branch the mainline was anchored on (`main`, `origin/main`, the
   * HEAD branch), or null when the newest commit's chain was pinned because
   * no ref resolved.
   */
  mainline_name?: string | null;
  /**
   * Names the repository state this page was drawn from; handed back as
   * `knownToken` on the next reload of the same view. Null or absent when the
   * backend could not vouch for the state (a revision view, a degraded facet,
   * refs written too recently to tell apart).
   */
  graph_token?: string | null;
  /**
   * True when `knownToken` still names the state: the page already held is
   * current, and `rows` and `refs` are empty rather than resent. `head_id`,
   * `warnings` and `notices` are current as on any answer.
   */
  unchanged?: boolean;
  /**
   * True when the walk behind this answer returned the window the client's
   * token was issued for, though a ref moved: keep the rows held, take
   * `refs` (current, complete), `head_id`, `notices` and `graph_token`.
   * `rows` is empty. The window is recognised as identical, never patched.
   */
  window_unchanged?: boolean;
  /** Backend solved-graph session handle when viewport windowing is active. */
  handle?: string;
  /** Total solved rows in the cached backend session when viewport windowing is active. */
  total_rows?: number;
  /** Highest occupied lane across the full solved graph, for stable gutter sizing. */
  max_lane?: number;
  /** True when this page is a fast provisional date-ordered first window awaiting Phase 2 `--topo-order` refinement. */
  provisional?: boolean;
  /** Detected on-disk commit-graph state when provisional ordering was evaluated. */
  commit_graph_state?: CommitGraphState;
}

/**
 * Where the selected commit's details are. `idle`: nothing requested yet (or
 * no selection); `loading`: the read is in flight; `ready`: `selectedCommitDetails`
 * holds them; `error`: the read failed and `selectedCommitDetailsError` says
 * why. Without it a failed read was indistinguishable from a commit with no
 * changed files.
 */
export type CommitDetailsStatus = "idle" | "loading" | "ready" | "error";

/** What the last failed load asked for, so Retry repeats that request. */
export interface GraphErrorRequest {
  /** The page size the failed request asked for. */
  limit: number;
  /** True when it was for a new query, branch or scope, not a reload of the shown view. */
  refining: boolean;
}

export type CoarsenMode = "auto" | "on" | "off";

export interface GraphState {
  rows: VisualCommitRow[];
  commits: VisualCommitRow[];
  refs: RefDecoration[];
  headId: string | null;
  selectedCommit: VisualCommitRow | null;
  selectedCommitDetails: SelectedCommitDetails | null;
  selectedCommitDetailsStatus: CommitDetailsStatus;
  selectedCommitDetailsError: string | null;
  isLoading: boolean;
  maxCommits: number;
  visiblePath: string | null;
  /** Why the last load failed, when it did. Never silently emptied. */
  error: string | null;
  /** The request behind `error`; null whenever `error` is. */
  errorRequest: GraphErrorRequest | null;
  /** True when older history exists past the current page. */
  hasMore: boolean;
  /** Backend reads that failed this load (HEAD, ref decorations). */
  warnings: string[];
  /**
   * Completeness disclosures for an otherwise-healthy load — what the graph
   * is not drawing, and how to change that. Rendered beside the graph; see
   * `HistoryView`. Never sent to diagnostics: a true statement about the
   * repository is not a fault, and filing it as one is how a bounded crash
   * log fills with correct sentences and buries the real failure in it.
   */
  notices: string[];
  /** Top of the straight mainline column; null when there are no rows. */
  mainlineId: string | null;
  /** Ref the mainline is anchored on, for labelling; null when unnamed. */
  mainlineName: string | null;
  /** Backend session handle when server-side viewport windowing is active. */
  graphHandle: string | null;
  /** Total solved rows in the backend window (equals `rows.length` when not windowed). */
  totalRows: number;
  /** Highest occupied lane across the full solved graph. */
  maxLane: number;
  /** Start index of the active contiguous slice in `rows` (0 for full payloads). */
  sliceStart: number;
  /** Crossing edges entering the active slice from rows above `sliceStart`. */
  crossingEdges: CrossingEdge[];
  /** Bounded sparse client-side row cache indexed by absolute row index. */
  rowWindow: ReadonlyMap<number, VisualCommitRow>;
  /** Active coarsening mode for this repository (`auto` | `on` | `off`). */
  coarsenMode: CoarsenMode;
  /** Span IDs explicitly expanded by the user in this repository view. */
  expandedSpanIds: string[];
  /** True while showing provisional date-ordered Phase 1 rows before Phase 2 `--topo-order` lands. */
  provisional: boolean;
  /** True while a cancellable Phase 2 `--topo-order` refinement fetch is in flight. */
  refiningTopo: boolean;
  /** Detected commit-graph state from the most recent initial load (for opt-in write notice). */
  commitGraphState: CommitGraphState | null;
  /** Monotonic counter incremented when Phase 2 refined rows replace provisional Phase 1 rows. */
  topoRefinedSeq: number;
}

/** Initial viewport slice rows requested from `cmd_get_commit_graph`. */
export const INITIAL_VIEWPORT_ROWS = 250;
/** Rows asked for in one slice: several screens, so most scroll steps need no request. */
const SLICE_ROWS = 600;
/** A new slice is fetched once fewer than this many held rows remain past the visible ones. */
const SLICE_MARGIN_ROWS = 64;
/**
 * Rows kept on the side the reader is scrolling away from; the rest of the
 * slice lies ahead. Wider than {@link SLICE_MARGIN_ROWS}, so that turning
 * round does not immediately run out of rows and fetch again.
 */
const SLICE_BEHIND_ROWS = 160;
/** Maximum rows retained in the client-side sparse window per repository. */
const SPARSE_WINDOW_MAX_ROWS = 1_200;

/** Whether rows `[start, end)` hold the visible ones and `margin` more on each side, up to the ends of the graph. */
function rangeCovers(
  held: { start: number; end: number },
  visible: { start: number; end: number },
  margin: number,
  totalRows: number,
): boolean {
  return (
    Math.max(0, visible.start - margin) >= held.start &&
    Math.min(totalRows, visible.end + margin) <= held.end
  );
}

/** The slice to ask for: {@link SLICE_ROWS} rows, most of them ahead of the visible ones. */
function planSlice(
  visible: { start: number; end: number },
  upwards: boolean,
  totalRows: number,
): { start: number; end: number } {
  const size = Math.max(SLICE_ROWS, visible.end - visible.start + 2 * SLICE_BEHIND_ROWS);
  const wanted = upwards ? visible.end + SLICE_BEHIND_ROWS - size : visible.start - SLICE_BEHIND_ROWS;
  const start = Math.max(0, Math.min(wanted, totalRows - size));
  return { start, end: Math.min(totalRows, start + size) };
}

/** A viewport slice request that has not settled. */
interface SliceFlight {
  controller: AbortController;
  /** Session asked; a reload can replace it while the request is out. */
  handle: string;
  start: number;
  end: number;
  /** The rows last asked for, which later requests move without a new call. */
  visible: { start: number; end: number };
}

function isSessionEvictedError(err: unknown): boolean {
  return ipcErrorKind(err) === "graph_session_evicted";
}

function maxLaneOfRows(rows: readonly VisualCommitRow[]): number {
  let max = 0;
  for (const row of rows) {
    if (Number.isFinite(row.lane) && row.lane > max) max = row.lane;
    if (Array.isArray(row.active_lanes)) {
      for (const l of row.active_lanes) {
        if (Number.isFinite(l) && l > max) max = l;
      }
    }
  }
  return max;
}

function buildRowWindow(startRow: number, rows: readonly VisualCommitRow[]): Map<number, VisualCommitRow> {
  const map = new Map<number, VisualCommitRow>();
  for (let i = 0; i < rows.length; i++) {
    map.set(startRow + i, rows[i]);
  }
  return map;
}

function pruneRowWindow(window: Map<number, VisualCommitRow>, anchorRow: number): void {
  if (window.size <= SPARSE_WINDOW_MAX_ROWS) return;
  const excess = window.size - SPARSE_WINDOW_MAX_ROWS;
  const ranked = Array.from(window.keys()).sort(
    (a, b) => Math.abs(b - anchorRow) - Math.abs(a - anchorRow),
  );
  for (let i = 0; i < excess; i++) {
    window.delete(ranked[i]);
  }
}

/**
 * What is kept of a repository whose rows were shed: the view it was showing
 * (so a reload asks for the same page, query, branch and scope) and which
 * commit was selected. No rows: the next load repopulates them through the
 * ordinary stale-while-revalidate path, with the loading state because there is
 * nothing to show meanwhile.
 */
interface ShedView {
  query: string;
  revision: string | null;
  refScope: RefScope;
  maxCommits: number;
  selectedCommitId: string | null;
}

interface CachedGraph {
  rows: VisualCommitRow[];
  commits: VisualCommitRow[];
  refs: RefDecoration[];
  headId: string | null;
  selectedCommit: VisualCommitRow | null;
  selectedCommitParentIndex: number | null;
  selectedCommitDetails: SelectedCommitDetails | null;
  selectedCommitDetailsStatus: CommitDetailsStatus;
  selectedCommitDetailsError: string | null;
  query: string;
  revision: string | null;
  /**
   * The ref scope this page was walked under. Part of the cache key: the
   * same repository at the same query answers with a different set of rows
   * under `all`, so a scope change must invalidate rather than reuse.
   */
  refScope: RefScope;
  refCap: GraphRefCap;
  collapseLinearRuns: LinearRunCollapseMode;
  graphOrder: GraphOrder;
  laneLayout: LaneLayout;
  expandedRunsKey: string;
  pinnedRefsKey: string;
  maxCommits: number;
  coarsenMode: CoarsenMode;
  expandedSpanIds: string[];
  hasMore: boolean;
  warnings: string[];
  notices: string[];
  mainlineId: string | null;
  mainlineName: string | null;
  /**
   * {@link graphPayloadSignature} of the payload this entry was built from.
   * Stored, not re-derived: a reload compares against it, and re-deriving it
   * walked every cached row (up to the commit cap, 14 fields each) on every
   * watcher refresh, on top of the walk over the new payload.
   */
  signature: string;
  /** The rows part of {@link signature}, kept so a refs-only answer can rebuild the whole without walking the rows. */
  rowsSignature: string;
  /**
   * The backend's `graph_token` for this page, sent back as `knownToken` so
   * an unchanged repository costs no rows on the wire and no decode. Only a
   * reload of the exact same view (query, scope, window) may send it.
   */
  graphToken: string | null;
  graphHandle: string | null;
  totalRows: number;
  maxLane: number;
  sliceStart: number;
  crossingEdges: CrossingEdge[];
  rowWindow: Map<number, VisualCommitRow>;
  provisional: boolean;
  refiningTopo: boolean;
  commitGraphState: CommitGraphState | null;
}
/**
 * Stand-in row for a selected commit the graph walk does not draw. It has no
 * lane, parents, author or time: the details read fills those in, and nothing
 * here may pretend to know them (a reflog's time is when the ref moved, not
 * when the commit was made).
 */
function offGraphRow(id: string, summary: string): VisualCommitRow {
  return {
    id,
    parent_ids: [],
    summary,
    author_name: "",
    author_email: "",
    timestamp: 0,
    lane: 0,
    color_index: 0,
    active_lanes: [],
    active_lane_colors: [],
    connections: [],
    is_merge: false,
    is_root: false,
  };
}

function emptyVisible(
  path: string | null,
  maxCommits: number,
  loading: boolean
): GraphState {
  return {
    rows: [],
    commits: [],
    refs: [],
    headId: null,
    selectedCommit: null,
    selectedCommitDetails: null,
    selectedCommitDetailsStatus: "idle",
    selectedCommitDetailsError: null,
    isLoading: loading,
    maxCommits,
    visiblePath: path,
    error: null,
    errorRequest: null,
    hasMore: false,
    warnings: [],
    notices: [],
    mainlineId: null,
    mainlineName: null,
    graphHandle: null,
    totalRows: 0,
    maxLane: 0,
    sliceStart: 0,
    crossingEdges: [],
    rowWindow: new Map<number, VisualCommitRow>(),
    coarsenMode: "auto",
    expandedSpanIds: [],
    provisional: false,
    refiningTopo: false,
    commitGraphState: null,
    topoRefinedSeq: 0,
  };
}

/** Structural fingerprint of one rendered lane connection. */
function laneConnectionSignature(c: LaneConnection): string {
  return `${c.from_lane}>${c.to_lane}@${c.to_row_offset}${c.is_merge ? "M" : ""}${c.is_dangling ? "d" : ""}:${c.color_index}`;
}

/** Structural fingerprint of one rendered row; field order is fixed, so two
 * structurally equal rows always serialize identically regardless of the key
 * order the producing backend or spread happened to use. Fields beyond
 * id/summary/parent_ids may be absent on legacy/partial payloads — they are
 * normalized so absence and emptiness hash the same instead of throwing. */
function rowSignature(row: SignatureRow): string {
  return [
    row.id,
    (row.parent_ids ?? []).join(","),
    row.summary ?? "",
    row.author_name ?? "",
    row.author_email ?? "",
    String(row.timestamp ?? 0),
    String(row.lane ?? -1),
    String(row.color_index ?? -1),
    (row.active_lanes ?? []).join(","),
    (row.active_lane_colors ?? []).join(","),
    (row.connections ?? []).map(laneConnectionSignature).join(";"),
    row.is_merge ? "1" : "0",
    row.is_root ? "1" : "0",
    row.is_mainline ? "1" : "0",
    row.collapsed_run ? `${row.collapsed_run.start_id}:${row.collapsed_run.count}` : "",
    row.supernode
      ? `${row.supernode.span_id}#${row.supernode.commit_count}#${row.supernode.kind}`
      : "",
  ].join("|");
}

/**
 * What the signature actually reads from a row. Deliberately looser than
 * {@link VisualCommitRow}: partially-populated payloads (older backend
 * responses, tests) may omit render-only fields, and the serializer normalizes
 * absence instead of throwing. Every full VisualCommitRow is still assignable.
 */
type SignatureRow = Partial<Omit<VisualCommitRow, "id">> & Pick<VisualCommitRow, "id">;

/**
 * Structural equality hash over everything the graph pane renders.
 *
 * Background reloads (watcher refreshes, tab re-activations) routinely return
 * payloads that are byte-equal in content but fresh in identity; republishing
 * them would churn every subscriber and invalidate downstream caches keyed on
 * array identity. This signature lets loadGraph detect "nothing actually
 * changed" and skip the emission entirely. Deliberately string-concatenation
 * rather than a crypto hash: inputs are small, deterministic, and the codebase
 * keys caches this way throughout (themeSignatureOf, BranchList signatures).
 */
export function graphPayloadSignature(payload: {
  rows: readonly SignatureRow[];
  head_id: string | null;
  refs?: readonly RefDecoration[] | null;
  has_more?: boolean;
  notices?: readonly string[] | null;
  mainline_id?: string | null;
  mainline_name?: string | null;
}): string {
  return graphSignatureFrom(payload, graphRowsSignature(payload.rows));
}

/** The part of {@link graphPayloadSignature} that walks the rows. */
function graphRowsSignature(rows: readonly SignatureRow[]): string {
  const precomputed = getBinaryRowsSignature(rows);
  if (precomputed !== null) return precomputed;
  return rows.map(rowSignature).join(";");
}

function graphSignatureFrom(
  payload: {
    head_id: string | null;
    refs?: readonly RefDecoration[] | null;
    has_more?: boolean;
    notices?: readonly string[] | null;
    mainline_id?: string | null;
    mainline_name?: string | null;
  },
  rows: string
): string {
  const refs = (payload.refs ?? [])
    .map((r) => `${r.name}#${r.kind}@${r.commit_id}${r.is_head ? "*" : ""}`)
    .join(";");
  const mainline = `${payload.mainline_id ?? ""}#${payload.mainline_name ?? ""}`;
  // Notices are part of the signature because they are RENDERED. Warnings are
  // not: they go to the diagnostics ring, which is why they are reported
  // before this comparison rather than through it. A notice that changed
  // while the rows stayed put — a harness writing one more checkpoint commit,
  // pushing "36 not drawn" to "37" — would otherwise short-circuit here and
  // leave a stale count on screen.
  const notices = (payload.notices ?? []).join("\u0002");
  return `${payload.head_id ?? ""}\u0001${payload.has_more === true ? "more" : "end"}\u0001${refs}\u0001${mainline}\u0001${notices}\u0001${rows}`;
}

/** What a graph store has decoded from the backend; see `createGraphStore`. */
export interface GraphDecodeCounters {
  answers: number;
  /** Full pages: rows and refs swapped in. */
  full: number;
  /** Answers that named the page held and carried nothing. */
  unchanged: number;
  /** Answers that kept the rows held and carried only refs. */
  refsOnly: number;
  rowsDecoded: number;
  refsDecoded: number;
}

export function createGraphStore(
  deps: {
    invoke?: InvokeFn;
    diagnostics?: Pick<DiagnosticsStore, "warn">;
    /**
     * The ref scope every load asks for. Read here rather than threaded
     * through `loadGraph`'s six call sites: a caller that forgot the argument
     * would silently reload the graph under a different scope than the one on
     * screen — the same failure mode as the bare `loadGraph(path)` that used
     * to reset query and branch.
     */
    refScope?: () => RefScope;
    refCap?: () => GraphRefCap;
    collapseLinearRuns?: () => LinearRunCollapseMode;
    graphOrder?: () => GraphOrder;
    laneLayout?: () => LaneLayout;
    /** How many repositories keep their rows; see {@link GRAPH_CACHE_LIMIT}. */
    cacheLimit?: number;
  } = {}
) {
  const coarsenModes = new Map<string, CoarsenMode>();
  const expandedSpansByRepo = new Map<string, string[]>();
  const coarsenModeFor = (path: string): CoarsenMode => coarsenModes.get(path) ?? "auto";
  const expandedSpansFor = (path: string): string[] => expandedSpansByRepo.get(path) ?? [];
  const sameSpanList = (a: readonly string[], b: readonly string[]): boolean =>
    a.length === b.length && a.every((v, i) => v === b[i]);

  let cacheLimit = Math.max(1, Math.floor(deps.cacheLimit ?? GRAPH_CACHE_LIMIT));
  const invokeFn = deps.invoke ?? (invoke as InvokeFn);
  // Normalized at the seam: a persisted preference is user data, and the IPC
  // boundary must never receive a value the backend will refuse to
  // deserialize. An unrecognized scope degrades to the named set rather than
  // failing the whole graph load.
  const readRefScope = deps.refScope ?? (() => get(interfaceStore).graphRefScope);
  const readRefCap = deps.refCap ?? (() => get(interfaceStore).graphRefCap);
  const readCollapseLinearRuns =
    deps.collapseLinearRuns ?? (() => get(interfaceStore).graphCollapseLinearRuns);
  const readGraphOrder = deps.graphOrder ?? (() => get(interfaceStore).graphOrder);
  const readLaneLayout = deps.laneLayout ?? (() => get(interfaceStore).graphLaneLayout);
  const refScopeOf = (override?: RefScope): RefScope => {
    if (isRefScope(override)) return override;
    const stored = readRefScope();
    return isRefScope(stored) ? stored : "named";
  };
  const refCapOf = (override?: GraphRefCap): GraphRefCap => {
    if (isGraphRefCap(override)) return override;
    const stored = readRefCap();
    return isGraphRefCap(stored) ? stored : "auto";
  };
  const collapseModeOf = (override?: LinearRunCollapseMode): LinearRunCollapseMode => {
    if (isLinearRunCollapseMode(override)) return override;
    const stored = readCollapseLinearRuns();
    return isLinearRunCollapseMode(stored) ? stored : "auto";
  };
  const graphOrderOf = (override?: GraphOrder): GraphOrder => {
    if (isGraphOrder(override)) return override;
    const stored = readGraphOrder();
    return isGraphOrder(stored) ? stored : DEFAULT_GRAPH_ORDER;
  };
  const laneLayoutOf = (override?: LaneLayout): LaneLayout => {
    if (isGraphLaneLayout(override)) return override;
    const stored = readLaneLayout();
    return isGraphLaneLayout(stored) ? stored : DEFAULT_GRAPH_LANE_LAYOUT;
  };
  const expandedRunsByRepo = new Map<string, Set<string>>();
  const pinnedRefsByRepo = new Map<string, Set<string>>();
  // Injectable so tests can observe breadcrumbs; the app-wide ring is the
  // default sink, same pattern as the invoke seam above.
  const reportFailure =
    deps.diagnostics?.warn ?? ((source: string, detail: unknown) => diagnostics.warn(source, detail));
  /**
   * Repositories holding their rows, least recently used first (a Map keeps
   * insertion order; {@link touch} re-inserts). Bounded by `cacheLimit`.
   */
  const cache = new Map<string, CachedGraph>();
  /**
   * Repositories whose rows were shed to stay within `cacheLimit`. Dropped
   * with the tab (`evict`), like everything else held per path.
   */
  const shed = new Map<string, ShedView>();
  /**
   * The commit each repository's selection was pinned to by a list that is
   * not the graph (HEAD moves, Suspects). A reload keeps a pinned selection
   * even when its rows stop drawing it: the reader clicked it in a list that
   * still shows it, and swapping in the newest row would change the details
   * pane under a highlight that did not move. A graph click clears the pin.
   */
  const pinned = new Map<string, string>();
  /**
   * Ordering epochs come from store-wide monotonic counters, so a value is
   * never handed out twice. That is what makes pruning safe: evict() deletes
   * both maps' entries for the path (absent entry ⇒ every outstanding token
   * for it is dead), and a fresh load can never collide with an orphaned
   * fetch the way a per-path counter reset to 1 would.
   */
  const generations = new Map<string, number>();
  /**
   * The graph load now in flight per repository. A newer load aborts it once
   * its own read is issued, which tells the backend the older walk has no
   * caller left (unless the newer load joined it).
   */
  const loads = new Map<string, AbortController>();
  /** In-flight Phase 2 background `--topo-order` refinement per repository. */
  const refinements = new Map<string, AbortController>();
  /** Monotonic counter incremented whenever Phase 2 replaces provisional Phase 1 rows. */
  let topoRefinedSeqSource = 0;
  /** In-flight viewport slice request per repository, aborted once it no longer covers the visible rows. */
  const sliceLoads = new Map<string, SliceFlight>();
  /** Monotonic per-repo sequence for viewport slice requests. */
  const sliceSeqs = new Map<string, number>();
  /** The rows last asked for, kept while the graph they were asked of is. */
  const askedRows = new Map<string, { start: number; count: number }>();
  let sliceSeqSource = 0;
  /**
   * The warning set last written to diagnostics, per repository.
   *
   * Assembly warnings are STATE, not events: a repository with refs outside
   * the walked scope reports the same sentence on every load, and the watcher
   * reloads on every settled write. The diagnostics ring coalesces identical
   * CONSECUTIVE entries, which handles one persistent warning but not two —
   * they alternate, each displacing the other as newest, and a repository with
   * both fills the ring with the same pair forever, burying everything else.
   * The live set still rides in `state.warnings`; this only stops the log from
   * repeating what has not changed.
   */
  const warnedSignatures = new Map<string, string>();
  /**
   * What the answers to `cmd_get_commit_graph` made this store decode: a count
   * per kind of answer, and the rows and refs each carried. A refs-only or
   * unchanged answer decodes no rows, which is the point of both.
   */
  const decodeCounters: GraphDecodeCounters = {
    answers: 0,
    full: 0,
    unchanged: 0,
    refsOnly: 0,
    rowsDecoded: 0,
    refsDecoded: 0,
  };
  /** Monotonic per-repo ordering so a slow details fetch from an older
   * selection can never overwrite a newer one's pane. */
  const selections = new Map<string, number>();
  let epochSource = 0;
  let selectionSource = 0;
  let visiblePath: string | null = null;

  const { subscribe, update, set } = writable<GraphState>(
    emptyVisible(null, DEFAULT_MAX_COMMITS, false)
  );
  /**
   * Mirror of the current state for guards that must decide whether an
   * update is worth emitting — writable notifies on EVERY set, so a
   * no-op update still re-runs each subscriber effect.
   */
  let latestState: GraphState | null = null;
  subscribe((value) => {
    latestState = value;
  });

  function bump(path: string): number {
    const next = ++epochSource;
    generations.set(path, next);
    return next;
  }

  function isCurrent(path: string, token: number): boolean {
    return generations.get(path) === token;
  }

  function selectionSeq(path: string): number {
    const next = ++selectionSource;
    selections.set(path, next);
    return next;
  }

  function selectionCurrent(path: string, seq: number): boolean {
    return selections.get(path) === seq;
  }

  function limitFor(repoPath: string): number {
    return cache.get(repoPath)?.maxCommits ?? shed.get(repoPath)?.maxCommits ?? DEFAULT_MAX_COMMITS;
  }

  /**
   * A reload that confirmed what is on screen ends the load: the progress flag
   * and any error banner from an earlier failed load are retired, because the
   * rows shown have just been shown to be current. Without this a banner
   * outlived the success that answered it, since neither confirming path
   * replaces the visible state.
   */
  function settleVisible(path: string): void {
    if (visiblePath !== path || latestState === null) return;
    if (!latestState.isLoading && latestState.error === null && latestState.errorRequest === null) {
      return;
    }
    update((s) => ({ ...s, isLoading: false, error: null, errorRequest: null }));
  }

  /**
   * Asks again for the rows on screen, once a load that kept them has settled.
   * Every load drops the slice request in flight at its start. New history makes
   * the list ask for its rows; a load that changes nothing tells it nothing. Free
   * when the rows are held. Sent as the list's own request would be, since a
   * scroll may join it and count on its one retry.
   */
  function askAgain(path: string): void {
    const asked = askedRows.get(path);
    if (asked && visiblePath === path) void api.requestViewportRange(asked.start, asked.count, path);
  }

  /** Marks `path` most recently used. */
  function touch(path: string, entry: CachedGraph): void {
    cache.delete(path);
    cache.set(path, entry);
  }

  /**
   * Drops the rows of the least recently used repositories until `cacheLimit`
   * remain. The visible repository is never a victim, whatever its recency.
   * What a shed repository keeps is a {@link ShedView}; `evict` is the only
   * thing that forgets it.
   */
  function trim(): void {
    while (cache.size > cacheLimit) {
      let victim: string | null = null;
      for (const path of cache.keys()) {
        if (path !== visiblePath) {
          victim = path;
          break;
        }
      }
      if (victim === null) return;
      const entry = cache.get(victim);
      cache.delete(victim);
      if (entry) {
        shed.set(victim, {
          query: entry.query,
          revision: entry.revision,
          refScope: entry.refScope,
          maxCommits: entry.maxCommits,
          selectedCommitId: entry.selectedCommit?.id ?? null,
        });
      }
    }
  }

  async function fetchDetails(
    repoPath: string,
    token: number,
    commitId: string,
    seq?: number,
    parentIndex: number | null = null
  ) {
    const stillWanted = () =>
      isCurrent(repoPath, token) && (seq === undefined || selectionCurrent(repoPath, seq));
    // Every write goes through the same ordering guards as the result, so a
    // slower read for an older selection can never flip the pane to "loading"
    // or "error" for the commit now on screen.
    const record = (patch: {
      selectedCommitDetails?: SelectedCommitDetails | null;
      selectedCommitDetailsStatus: CommitDetailsStatus;
      selectedCommitDetailsError: string | null;
    }) => {
      const cachedNow = cache.get(repoPath);
      if (cachedNow && cachedNow.selectedCommit?.id === commitId) {
        Object.assign(cachedNow, patch);
      }
      if (visiblePath === repoPath) {
        update((s) => (s.selectedCommit?.id === commitId ? { ...s, ...patch } : s));
      }
    };
    if (stillWanted()) {
      record({ selectedCommitDetailsStatus: "loading", selectedCommitDetailsError: null });
    }
    try {
      const details = await invokeFn<CommitDetails>("cmd_get_commit_details", {
        repoPath,
        commitId,
        ...(parentIndex != null && parentIndex > 1 ? { parentIndex } : {}),
      });
      if (!stillWanted()) return;
      record({
        selectedCommitDetails: details,
        selectedCommitDetailsStatus: "ready",
        selectedCommitDetailsError: null,
      });
    } catch (err) {
      // The row itself already renders, so a failure costs the lower pane's
      // content. The pane is told (status "error", with the reason and a
      // Retry) instead of showing a commit with zero changed files, and a
      // breadcrumb still goes to the diagnostics ring.
      reportFailure("graph-details", `${repoPath}/${commitId}: ${formatErrorRaw(err)}`);
      if (stillWanted()) {
        record({
          selectedCommitDetails: null,
          selectedCommitDetailsStatus: "error",
          selectedCommitDetailsError: formatError(err),
        });
      }
      return;
    }
    // After the details are on screen and not awaited by anything that gates
    // them: verifying runs the person's signing program, which has taken ten
    // seconds for one PGP commit. The backend caches it, so selecting the same
    // commit again answers at once.
    void verifySignature(repoPath, token, commitId, seq);
  }

  /** Attaches the selected commit's signature verification to its details. */
  async function verifySignature(
    repoPath: string,
    token: number,
    commitId: string,
    seq?: number
  ) {
    let check: CommitSignatureCheck | null;
    try {
      // A reply with no verdict in it is a check that did not happen, the same
      // as a failure: `null`, never left pending.
      check = (await invokeFn<CommitSignatureCheck | undefined>("cmd_verify_commit_signature", {
        repoPath,
        commitId,
      })) ?? null;
    } catch (err) {
      // Not a verdict: the pane says the signature was not checked, never
      // that the commit is unsigned.
      reportFailure("graph-signature", `${repoPath}/${commitId}: ${formatErrorRaw(err)}`);
      check = null;
    }
    if (!isCurrent(repoPath, token)) return;
    if (seq !== undefined && !selectionCurrent(repoPath, seq)) return;
    const attach = (details: SelectedCommitDetails | null): SelectedCommitDetails | null =>
      details?.id === commitId ? { ...details, signature_check: check } : details;
    const cachedNow = cache.get(repoPath);
    if (cachedNow && cachedNow.selectedCommit?.id === commitId) {
      cachedNow.selectedCommitDetails = attach(cachedNow.selectedCommitDetails);
    }
    if (visiblePath === repoPath) {
      update((s) =>
        s.selectedCommit?.id === commitId
          ? { ...s, selectedCommitDetails: attach(s.selectedCommitDetails) }
          : s
      );
    }
  }

  function cancelRefinement(path: string): void {
    const controller = refinements.get(path);
    if (!controller) return;
    refinements.delete(path);
    controller.abort();
    const cached = cache.get(path);
    if (cached && cached.refiningTopo) {
      cached.refiningTopo = false;
    }
    if (visiblePath === path) update((s) => ({ ...s, refiningTopo: false }));
  }

  const api = {
    subscribe,
    showRepo: (path: string | null) => {
      if (visiblePath !== null && visiblePath !== path) {
        // Switching repository tabs cancels any in-flight Phase 2 refinement
        // for the tab we just left so background walks never pile up.
        cancelRefinement(visiblePath);
      }
      visiblePath = path;
      if (!path) {
        set(emptyVisible(null, DEFAULT_MAX_COMMITS, false));
        return;
      }
      const cached = cache.get(path);
      if (cached) {
        touch(path, cached);
        update((s) => ({
          ...s,
          rows: cached.rows,
          commits: cached.commits,
          refs: cached.refs,
          headId: cached.headId,
          selectedCommit: cached.selectedCommit,
          selectedCommitDetails: cached.selectedCommitDetails,
          selectedCommitDetailsStatus: cached.selectedCommitDetailsStatus,
          selectedCommitDetailsError: cached.selectedCommitDetailsError,
          maxCommits: cached.maxCommits,
          hasMore: cached.hasMore,
          warnings: cached.warnings,
          notices: cached.notices,
          mainlineId: cached.mainlineId,
          mainlineName: cached.mainlineName,
          graphHandle: cached.graphHandle,
          totalRows: cached.totalRows,
          maxLane: cached.maxLane,
          sliceStart: cached.sliceStart,
          crossingEdges: cached.crossingEdges,
          rowWindow: cached.rowWindow,
          provisional: cached.provisional,
          refiningTopo: cached.refiningTopo,
          commitGraphState: cached.commitGraphState,
          error: null,
          errorRequest: null,
          isLoading: false,
          visiblePath: path,
        }));
        // Coming back to a page whose refinement was cancelled or failed asks
        // again: activation loads nothing itself, so the page would otherwise
        // stay short and date-ordered. A load still out starts its own.
        if (cached.provisional && !refinements.has(path) && !loads.has(path)) {
          void api.loadGraph(path, cached.query, cached.revision, {
            refScope: cached.refScope,
            refCap: cached.refCap,
            collapseLinearRuns: cached.collapseLinearRuns,
            graphOrder: cached.graphOrder,
            laneLayout: cached.laneLayout,
          });
        }
        return;
      }
      update(() => emptyVisible(path, limitFor(path), true));
    },
    /** How many repositories hold rows right now (at most `cacheLimit`), for tests and diagnostics. */
    retainedGraphs: (): number => cache.size,
    /** How many repositories may keep their rows now. */
    cacheLimit: (): number => cacheLimit,
    /**
     * Changes how many repositories keep their rows (floored, at least one; a
     * value that is not a finite number is ignored). A smaller limit sheds
     * the least recently used repositories at once, through the same trim that
     * enforces it after every load, and never the visible one; a larger one
     * only lets later visits stay.
     */
    setCacheLimit: (next: number): void => {
      if (!Number.isFinite(next)) return;
      cacheLimit = Math.max(1, Math.floor(next));
      trim();
    },
    /**
     * Releases every cached commit graph (including the currently visible
     * repository's row array) when the window is hidden and deep-shedding.
     * Selection, page-size limits, and `visiblePath` stay intact so waking
     * reloads cleanly behind the graph skeleton.
     */
    shedAll: (): number => {
      const dropped = cache.size;
      if (dropped === 0) return 0;
      for (const [path, entry] of cache) {
        shed.set(path, {
          query: entry.query,
          revision: entry.revision,
          refScope: entry.refScope,
          maxCommits: entry.maxCommits,
          selectedCommitId: entry.selectedCommit?.id ?? null,
        });
      }
      cache.clear();
      for (const controller of refinements.values()) controller.abort();
      refinements.clear();
      for (const flight of sliceLoads.values()) flight.controller.abort();
      sliceLoads.clear();
      sliceSeqs.clear();
      askedRows.clear();
      if (visiblePath !== null) {
        const path = visiblePath;
        update((s) => ({
          ...s,
          rows: [],
          graphHandle: null,
          totalRows: 0,
          sliceStart: 0,
          crossingEdges: [],
          rowWindow: new Map<number, VisualCommitRow>(),
          isLoading: false,
          visiblePath: path,
        }));
      }
      return dropped;
    },
    /** Everything held for a closed tab: rows, the shed view, and the ordering state. */
    evict: (path: string) => {
      cache.delete(path);
      shed.delete(path);
      pinned.delete(path);
      expandedRunsByRepo.delete(path);
      pinnedRefsByRepo.delete(path);
      coarsenModes.delete(path);
      expandedSpansByRepo.delete(path);
      // Prune the ordering maps too: entries for closed repos would otherwise
      // grow without bound. A missing entry orphans every outstanding token
      // for this path (undefined === token is false), which is exactly what
      // the old bump achieved; uniqueness of fresh tokens comes from the
      // store-wide sources above.
      generations.delete(path);
      selections.delete(path);
      loads.get(path)?.abort();
      loads.delete(path);
      cancelRefinement(path);
      sliceLoads.get(path)?.controller.abort();
      sliceLoads.delete(path);
      sliceSeqs.delete(path);
      askedRows.delete(path);
      warnedSignatures.delete(path);
      if (visiblePath === path) {
        visiblePath = null;
        set(emptyVisible(null, DEFAULT_MAX_COMMITS, false));
      }
    },
    /**
     * Requests one page of history. The per-repository page size persists in
     * the cache, so "load more" raises it and reloads rather than stitching
     * two independently-solved lane graphs together.
     */
    loadGraph: async (
      repoPath: string,
      query = "",
      revision: string | null = null,
      opts: {
        forceLimit?: number;
        refScope?: RefScope;
        refCap?: GraphRefCap;
        collapseLinearRuns?: LinearRunCollapseMode;
        graphOrder?: GraphOrder;
        laneLayout?: LaneLayout;
        withoutToken?: boolean;
        withoutProvisional?: boolean;
        coarsenMode?: CoarsenMode;
        expandedSpanIds?: string[];
      } = {}
    ): Promise<void> => {
      if (!repoPath) return;
      query = normalizeGraphQuery(query);
      const token = bump(repoPath);
      cancelRefinement(repoPath);
      const max = opts.forceLimit ?? limitFor(repoPath);
      const coarsenMode = opts.coarsenMode ?? coarsenModeFor(repoPath);
      const expandedSpanIds = opts.expandedSpanIds
        ? [...new Set(opts.expandedSpanIds)].sort()
        : expandedSpansFor(repoPath);
      coarsenModes.set(repoPath, coarsenMode);
      expandedSpansByRepo.set(repoPath, expandedSpanIds);
      // Stale-while-revalidate: a background reload of the SAME view must
      // not flash the progress bar over the cached rows. A blank slate, or
      // rows that answer a different query or branch than the one asked
      // for, shows the loading state: the user just typed a filter and
      // must see it working, not a silent row swap half a second later.
      const refScope = refScopeOf(opts.refScope);
      const refCap = refCapOf(opts.refCap);
      const collapseLinearRuns = collapseModeOf(opts.collapseLinearRuns);
      const graphOrder = graphOrderOf(opts.graphOrder);
      const laneLayout = laneLayoutOf(opts.laneLayout);
      const expandedRunsList = Array.from(expandedRunsByRepo.get(repoPath) ?? []).sort();
      const pinnedRefsList = Array.from(pinnedRefsByRepo.get(repoPath) ?? []).sort();
      const expandedRunsKey = expandedRunsList.join(",");
      const pinnedRefsKey = pinnedRefsList.join(",");
      const cached = cache.get(repoPath);
      const refining =
        cached !== undefined &&
        (cached.query !== query ||
          cached.revision !== revision ||
          cached.refScope !== refScope ||
          cached.refCap !== refCap ||
          cached.collapseLinearRuns !== collapseLinearRuns ||
          cached.graphOrder !== graphOrder ||
          cached.laneLayout !== laneLayout ||
          cached.expandedRunsKey !== expandedRunsKey ||
          cached.pinnedRefsKey !== pinnedRefsKey ||
          cached.coarsenMode !== coarsenMode ||
          !sameSpanList(cached.expandedSpanIds, expandedSpanIds));
      if ((!cached || refining) && visiblePath === repoPath) {
        update((s) => ({
          ...s,
          isLoading: true,
          error: null,
          errorRequest: null,
          visiblePath: repoPath,
          coarsenMode,
          expandedSpanIds,
        }));
      }
      const controller = new AbortController();
      const olderLoad = loads.get(repoPath);
      loads.set(repoPath, controller);
      sliceLoads.get(repoPath)?.controller.abort();
      sliceLoads.delete(repoPath);
      // The token vouches for the page held, so it is offered only for a
      // reload of that very page: same query, branch, scope and window. A
      // "load more" raises the window and so never sends one.
      const knownToken =
        !opts.withoutToken &&
        cached !== undefined &&
        !refining &&
        cached.maxCommits === max &&
        !revision
          ? cached.graphToken
          : null;
      const invokeArgs: Record<string, unknown> = {
        repoPath,
        maxCommits: max,
        query: query || null,
        revision: revision || null,
        refScope,
        knownToken,
        viewportRows: INITIAL_VIEWPORT_ROWS,
      };
      if (coarsenMode !== "auto") {
        invokeArgs.coarsenMode = coarsenMode;
      }
      if (expandedSpanIds.length > 0) {
        invokeArgs.expandedSpanIds = expandedSpanIds;
      }
      const maxRefsArg = refCapToArg(refCap);
      if (maxRefsArg !== null) invokeArgs.maxRefs = maxRefsArg;
      if (pinnedRefsList.length > 0) invokeArgs.pinnedRefs = pinnedRefsList;
      const collapseArg = linearRunCollapseToArg(collapseLinearRuns);
      if (collapseArg !== null) invokeArgs.collapseLinearRuns = collapseArg;
      const orderArg = graphOrderToArg(graphOrder);
      if (orderArg !== null) invokeArgs.graphOrder = orderArg;
      const laneArg = laneLayoutToArg(laneLayout);
      if (laneArg !== null) invokeArgs.laneLayout = laneArg;
      if (expandedRunsList.length > 0) invokeArgs.expandedRuns = expandedRunsList;
      // Opt into fast Phase 1 provisional date-order first window on initial
      // unfiltered Topo loads when we have no valid cached token.
      const allowProvisional =
        !opts.withoutProvisional &&
        graphOrder === "topo" &&
        !query &&
        !revision &&
        knownToken === null;
      if (allowProvisional) {
        invokeArgs.allowProvisional = true;
      }
      try {
        let pending: Promise<CommitGraphPayload | ArrayBuffer | Uint8Array>;
        try {
          pending = invokeFn<CommitGraphPayload | ArrayBuffer | Uint8Array>(
            "cmd_get_commit_graph",
            invokeArgs,
            { signal: controller.signal },
          );
        } finally {
          // After the newer read is issued, never before: a newer load of the
          // same request joins the older read, and the older one is stopped
          // only when nobody else waits for it.
          olderLoad?.abort();
        }
        const rawPayload = await pending;
        if (!isCurrent(repoPath, token)) return;
        const payload = isBinaryCommitGraph(rawPayload)
          ? await decodeCommitGraphBinary(rawPayload)
          : rawPayload;
        if (!isCurrent(repoPath, token)) return;
        loads.delete(repoPath);
        decodeCounters.answers += 1;
        decodeCounters.rowsDecoded += payload.rows?.length ?? 0;
        decodeCounters.refsDecoded += payload.refs?.length ?? 0;
        if (payload.unchanged === true) decodeCounters.unchanged += 1;
        else if (payload.window_unchanged === true) decodeCounters.refsOnly += 1;
        else decodeCounters.full += 1;

        // Assembly warnings ride along with an otherwise-good payload: each
        // one marks a degraded facet (the HEAD marker, ref labels) that would
        // otherwise render as if it were honestly empty.
        //
        // `payload.notices` is deliberately NOT here. A notice is a true
        // statement about the repository — "36 commits live in refs/cmux and
        // this scope does not draw them" — and the backend keeps it in its own
        // list precisely so the client cannot file it as a fault again. It
        // used to go through this path, so a workspace of agent-driven
        // repositories wrote the same correct sentence into the crash log on
        // every launch, and once per new checkpoint commit besides (the
        // dedupe key below embeds the count, so 36 → 37 is a fresh entry).
        // It renders next to the graph instead; see `HistoryView`.
        //
        // Handled BEFORE the identical-payload short-circuit below. Warnings
        // are not part of the rendered-history signature, so a degradation
        // that appears while the rows stay the same — a ref listing that
        // starts failing, a namespace that starts hiding commits — returned
        // early and was never reported at all. Whether history changed and
        // whether the load degraded are two different questions.
        //
        // Logged when the SET changes: a warning that is still true is not
        // news, the watcher reloads on every settled write, and re-logging
        // the same pair every few seconds is how a ring buffer loses the
        // entry that mattered. The live set still rides in `state.warnings`.
        const warningList = payload.warnings ?? [];
        const warningSignature = warningList.join("\u0001");
        if (warningSignature === "") {
          warnedSignatures.delete(repoPath);
        } else if (warnedSignatures.get(repoPath) !== warningSignature) {
          warnedSignatures.set(repoPath, warningSignature);
          for (const w of warningList) {
            // Named by repository, like graph-details and graph-load below.
            // The ring coalesces by fingerprint and deliberately keeps
            // repository names discriminating, so an unattributed warning
            // folds two repositories' problems into one entry with a count —
            // which is exactly the case a workspace of several repos hits.
            reportFailure("graph", `${repoPath}: ${w}`);
          }
        }

        const previous = cache.get(repoPath);
        if (payload.window_unchanged === true) {
          // The walk returned the window held, and a ref moved: keep the rows
          // (and their identity, so canvas caches survive) and take the refs.
          // Guarded as the unchanged answer is, against the token offered.
          if (
            knownToken !== null &&
            previous !== undefined &&
            previous.graphToken === knownToken &&
            previous.query === query &&
            previous.revision === revision &&
            previous.refScope === refScope &&
            previous.refCap === refCap &&
            previous.collapseLinearRuns === collapseLinearRuns &&
            previous.graphOrder === graphOrder &&
            previous.laneLayout === laneLayout &&
            previous.expandedRunsKey === expandedRunsKey &&
            previous.pinnedRefsKey === pinnedRefsKey &&
            previous.maxCommits === max &&
            previous.coarsenMode === coarsenMode &&
            sameSpanList(previous.expandedSpanIds, expandedSpanIds)
          ) {
            const refs = payload.refs ?? [];
            const notices = payload.notices ?? [];
            previous.refs = refs;
            previous.headId = payload.head_id;
            previous.notices = notices;
            previous.warnings = payload.warnings ?? [];
            // Without a token of its own the answer leaves none: the held one
            // was issued for the refs before this move, and the refs now
            // drawn are not the ones it vouches for. Keeping it would let a
            // later reload whose fingerprint returned to the old one be
            // answered unchanged while these refs stayed on screen.
            previous.graphToken = payload.graph_token ?? null;
            if (payload.handle) previous.graphHandle = payload.handle;
            touch(repoPath, previous);
            previous.signature = graphSignatureFrom(
              {
                head_id: payload.head_id,
                refs,
                has_more: previous.hasMore,
                notices,
                mainline_id: previous.mainlineId,
                mainline_name: previous.mainlineName,
              },
              previous.rowsSignature
            );
            if (visiblePath === repoPath) {
              update((s) => ({
                ...s,
                refs,
                headId: payload.head_id,
                notices,
                warnings: previous.warnings,
                isLoading: false,
                error: null,
                errorRequest: null,
              }));
            }
            askAgain(repoPath);
            return;
          }
          return api.loadGraph(repoPath, query, revision, { ...opts, withoutToken: true });
        }
        if (payload.unchanged === true) {
          // The token named the page held: nothing to decode, hash or swap.
          // Only trusted while the entry it was issued for is still the one
          // cached; if that moved while the call was in flight, ask again for
          // the whole page rather than keep rows that answer another view.
          if (
            knownToken !== null &&
            payload.graph_token === knownToken &&
            previous !== undefined &&
            previous.graphToken === knownToken &&
            previous.query === query &&
            previous.revision === revision &&
            previous.refScope === refScope &&
            previous.refCap === refCap &&
            previous.collapseLinearRuns === collapseLinearRuns &&
            previous.graphOrder === graphOrder &&
            previous.laneLayout === laneLayout &&
            previous.expandedRunsKey === expandedRunsKey &&
            previous.pinnedRefsKey === pinnedRefsKey &&
            previous.maxCommits === max &&
            previous.coarsenMode === coarsenMode &&
            sameSpanList(previous.expandedSpanIds, expandedSpanIds)
          ) {
            if (payload.handle) previous.graphHandle = payload.handle;
            settleVisible(repoPath);
            askAgain(repoPath);
            return;
          }
          return api.loadGraph(repoPath, query, revision, { ...opts, withoutToken: true });
        }
        // One walk over the payload per reload: the cached side was hashed
        // when it was stored, and the new entry keeps this one.
        const rowsSignature = graphRowsSignature(payload.rows);
        const signature = graphSignatureFrom(payload, rowsSignature);
        // A provisional page is never settled here: it has no token, so every
        // reload of it is provisional and identical too, and this load has
        // already cancelled the refinement that would have replaced it.
        if (
          payload.provisional !== true &&
          previous &&
          previous.query === query &&
          previous.revision === revision &&
          previous.refScope === refScope &&
          previous.refCap === refCap &&
          previous.collapseLinearRuns === collapseLinearRuns &&
          previous.graphOrder === graphOrder &&
          previous.laneLayout === laneLayout &&
          previous.expandedRunsKey === expandedRunsKey &&
          previous.pinnedRefsKey === pinnedRefsKey &&
          previous.maxCommits === max &&
          previous.signature === signature
        ) {
          // Identical reload: retire the flag, keep every array identity so
          // downstream caches (canvas strips) survive untouched. The state
          // moved without moving the page, so the token is the new one.
          previous.graphToken = payload.graph_token ?? null;
          previous.coarsenMode = coarsenMode;
          previous.expandedSpanIds = expandedSpanIds;
          if (payload.handle && payload.handle !== previous.graphHandle) {
            previous.graphHandle = payload.handle;
            if (visiblePath === repoPath) {
              update((s) => ({
                ...s,
                graphHandle: previous.graphHandle,
                coarsenMode: previous.coarsenMode,
                expandedSpanIds: previous.expandedSpanIds,
                isLoading: false,
                error: null,
                errorRequest: null,
              }));
              askAgain(repoPath);
              return;
            }
          }
          settleVisible(repoPath);
          askAgain(repoPath);
          return;
        }

        const keepId = previous?.selectedCommit?.id ?? shed.get(repoPath)?.selectedCommitId ?? undefined;
        const kept = keepId ? payload.rows.find((row) => row.id === keepId) : undefined;
        // A selection the previous rows did not draw either was chosen by id
        // (a reflog entry a reset orphaned): the walk was never going to hold
        // it, so a reload keeps it rather than swapping in the newest row. A
        // drawn selection a filter dropped still falls back, as before.
        // A selection pinned by HEAD moves or Suspects is kept the same way,
        // drawn or not: that list still highlights it.
        const offGraph =
          previous?.selectedCommit &&
          (pinned.get(repoPath) === previous.selectedCommit.id ||
            !previous.rows.some((row) => row.id === previous.selectedCommit?.id))
            ? previous.selectedCommit
            : undefined;
        const selectedCommit =
          kept ?? offGraph ?? (payload.rows.length > 0 ? (payload.rows[0] ?? null) : null);
        if (selectedCommit?.id !== pinned.get(repoPath)) pinned.delete(repoPath);
        const keepDetails =
          previous &&
          selectedCommit &&
          previous.selectedCommitDetails?.id === selectedCommit.id
            ? previous.selectedCommitDetails
            : null;
        const graphHandle = payload.handle ?? null;
        const totalRows = payload.total_rows ?? payload.rows.length;
        const maxLane = payload.max_lane ?? maxLaneOfRows(payload.rows);
        const rowWindow = buildRowWindow(0, payload.rows);
        const isProvisional = payload.provisional === true;
        const commitGraphState = payload.commit_graph_state ?? null;
        const next: CachedGraph = {
          rows: payload.rows,
          commits: payload.rows,
          refs: payload.refs ?? [],
          headId: payload.head_id,
          selectedCommit,
          selectedCommitParentIndex:
            previous && selectedCommit && previous.selectedCommit?.id === selectedCommit.id
              ? previous.selectedCommitParentIndex
              : null,
          selectedCommitDetails: keepDetails,
          selectedCommitDetailsStatus: keepDetails ? "ready" : "idle",
          selectedCommitDetailsError: null,
          query,
          revision,
          refScope,
          refCap,
          collapseLinearRuns,
          graphOrder,
          laneLayout,
          expandedRunsKey,
          pinnedRefsKey,
          maxCommits: max,
          coarsenMode,
          expandedSpanIds,
          hasMore: payload.has_more === true,
          warnings: payload.warnings ?? [],
          notices: payload.notices ?? [],
          mainlineId: payload.mainline_id ?? null,
          mainlineName: payload.mainline_name ?? null,
          signature,
          rowsSignature,
          graphToken: payload.graph_token ?? null,
          graphHandle,
          totalRows,
          maxLane,
          sliceStart: 0,
          crossingEdges: [],
          rowWindow,
          provisional: isProvisional,
          refiningTopo: isProvisional,
          commitGraphState,
        };
        shed.delete(repoPath);
        askedRows.delete(repoPath);
        touch(repoPath, next);
        trim();
        if (visiblePath === repoPath) {
          update((s) => ({
            ...s,
            rows: next.rows,
            commits: next.commits,
            refs: next.refs,
            headId: next.headId,
            selectedCommit: next.selectedCommit,
            selectedCommitDetails: next.selectedCommitDetails,
            selectedCommitDetailsStatus: next.selectedCommitDetailsStatus,
            selectedCommitDetailsError: next.selectedCommitDetailsError,
            maxCommits: max,
            hasMore: next.hasMore,
            warnings: next.warnings,
            notices: next.notices,
            mainlineId: next.mainlineId,
            mainlineName: next.mainlineName,
            graphHandle: next.graphHandle,
            totalRows: next.totalRows,
            maxLane: next.maxLane,
            sliceStart: next.sliceStart,
            crossingEdges: next.crossingEdges,
            rowWindow: next.rowWindow,
            coarsenMode: next.coarsenMode,
            expandedSpanIds: next.expandedSpanIds,
            provisional: next.provisional,
            refiningTopo: next.refiningTopo,
            commitGraphState: next.commitGraphState,
            error: null,
            errorRequest: null,
            isLoading: false,
            visiblePath: repoPath,
          }));
        }

        // Phase 2: when a fast provisional Phase 1 window lands, launch a
        // cancellable background `--topo-order` fetch for the full window.
        // Any tab switch, filter edit, or manual reload aborts it immediately
        // and bumps `token` so stale responses are discarded.
        if (isProvisional) {
          const refineController = new AbortController();
          refinements.set(repoPath, refineController);
          const phase2Args: Record<string, unknown> = {
            ...invokeArgs,
            knownToken: null,
            allowProvisional: false,
          };
          void (async () => {
            try {
              const rawRefined = await invokeFn<CommitGraphPayload | ArrayBuffer | Uint8Array>(
                "cmd_get_commit_graph",
                phase2Args,
                { signal: refineController.signal },
              );
              // Decoding may inflate the summaries, so it is awaited before the
              // request is checked: a tab switch or a newer load in the meantime
              // still finds this refinement and cancels it.
              const refined = isBinaryCommitGraph(rawRefined)
                ? await decodeCommitGraphBinary(rawRefined)
                : rawRefined;
              if (
                refineController.signal.aborted ||
                !isCurrent(repoPath, token) ||
                refinements.get(repoPath) !== refineController
              ) {
                return;
              }
              refinements.delete(repoPath);
              const liveCached = cache.get(repoPath);
              const activeKeepId = liveCached?.selectedCommit?.id ?? selectedCommit?.id;
              const keptRow = activeKeepId
                ? refined.rows.find((row) => row.id === activeKeepId)
                : undefined;
              const refinedSelected =
                keptRow ??
                liveCached?.selectedCommit ??
                (refined.rows.length > 0 ? (refined.rows[0] ?? null) : null);
              const refinedRowsSig = graphRowsSignature(refined.rows);
              const refinedNotices = [...(refined.notices ?? [])];
              if (
                commitGraphState === "missing" ||
                commitGraphState === "stale"
              ) {
                const hintNotice =
                  commitGraphState === "missing"
                    ? "No commit-graph file found; writing one speeds up future opens."
                    : "Commit-graph is stale; updating it speeds up future opens.";
                if (!refinedNotices.some((n) => n.includes("commit-graph"))) {
                  refinedNotices.push(hintNotice);
                }
              }
              const refinedSig = graphSignatureFrom(
                { ...refined, notices: refinedNotices },
                refinedRowsSig,
              );
              const refinedHandle = refined.handle ?? null;
              const refinedTotalRows = refined.total_rows ?? refined.rows.length;
              const refinedMaxLane = refined.max_lane ?? maxLaneOfRows(refined.rows);
              const refinedRowWindow = buildRowWindow(0, refined.rows);
              const refinedEntry: CachedGraph = {
                ...(liveCached ?? next),
                rows: refined.rows,
                commits: refined.rows,
                refs: refined.refs ?? [],
                headId: refined.head_id,
                selectedCommit: refinedSelected,
                hasMore: refined.has_more === true,
                warnings: refined.warnings ?? [],
                notices: refinedNotices,
                mainlineId: refined.mainline_id ?? null,
                mainlineName: refined.mainline_name ?? null,
                signature: refinedSig,
                rowsSignature: refinedRowsSig,
                graphToken: refined.graph_token ?? null,
                graphHandle: refinedHandle,
                totalRows: refinedTotalRows,
                maxLane: refinedMaxLane,
                sliceStart: 0,
                crossingEdges: [],
                rowWindow: refinedRowWindow,
                provisional: false,
                refiningTopo: false,
                commitGraphState,
              };
              askedRows.delete(repoPath);
              touch(repoPath, refinedEntry);
              const refinedSeq = ++topoRefinedSeqSource;
              if (visiblePath === repoPath) {
                update((s) => ({
                  ...s,
                  rows: refinedEntry.rows,
                  commits: refinedEntry.commits,
                  refs: refinedEntry.refs,
                  headId: refinedEntry.headId,
                  selectedCommit: refinedEntry.selectedCommit,
                  hasMore: refinedEntry.hasMore,
                  warnings: refinedEntry.warnings,
                  notices: refinedEntry.notices,
                  mainlineId: refinedEntry.mainlineId,
                  mainlineName: refinedEntry.mainlineName,
                  graphHandle: refinedEntry.graphHandle,
                  totalRows: refinedEntry.totalRows,
                  maxLane: refinedEntry.maxLane,
                  sliceStart: refinedEntry.sliceStart,
                  crossingEdges: refinedEntry.crossingEdges,
                  rowWindow: refinedEntry.rowWindow,
                  provisional: false,
                  refiningTopo: false,
                  commitGraphState: refinedEntry.commitGraphState,
                  topoRefinedSeq: refinedSeq,
                }));
              }
            } catch (refineErr: unknown) {
              if (refinements.get(repoPath) === refineController) {
                refinements.delete(repoPath);
              }
              if (refineController.signal.aborted || !isCurrent(repoPath, token)) return;
              const liveCached = cache.get(repoPath);
              if (liveCached) liveCached.refiningTopo = false;
              if (visiblePath === repoPath) {
                update((s) => ({ ...s, refiningTopo: false }));
              }
              reportFailure(
                "graph-refine",
                `background topo refinement failed for ${repoPath}: ${formatErrorRaw(refineErr)}`,
              );
            }
          })();
        }
        // No console.warn for `next.warnings` here, deliberately. Backend read
        // failures already reach diagnostics above, via reportFailure("graph").
        // That path replaced this console loop but landed beside it instead of
        // removing it, so every warning was recorded TWICE — once as "graph",
        // once as "console" (the global console patch records both severities)
        // — and the console copy re-fired on every load rather than only when
        // the warning set changed. Two entries per warning, one of them
        // repeating, is precisely how the ring loses the entry that mattered,
        // which is the thing the dedupe above exists to prevent. Failures that
        // are not warnings keep their own breadcrumbs: see graph-details and
        // graph-load below.

        if (selectedCommit) {
          await fetchDetails(repoPath, token, selectedCommit.id, undefined, next.selectedCommitParentIndex);
        }
      } catch (err: unknown) {
        if (!isCurrent(repoPath, token)) return;
        loads.delete(repoPath);
        // A failed load is reported, not laundered into an empty graph: the
        // last good cache stays intact so switching tabs serves real history.
        // A background load has no pane to raise an error banner, so leave a
        // diagnostics breadcrumb — an invisible failure used to vanish with
        // no trace at all. Visible failures keep their banner as the one
        // breadcrumb; double-reporting them would only duplicate it.
        if (visiblePath !== repoPath) {
          reportFailure("graph-load", `graph load failed for ${repoPath}: ${formatErrorRaw(err)}`);
        }
        if (visiblePath === repoPath) {
          update((s) => ({
            ...s,
            isLoading: false,
            // A failed load says nothing about whether older history exists:
            // keep what the last good page reported, so "Load older history"
            // does not vanish because one reload timed out.
            hasMore: s.hasMore,
            error: formatError(err),
            // Retry repeats THIS request (its page size, and whether the
            // rows on screen belong to a different filter).
            errorRequest: { limit: max, refining },
            visiblePath: repoPath,
          }));
          askAgain(repoPath);
        }
      }
    },
    /**
     * Ensures the held slice covers `[startRow, startRow + count)` plus a margin.
     * Asks for nothing while it does, or while a request already out covers those
     * rows; aborts a request that no longer covers them, prunes distant rows to
     * stay O(viewport), and transparently re-opens the backend session if its
     * cached handle was evicted.
     */
    requestViewportRange: async (
      startRow: number,
      count: number,
      repoPath?: string,
      _retried = false,
    ): Promise<void> => {
      const path = repoPath ?? visiblePath;
      if (!path) return;
      const cached = cache.get(path);
      if (!cached || !cached.graphHandle || cached.totalRows === 0) return;
      askedRows.set(path, { start: startRow, count });

      const safeStart = Math.max(0, Math.min(Math.floor(startRow), cached.totalRows - 1));
      const safeCount = Math.max(1, Math.floor(count));
      const visible = {
        start: safeStart,
        end: Math.min(cached.totalRows, safeStart + safeCount),
      };

      const held = { start: cached.sliceStart, end: cached.sliceStart + cached.rows.length };
      const enough = rangeCovers(held, visible, SLICE_MARGIN_ROWS, cached.totalRows);
      const inFlight = sliceLoads.get(path);
      if (inFlight?.handle === cached.graphHandle && rangeCovers(inFlight, visible, 0, cached.totalRows)) {
        inFlight.visible = visible;
        return;
      }
      // Landing now would replace the visible rows with ones out of view.
      inFlight?.controller.abort();
      sliceLoads.delete(path);
      if (enough) return;

      // Rows enough below means the shortage is above: the reader is going up.
      const upwards = Math.min(cached.totalRows, visible.end + SLICE_MARGIN_ROWS) <= held.end;
      const wanted = planSlice(visible, upwards, cached.totalRows);
      const seq = ++sliceSeqSource;
      sliceSeqs.set(path, seq);
      const token = generations.get(path) ?? 0;
      const controller = new AbortController();
      const flight: SliceFlight = { controller, handle: cached.graphHandle, ...wanted, visible };
      sliceLoads.set(path, flight);

      try {
        const rawSlice = await invokeFn<CommitGraphSlice | ArrayBuffer | Uint8Array>(
          "cmd_get_commit_graph_slice",
          {
            handle: flight.handle,
            startRow: flight.start,
            count: flight.end - flight.start,
          },
          { signal: controller.signal },
        );
        if (controller.signal.aborted) return;
        if (!isCurrent(path, token) || sliceSeqs.get(path) !== seq) return;
        const slice = isBinaryCommitGraph(rawSlice)
          ? await decodeBinaryCommitGraphSlice(rawSlice)
          : rawSlice;
        if (controller.signal.aborted) return;
        if (!isCurrent(path, token) || sliceSeqs.get(path) !== seq) return;
        const current = cache.get(path);
        // A reload that landed meanwhile owns the rows; these are the old graph's.
        if (!current || current.graphHandle !== flight.handle) return;

        for (let i = 0; i < slice.rows.length; i++) {
          current.rowWindow.set(slice.start_row + i, slice.rows[i]);
        }
        pruneRowWindow(current.rowWindow, Math.floor((flight.visible.start + flight.visible.end) / 2));

        current.rows = slice.rows;
        current.commits = slice.rows;
        current.sliceStart = slice.start_row;
        current.totalRows = slice.total_rows;
        current.maxLane = slice.max_lane;
        current.crossingEdges = slice.crossing_edges ?? [];

        if (visiblePath === path) {
          update((s) => ({
            ...s,
            rows: current.rows,
            commits: current.commits,
            graphHandle: current.graphHandle,
            totalRows: current.totalRows,
            maxLane: current.maxLane,
            sliceStart: current.sliceStart,
            crossingEdges: current.crossingEdges,
            rowWindow: current.rowWindow,
          }));
        }
      } catch (err: unknown) {
        if (controller.signal.aborted) return;
        if (!isCurrent(path, token) || sliceSeqs.get(path) !== seq) return;
        // Settled, so the request below must not be taken for one that is still out.
        sliceLoads.delete(path);
        const retry = () =>
          api.requestViewportRange(flight.visible.start, flight.visible.end - flight.visible.start, path, true);
        if (!_retried && isSessionEvictedError(err)) {
          // Backend evicted this handle: transparently re-open the session and retry the slice.
          const current = cache.get(path);
          if (!current) return;
          // Asked for again below, once. Were the reload to ask too, a session that
          // keeps being evicted would turn load and request into a loop.
          askedRows.delete(path);
          await api.loadGraph(path, current.query, current.revision, {
            forceLimit: current.maxCommits,
            refScope: current.refScope,
            withoutToken: true,
          });
          await retry();
          return;
        }
        reportFailure("graph-slice", `${path}: ${formatErrorRaw(err)}`);
        // Scroll steps this request covered asked for nothing themselves, so if
        // their rows are still missing nobody else will. Once: a second failure
        // waits for the next step.
        const current = cache.get(path);
        if (
          !_retried &&
          current &&
          !rangeCovers(
            { start: current.sliceStart, end: current.sliceStart + current.rows.length },
            flight.visible,
            0,
            current.totalRows,
          )
        ) {
          await retry();
        }
      } finally {
        if (sliceLoads.get(path) === flight) {
          sliceLoads.delete(path);
        }
      }
    },
    /** Raises the page ceiling for a repository and reloads. */
    loadMore: async (repoPath: string, query = "", revision: string | null = null) => {
      const current = limitFor(repoPath);
      const next = nextLoadLimit(current);
      if (next === null || !repoPath) return false;
      await api.loadGraph(repoPath, query, revision, { forceLimit: next });
      return true;
    },
    /** Expands a collapsed linear run in-place and reloads the current graph view. */
    expandLinearRun: async (repoPath: string, runId: string) => {
      if (!repoPath || !runId) return;
      let setForRepo = expandedRunsByRepo.get(repoPath);
      if (!setForRepo) {
        setForRepo = new Set<string>();
        expandedRunsByRepo.set(repoPath, setForRepo);
      }
      if (setForRepo.has(runId)) return;
      setForRepo.add(runId);
      const cached = cache.get(repoPath);
      await api.loadGraph(repoPath, cached?.query ?? "", cached?.revision ?? null, {
        withoutToken: true,
      });
    },
    /** Pins a ref name so bounded ref-scope always includes it, and reloads. */
    pinRef: async (repoPath: string, refName: string) => {
      if (!repoPath || !refName) return;
      let setForRepo = pinnedRefsByRepo.get(repoPath);
      if (!setForRepo) {
        setForRepo = new Set<string>();
        pinnedRefsByRepo.set(repoPath, setForRepo);
      }
      if (setForRepo.has(refName)) return;
      setForRepo.add(refName);
      const cached = cache.get(repoPath);
      await api.loadGraph(repoPath, cached?.query ?? "", cached?.revision ?? null, {
        withoutToken: true,
      });
    },
    /** Expands a collapsed supernode span on demand by re-solving the window in Rust. */
    expandSpan: async (
      repoPath: string,
      spanId: string,
      query = "",
      revision: string | null = null,
    ) => {
      if (!repoPath || !spanId) return;
      const current = expandedSpansFor(repoPath);
      if (current.includes(spanId)) return;
      const nextSpans = [...current, spanId].sort();
      await api.loadGraph(repoPath, query, revision, {
        expandedSpanIds: nextSpans,
        withoutToken: true,
      });
    },
    /** Switches coarsening mode (`auto` | `on` | `off`) and reloads the window. */
    setCoarsenMode: async (
      repoPath: string,
      mode: CoarsenMode,
      query = "",
      revision: string | null = null,
    ) => {
      if (!repoPath) return;
      if (coarsenModeFor(repoPath) === mode) return;
      await api.loadGraph(repoPath, query, revision, {
        coarsenMode: mode,
        expandedSpanIds: mode === "off" ? [] : expandedSpansFor(repoPath),
        withoutToken: true,
      });
    },
    /** Selects a drawn row, as a click on the graph does. Clears any pin. */
    selectCommit: (commit: VisualCommitRow, repoPath?: string) => select(commit, repoPath, false),
    /**
     * Reads the selected commit's details again (the details pane's Retry),
     * keeping the selection's pin: retrying is not choosing a commit.
     */
    retryDetails: (repoPath?: string) => {
      const path = repoPath ?? visiblePath;
      const cached = path ? cache.get(path) : undefined;
      const commit = cached?.selectedCommit ?? latestState?.selectedCommit ?? null;
      if (!commit) return Promise.resolve();
      const parentIndex = cached?.selectedCommit?.id === commit.id ? cached.selectedCommitParentIndex : null;
      return select(commit, repoPath, path !== null && pinned.get(path) === commit.id, parentIndex);
    },
    /**
     * Reloads the selected commit's details (file list and churn totals)
     * against the chosen 1-based merge parent index.
     */
    reloadDetailsForParent: async (
      commitId: string,
      parentIndex: number | null,
      repoPath?: string
    ) => {
      const path = repoPath ?? visiblePath;
      if (!path || !commitId) return;
      const normalized = parentIndex != null && parentIndex > 1 ? parentIndex : null;
      const cached = cache.get(path);
      if (cached && cached.selectedCommit?.id === commitId) {
        cached.selectedCommitParentIndex = normalized;
      }
      const token = generations.get(path) ?? 0;
      const seq = selectionSeq(path);
      await fetchDetails(path, token, commitId, seq, normalized);
    },
    /**
     * Selects a commit by id, whether or not the loaded rows draw it.
     *
     * A drawn commit is selected exactly as a click would. One the walk does
     * not reach (a reflog entry a reset or amend orphaned) gets a stand-in row
     * carrying only its id and `hint.summary`; its details are read like any
     * other, and a pruned object lands in the pane's error-and-Retry state.
     * `hint.pin` is for lists other than the graph: it keeps the selection
     * across a reload that stops drawing it (see `pinned`).
     */
    selectCommitById: async (
      commitId: string,
      hint: { summary?: string; pin?: boolean } = {},
      repoPath?: string
    ) => {
      if (!commitId) return;
      const path = repoPath ?? visiblePath;
      const rows = (path ? cache.get(path)?.rows : undefined) ?? latestState?.rows ?? [];
      const drawn = rows.find((r) => r.id === commitId);
      await select(drawn ?? offGraphRow(commitId, hint.summary ?? ""), repoPath, hint.pin === true);
    },
  };

  async function select(
    commit: VisualCommitRow,
    repoPath: string | undefined,
    pin: boolean,
    parentIndex: number | null = null
  ) {
    const path = repoPath ?? visiblePath;
    if (path) {
      if (pin) pinned.set(path, commit.id);
      else pinned.delete(path);
    }
    const normalizedParent = parentIndex != null && parentIndex > 1 ? parentIndex : null;
    // The status describes the selected commit, so it cannot outlive a
    // change of selection: only details already held for this commit keep
    // their verdict, anything else starts over (the fetch below says "loading").
    update((s) => ({
      ...s,
      selectedCommit: commit,
      ...(commit && s.selectedCommitDetails?.id === commit.id && normalizedParent === null
        ? {}
        : { selectedCommitDetailsStatus: "idle" as const, selectedCommitDetailsError: null }),
    }));
    if (path && visiblePath === path) {
      const cached = cache.get(path);
      if (cached) {
        cached.selectedCommit = commit;
        cached.selectedCommitParentIndex = normalizedParent;
      }
    }
    if (path && commit) {
      const token = generations.get(path) ?? 0;
      const seq = selectionSeq(path);
      await fetchDetails(path, token, commit.id, seq, normalizedParent);
    }
  }

  return { ...api, decodeCounters: (): GraphDecodeCounters => ({ ...decodeCounters }) };
}

/** Starts at the compact limit and follows the resource profile (`applyResourceBudgets`). */
export const graphStore = createGraphStore({ cacheLimit: COMPACT_BUDGETS.graph_cache_repositories });
