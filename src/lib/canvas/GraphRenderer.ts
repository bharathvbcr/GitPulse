// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { clamp01 } from "../motion/easing";
import { getBranchColor } from "./Palette";
import type { Appearance } from "../ui/color/derive";
import type { Density } from "../ui/appearance/density";
import { authorColor, authorIdentity } from "../authors/authorIdentity";
import {
  buildIncomingEdgeIndex,
  collectLongEdges,
  deepestChildTargetingRange,
  isLongConnection,
  connectionTargetIndex,
} from "./graphEdges";
import { collectLiveLanes, liveLanesByRow, maxOccupiedLane } from "./laneDisplay";
import type { CrossingEdge } from "../stores/graphStore";
import { getLaneSegmentTable, upperBound } from "../graph/binaryGraph";

export interface LaneConnection {
  from_lane: number;
  to_lane: number;
  to_row_offset: number;
  is_merge: boolean;
  color_index: number;
  /** True when the parent is outside the loaded window: the edge leaves the graph. */
  is_dangling?: boolean;
}

/**
 * Metadata carried by a virtualized summary row that collapses an unlabelled
 * linear commit chain. Mirrors Rust's `CollapsedLinearRun`.
 */
export interface CollapsedLinearRun {
  /** Total commits represented by this summary row (always >= 2). */
  count: number;
  /** Newest commit SHA in the collapsed run (matches `VisualCommitRow.id`). */
  start_id: string;
  /** Oldest commit SHA in the collapsed run. */
  end_id: string;
  /** Timestamp of the oldest commit in the collapsed run. */
  end_timestamp: number;
}

/** Which structural pattern Rust collapsed into a supernode row. */
export type SupernodeKind = "linear_run" | "merged_side_branch";

/**
 * Deterministic metadata attached by Rust's coarsening pass to a supernode row.
 * TypeScript never computes lane coordinates or span boundaries from this — it
 * only renders the pill on `row.lane` and sends `span_id` back to expand it.
 */
export interface SupernodeMetadata {
  span_id: string;
  commit_count: number;
  head_commit_id: string;
  tail_commit_id: string;
  kind: SupernodeKind;
}

export interface VisualCommitRow {
  id: string;
  parent_ids: string[];
  summary: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  lane: number;
  color_index: number;
  active_lanes: number[];
  active_lane_colors: number[];
  connections: LaneConnection[];
  is_merge: boolean;
  is_root: boolean;
  /**
   * True when the commit lies on the pinned mainline — the first-parent
   * chain of the default branch, which the solver keeps on column 0 in
   * palette colour 0 for the whole window. Optional because rows solved
   * before the flag existed (fixtures, older payloads) omit it.
   */
  is_mainline?: boolean;
  /**
   * Present only on virtualized summary rows representing a collapsed linear
   * chain of unlabelled commits. Omitted on normal commit rows.
   */
  collapsed_run?: CollapsedLinearRun;
  /**
   * Present when this row is a coarsened supernode representing multiple
   * collapsed commits. Absent on normal commit rows.
   */
  supernode?: SupernodeMetadata | null;
}

export interface GraphRenderConfig {
  rowHeight: number;
  laneWidth: number;
  nodeRadius: number;
  mergeNodeRadius: number;
  lineWidth: number;
  originX: number;
}

/**
 * Colours the graph borrows from the application theme.
 *
 * They are passed in rather than hard-coded because the node cutout has to be
 * the exact colour of the surface behind it — a fixed dark value paints black
 * discs over a light theme.
 */
export interface GraphTheme {
  background: string | null;
  /** Thin outline that separates a node from its own lane. */
  nodeStroke: string;
  /** Ring drawn around the selected commit. */
  selection: string;
  /** Ring drawn around the commit HEAD points at. */
  head: string;
  /** Hover feedback and de-emphasised marks. */
  muted: string;
  /** Appearance for contrast-tuned branch lane palette. */
  appearance?: Appearance;
  /** Resolved UI font stack from `--font-sans` / `--gp-font-ui`. */
  fontFamily?: string;
  /** Resolved monospace font stack from `--font-mono` / `--gp-font-mono`. */
  fontMono?: string;
  /** Primary commit summary & chip text colour (`--text-primary`). */
  textPrimary?: string;
  /** Surface fill for neutral chips (`--bg-surface`). */
  surface?: string;
  /** Hover fill for hovered commit rows (`--bg-surface-hover`). */
  surfaceHover?: string;
  /** Border stroke for neutral chips (`--border-subtle` / `--c-border`). */
  border?: string;
  /** Semantic role tones for conventional-commit, suspect, remote and tag chips. */
  ok?: string;
  warn?: string;
  danger?: string;
  info?: string;
}

export type DensityMode = "spacious" | "compact";

/**
 * `DensityMode` is the two-valued KEY of the row and graph tables below, which
 * many surfaces index. The user-facing preference has three steps (`Density`:
 * compact, comfortable, spacious, design language §7) and maps onto this key
 * with `rowDensity` (ui/appearance/density.ts): comfortable and spacious draw
 * the "spacious" tables, compact the "compact" ones.
 */
export type { Density } from "../ui/appearance/density";

export const DENSITY_CONFIGS: Record<DensityMode, GraphRenderConfig> = {
  spacious: {
    rowHeight: 36,
    laneWidth: 30,
    nodeRadius: 5,
    mergeNodeRadius: 6.5,
    lineWidth: 2.5,
    originX: 20,
  },
  compact: {
    rowHeight: 26,
    laneWidth: 18,
    nodeRadius: 3.5,
    mergeNodeRadius: 4.5,
    lineWidth: 2,
    originX: 14,
  },
};

/** Full 3-step graph geometry matching `Density` (`compact` / `comfortable` / `spacious`). */
export const GRAPH_DENSITY_CONFIGS: Record<Density, GraphRenderConfig> = {
  compact: DENSITY_CONFIGS.compact,
  comfortable: DENSITY_CONFIGS.spacious,
  spacious: {
    rowHeight: 42,
    laneWidth: 34,
    nodeRadius: 5.5,
    mergeNodeRadius: 7,
    lineWidth: 2.5,
    originX: 22,
  },
};

export const DEFAULT_CONFIG: GraphRenderConfig = DENSITY_CONFIGS.spacious;

const OPAQUE_FALLBACK_BACKGROUND = "#0d1117";

export const DEFAULT_THEME: GraphTheme = {
  background: OPAQUE_FALLBACK_BACKGROUND,
  nodeStroke: "#161b22",
  selection: "#58a6ff",
  head: "#f0f6fc",
  muted: "#8b949e",
};

/**
 * Reads the theme out of the stylesheet, so the graph follows the light/dark
 * switch without a second source of truth for the palette.
 */
function readBackground(read: (name: string, fallback: string) => string): string | null {
  const value = read("--bg-main", OPAQUE_FALLBACK_BACKGROUND);
  return value === "transparent" ? null : value;
}

export function themeFromCss(element?: Element | null): GraphTheme {
  if (typeof window === "undefined" || typeof getComputedStyle !== "function") {
    return { ...DEFAULT_THEME };
  }
  // The theme store toggles `light` on the document element, while callers
  // pass the canvas they paint on, so the class is looked up on both.
  const docRoot =
    element?.ownerDocument?.documentElement ??
    (typeof document !== "undefined" ? document.documentElement : null);
  const root = element ?? docRoot;
  if (!root) {
    return { ...DEFAULT_THEME };
  }
  const styles = getComputedStyle(root);
  const read = (name: string, fallback: string) => {
    const value = styles.getPropertyValue(name).trim();
    return value.length > 0 ? value : fallback;
  };
  const isLight =
    Boolean(root.classList?.contains("light")) || Boolean(docRoot?.classList?.contains("light"));
  const appearance: Appearance = isLight ? "light" : "dark";
  const fontFamily = read("--gp-font-ui", read("--font-sans", "ui-sans-serif, system-ui, -apple-system, sans-serif"));
  const fontMono = read(
    "--gp-font-mono",
    read("--font-mono", 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace'),
  );
  const readRgbVar = (name: string, fallback: string) => {
    const raw = styles.getPropertyValue(name).trim();
    return raw.length > 0 ? `rgb(${raw})` : fallback;
  };
  const head = read("--text-primary", DEFAULT_THEME.head);
  const nodeStroke = read("--bg-surface", DEFAULT_THEME.nodeStroke);
  return {
    // `transparent` is how the stylesheet says "the page shows through here",
    // which is the macOS glass case; every other value is a real colour.
    background: readBackground(read),
    nodeStroke,
    selection: read("--accent-color", DEFAULT_THEME.selection),
    head,
    muted: read("--text-muted", DEFAULT_THEME.muted),
    appearance,
    fontFamily,
    fontMono,
    textPrimary: head,
    surface: nodeStroke,
    surfaceHover: read("--bg-surface-hover", isLight ? "rgba(0,0,0,0.04)" : "rgba(255,255,255,0.05)"),
    border: readRgbVar("--c-border", isLight ? "rgb(208 215 222)" : "rgb(48 54 61)"),
    ok: readRgbVar("--c-ok", isLight ? "rgb(0 113 49)" : "rgb(103 210 131)"),
    warn: readRgbVar("--c-warn", isLight ? "rgb(126 84 0)" : "rgb(239 168 49)"),
    danger: readRgbVar("--c-danger", isLight ? "rgb(157 52 59)" : "rgb(255 148 149)"),
    info: readRgbVar("--c-info", isLight ? "rgb(0 100 149)" : "rgb(100 193 255)"),
  };
}

export interface RenderOptions {
  theme?: GraphTheme;
  /** Commit under the pointer, highlighted with a soft ring. */
  hoveredCommitId?: string | null;
  /** 0–1 fade for the hover ring. Omitted is fully visible. */
  hoverStrength?: number;
  /** 0–1 fade for the selection ring. Omitted is fully visible. */
  selectionStrength?: number;
  /** Commit HEAD resolves to, marked so "you are here" is visible in the lanes. */
  headCommitId?: string | null;
  /** CSS-pixel height of the canvas, used to cull off-screen edges. */
  viewportHeight?: number;
  /**
   * Draw only the hover/selection/HEAD rings, skipping lanes, connectors,
   * cutouts and node bodies. Used to overlay live emphasis on top of a
   * pre-rendered static layer (graphCache) without re-stroking the graph.
   */
  emphasisOnly?: boolean;
  /**
   * Draw author avatars in a dedicated column right of the lanes. The column
   * centre X is supplied by the caller (it owns gutter sizing) via
   * {@link RenderOptions.avatarX}; when either field is missing no avatars
   * are drawn. Avatars belong to the static layer: emphasis-only passes skip
   * them exactly like nodes.
   */
  showAvatars?: boolean;
  /** Canvas X of the avatar column centre; see {@link RenderOptions.showAvatars}. */
  avatarX?: number | null;
  /**
   * Profile picture for a row's author, when one has loaded. Returning null
   * keeps the initials disc, so the canvas never waits on the network.
   */
  avatarImageFor?: (row: VisualCommitRow) => CanvasImageSource | null;
  /**
   * Skip connectors whose span exceeds {@link LOOKBACK_ROWS} (they are owned
   * by the live overlay; see graphEdges.ts). The strip painter must set this:
   * a long connector baked into a tile is clipped mid-edge at the seam, which
   * is exactly the floating-fragment artifact this split exists to prevent.
   * Default false — direct renders draw every edge themselves.
   */
  skipLongConnectors?: boolean;
  /**
   * Crossing edges supplied by server-side viewport slicing (`cmd_get_commit_graph_slice`)
   * for edges whose child sits above `rowOffset` and whose target lands in or crosses
   * past the viewport.
   */
  crossingEdges?: readonly CrossingEdge[];
  /** Absolute row index corresponding to `rows[0]` (default 0 for full arrays). */
  rowOffset?: number;
  /** Total solved rows in the full graph window (defaults to `rowOffset + rows.length`). */
  totalRows?: number;
}

/** Outer radius of the hover/selection ring at a given animation strength. */
export function emphasisRingRadius(nodeRadius: number, strength = 1): number {
  return nodeRadius + 2 + 1.5 * clamp01(strength);
}

/**
 * Author-avatar geometry per density. Radii are CSS pixels; the avatar disc
 * carries the author's initial so dense graphs stay attributable at a glance.
 */
export interface AvatarStyle {
  radius: number;
  fontPx: number;
}

export const AVATAR_STYLES: Record<DensityMode, AvatarStyle> = {
  spacious: { radius: 8, fontPx: 9 },
  compact: { radius: 6, fontPx: 7 },
};

/** Extra hit slop around the avatar disc, matching the node's forgiveness. */
export const AVATAR_HIT_SLOP = 3;

/** How far a dangling edge protrudes below its commit, as a fraction of a row. */
const DANGLING_STUB_RATIO = 0.62;
/**
 * Cubic-Bézier control offset approximating a circular quarter arc
 * (4/3·(√2−1)): connector corners are true tight quarter-turns, so the
 * straight rails on either side stay straight to the edge of the turn.
 */
const QUARTER_ARC_K = 0.5522847498;
/**
 * Rows of lookback for edges that start above the viewport and cross into it.
 * Doubles as the OWNERSHIP BOUNDARY of the static strip cache: connectors
 * with a span at or under this many rows are baked into tiles (the primed
 * range covers them, so no seam can clip mid-edge); anything longer is drawn
 * whole by the live overlay ({@link GraphRenderer.drawLongConnectors}),
 * because priming tiles back past this bound would blow the canvas-height
 * budget and leave the edge's middle drawn by nobody.
 */
export const LOOKBACK_ROWS = 60;

/**
 * The row window a strip painter must hand render() so connectors crossing
 * the strip's top seam stay continuous: LOOKBACK_ROWS above the strip's own
 * first row, down to its last. Single owner of that arithmetic — the cache
 * delivers firstRow/rowCount, callers go through here, so a change to either
 * side of the contract fails loudly instead of leaving hairline gaps at seams.
 */
export function primedRowRange(
  stripFirstRow: number,
  stripRowCount: number,
  totalRows: number,
): { from: number; to: number } {
  return {
    from: Math.max(0, stripFirstRow - LOOKBACK_ROWS),
    to: Math.min(totalRows, stripFirstRow + Math.max(0, stripRowCount - 1)),
  };
}

/**
 * A pass-through vertical: one colour, one x. Lanes are stable columns, so
 * a run can only ever be a straight line; it breaks when the lane's colour
 * changes (a recycled column's next occupant) or its rows stop being
 * contiguous.
 */
interface LaneRun {
  colorIndex: number;
  x: number;
  yTop: number;
  yBottom: number;
}

const RUN_POOL_MAX = 256;

/*
 * Scratch structures for render(). render() is synchronous and single-threaded,
 * so one module-scope set serves every call; they are reset on entry and their
 * run objects recycled through a pool instead of being reallocated per frame.
 */
const scratchOpenRuns = new Map<number, LaneRun>();
const scratchRuns: LaneRun[] = [];
const scratchSeenLanes: number[] = [];
const runPool: LaneRun[] = [];

function resetLaneScratch(): void {
  scratchOpenRuns.clear();
  scratchRuns.length = 0;
  scratchSeenLanes.length = 0;
}

function acquireRun(colorIndex: number, x: number, top: number, bottom: number): LaneRun {
  const recycled = runPool.pop();
  if (recycled) {
    recycled.colorIndex = colorIndex;
    recycled.x = x;
    recycled.yTop = top;
    recycled.yBottom = bottom;
    return recycled;
  }
  return { colorIndex, x, yTop: top, yBottom: bottom };
}

function releaseLaneScratch(): void {
  // The two collections MUST be disjoint before pooling: render()'s final
  // flush moves still-open runs into scratchRuns; if they stayed in the map
  // as well, each was pooled twice and the second acquireRun() of a recycled
  // object silently re-pointed a lane that another run still referenced —
  // losing lanes on every subsequent paint. Draining the map here makes the
  // invariant structural rather than call-site discipline.
  for (const run of scratchOpenRuns.values()) scratchRuns.push(run);
  resetLaneScratch();
  for (const run of scratchRuns) {
    if (runPool.length < RUN_POOL_MAX) runPool.push(run);
  }
  scratchRuns.length = 0;
}

/** What a graph pointer probe landed on. */
export type GraphHitKind = "node" | "lane" | "connector" | "avatar";

/**
 * A typed pointer hit on the graph gutter.
 *
 * `row` is always the commit the hit ATTRIBUTES to: the row's own commit
 * for nodes and avatars, the nearest occupant for a pass-through lane, and
 * — for connector hits — the CHILD commit that owns the descent (the
 * branch's last commit), with the merge point it lands on in
 * `connectorTarget`.
 */
export interface GraphHit {
  kind: GraphHitKind;
  row: VisualCommitRow;
  connectorTarget: VisualCommitRow | null;
}

/**
 * Row indices per lane (rows whose own `lane` is that lane), ascending.
 * Memoized on payload array identity — payloads are immutable snapshots,
 * so identity is a sound cache key and dropping the array drops the index.
 */
const laneOccupancyCache = new WeakMap<object, Map<number, number[]>>();

function laneOccupancy(rows: readonly VisualCommitRow[]): Map<number, number[]> {
  const hit = laneOccupancyCache.get(rows as object);
  if (hit) return hit;
  const map = new Map<number, number[]>();
  for (let i = 0; i < rows.length; i++) {
    const lane = rows[i].lane;
    if (!Number.isFinite(lane)) continue;
    let list = map.get(lane);
    if (!list) {
      list = [];
      map.set(lane, list);
    }
    list.push(i);
  }
  laneOccupancyCache.set(rows as object, map);
  return map;
}

/**
 * In-flight closing connectors per lane: for each closing edge (a live,
 * non-merge connection whose child leaves its own column to arrive on the
 * parent's), the rows its descent crosses EXCLUSIVE of both endpoints —
 * `[child+1, parent-1]` — during which the child's column shows nothing but
 * the drawn line.
 *
 * This index exists because those rows have no occupancy entry at all:
 * `active_lanes` lists nodes and pending reservations, and the solver
 * deliberately does not reserve visual occupancy for a descent (the column
 * is allocation-reserved, not drawn-through by a pass-through). Before it,
 * hovering the middle of a closing connector reported "nothing here" for a
 * line plainly on screen — the documented tooltip gap. Spans on one lane
 * are disjoint for solver output (column exclusivity), so lookup is a
 * binary search; hostile overlapping payloads degrade to a bounded
 * backward scan, never a wrong answer.
 *
 * Memoized on payload array identity like every other per-payload index.
 */
interface ClosingSpans {
  starts: number[];
  ends: number[];
  child: number[];
}

const closingSpanCache = new WeakMap<object, Map<string, Map<number, ClosingSpans>>>();

function closingSpansByLane(
  rows: readonly VisualCommitRow[],
  totalRows?: number,
  rowOffset: number = 0,
): Map<number, ClosingSpans> {
  const effectiveTotalRows = totalRows ?? rowOffset + rows.length;
  const cacheKey = `${rowOffset}:${effectiveTotalRows}`;
  let byKey = closingSpanCache.get(rows as object);
  const hit = byKey?.get(cacheKey);
  if (hit) return hit;
  const map = new Map<number, ClosingSpans>();
  for (let i = 0; i < rows.length; i++) {
    const conns = rows[i].connections;
    if (!conns) continue;
    for (const conn of conns) {
      if (conn.is_dangling || conn.is_merge) continue;
      if (!Number.isFinite(conn.from_lane) || conn.from_lane < 0) continue;
      if (conn.from_lane === conn.to_lane) continue;
      const targetAbs = connectionTargetIndex(
        i + rowOffset,
        conn.to_row_offset,
        effectiveTotalRows,
      );
      if (targetAbs === null) continue;
      const targetLocal = targetAbs - rowOffset;
      if (targetLocal <= i + 1) continue;
      let spans = map.get(conn.from_lane);
      if (!spans) {
        spans = { starts: [], ends: [], child: [] };
        map.set(conn.from_lane, spans);
      }
      // Build order ascends in child row, so starts are non-decreasing and
      // binary search needs no sort.
      spans.starts.push(i + 1);
      spans.ends.push(targetLocal - 1);
      spans.child.push(i);
    }
  }
  if (!byKey) {
    byKey = new Map();
    closingSpanCache.set(rows as object, byKey);
  }
  byKey.set(cacheKey, map);
  return map;
}

/** The closing connector crossing `rowIdx` on `lane`, or null. */
function findClosingConnector(
  spansByLane: Map<number, ClosingSpans>,
  rowIdx: number,
  lane: number,
): { child: number; target: number } | null {
  const spans = spansByLane.get(lane);
  if (!spans || spans.starts.length === 0) return null;
  // Greatest start <= rowIdx.
  let lo = 0;
  let hi = spans.starts.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (spans.starts[mid] <= rowIdx) lo = mid + 1;
    else hi = mid;
  }
  // Solver spans on one lane are disjoint, so only the last-starting
  // candidate can cover rowIdx; the backward scan exists for hostile
  // overlapping payloads and is bounded by the lane's own list.
  for (let k = lo - 1; k >= 0; k--) {
    if (spans.ends[k] >= rowIdx) {
      return { child: spans.child[k], target: spans.ends[k] + 1 };
    }
  }
  return null;
}

/**
 * Nearest commit whose `lane` is `logical` (ties prefer the row below —
 * a pass-through's line leads down to its pending commit).
 *
 * Resolved through the memoized occupancy index in O(log n): a stable
 * column's reservation can legitimately span thousands of rows between two
 * commits of one branch, and the old distance-capped walk reported "no
 * occupant" past its cap — indistinguishable from an honest miss, so long
 * pass-throughs silently stopped being hoverable.
 */
function findLaneOccupant(
  rows: readonly VisualCommitRow[],
  fromIdx: number,
  logical: number,
): VisualCommitRow | null {
  const list = laneOccupancy(rows).get(logical);
  if (!list || list.length === 0) return null;
  let lo = 0;
  let hi = list.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (list[mid] < fromIdx) lo = mid + 1;
    else hi = mid;
  }
  const below = lo < list.length ? list[lo] : -1;
  const above = lo > 0 ? list[lo - 1] : -1;
  if (below < 0) return above < 0 ? null : rows[above];
  if (above < 0) return rows[below];
  return below - fromIdx <= fromIdx - above ? rows[below] : rows[above];
}

export class GraphRenderer {
  private config: GraphRenderConfig;
  /** Avatar disc metrics; follows the active density so compact rows shrink. */
  private avatarStyle: AvatarStyle = AVATAR_STYLES.spacious;

  constructor(config: Partial<GraphRenderConfig> = {}) {
    this.config = { ...DEFAULT_CONFIG, ...config };
  }

  public getConfig(): GraphRenderConfig {
    return { ...this.config };
  }

  public setDensity(mode: DensityMode): void {
    this.config = { ...this.config, ...DENSITY_CONFIGS[mode] };
    this.avatarStyle = AVATAR_STYLES[mode];
  }

  public setGlobalDensity(density: Density): void {
    this.config = { ...this.config, ...GRAPH_DENSITY_CONFIGS[density] };
    this.avatarStyle = density === "compact" ? AVATAR_STYLES.compact : AVATAR_STYLES.spacious;
  }

  /** The avatar metrics matching the current density (exposed for hit-testing parity). */
  public getAvatarStyle(): AvatarStyle {
    return { ...this.avatarStyle };
  }


  /**
   * Computes the Y-coordinate on the canvas for a given row index.
   *
   * Single owner of row arithmetic: render(), dangling stubs, avatars and
   * hit-testing all resolve coordinates through here. The old dual-mode
   * (absolute/relative) branch was unreachable for every real caller — both
   * modes coincide or absolute always won — and keeping it invited drift
   * between paint and hit-testing.
   */
  public getRowY(rowIdx: number, scrollOffset: number = 0): number {
    const { rowHeight } = this.config;
    return rowIdx * rowHeight + rowHeight / 2 - scrollOffset;
  }

  /**
   * Canvas X of a solver lane. Lanes are stable columns for a branch's
   * whole lifetime, so this mapping holds on every row — there is no
   * per-row repacking that could make a lane's x depend on its neighbours.
   */
  public getLaneX(lane: number): number {
    const { originX, laneWidth } = this.config;
    return originX + lane * laneWidth;
  }

  /**
   * Canvas X of a lane on a given row. Identical to {@link getLaneX} —
   * kept so callers written against the row-dependent era keep working,
   * and as the single place to say why the row no longer matters.
   */
  public laneXForRow(_row: VisualCommitRow, logicalLane: number): number {
    return this.getLaneX(logicalLane);
  }

  /**
   * Row-index → canvas-y closure shared by every painter and by
   * getCommitAtPoint, so the cached static layer, live overlay and hit test
   * can never disagree about where a row sits.
   */
  private yForRow(scrollOffset: number): (r: number) => number {
    return (r: number) => this.getRowY(r, scrollOffset);
  }

  /**
   * The commit whose node, branch lane, connector, or author avatar covers
   * a canvas point, or null. Compatibility wrapper over
   * {@link getGraphHitAtPoint}: callers that only need the attributed
   * commit keep their one-value contract.
   */
  public getCommitAtPoint(
    x: number,
    y: number,
    rows: VisualCommitRow[],
    startIndex: number,
    endIndex: number,
    scrollOffset: number = 0,
    avatarX: number | null = null,
  ): VisualCommitRow | null {
    return (
      this.getGraphHitAtPoint(x, y, rows, startIndex, endIndex, scrollOffset, avatarX)?.row ??
      null
    );
  }

  /**
   * Typed pointer hit on the graph gutter, or null.
   *
   * Nodes are tiny; the coloured lane through the row is what people
   * actually hover. In priority order a probe resolves to: the row's own
   * node column; a pass-through lane's nearest occupant; an in-flight
   * closing connector (attributed to the CHILD commit whose branch the
   * descent belongs to, with the merge point in `connectorTarget`); the
   * author avatar column when `avatarX` is supplied. Occupancy always
   * outranks a connector claim — on solver output the two can never
   * coincide (column exclusivity), so the ordering only disciplines
   * hostile payloads.
   */
  public getGraphHitAtPoint(
    x: number,
    y: number,
    rows: VisualCommitRow[],
    startIndex: number,
    endIndex: number,
    scrollOffset: number = 0,
    avatarX: number | null = null,
    rowOffset: number = 0,
    crossingEdges?: readonly CrossingEdge[],
    totalRows?: number,
  ): GraphHit | null {
    const { nodeRadius, mergeNodeRadius, rowHeight, lineWidth, originX, laneWidth } =
      this.config;
    if (!rows || rows.length === 0 || rowHeight <= 0) return null;
    if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
    const avatarCenterX =
      avatarX !== null && Number.isFinite(avatarX) ? avatarX : null;
    const avatar = avatarCenterX === null ? null : this.avatarStyle;
    const lo = Math.max(rowOffset, startIndex);
    const limit = Math.min(rowOffset + rows.length, Math.max(endIndex, startIndex));
    const idx = Math.floor((y + scrollOffset) / rowHeight);
    const localIdx = idx - rowOffset;
    if (!Number.isFinite(idx) || idx < lo || idx >= limit || localIdx < 0 || localIdx >= rows.length) {
      return null;
    }

    const row = rows[localIdx];
    const live = liveLanesByRow(rows)[localIdx] ?? collectLiveLanes(row);
    const pill = this.supernodePillMetrics(row);
    const slop = Math.max(
      (row.is_merge ? mergeNodeRadius : nodeRadius) + 4,
      lineWidth / 2 + 4,
    );
    const nodeHalfX = pill ? Math.max(slop, pill.width / 2 + 3) : slop;
    const nodeX = this.getLaneX(row.lane);
    if (Math.abs(x - nodeX) <= nodeHalfX) {
      return { kind: "node", row, connectorTarget: null };
    }

    for (const logical of live) {
      if (logical === row.lane) continue;
      const laneX = this.getLaneX(logical);
      if (Math.abs(x - laneX) > slop) continue;
      const occupant = findLaneOccupant(rows, localIdx, logical);
      if (occupant) return { kind: "lane", row: occupant, connectorTarget: null };
    }

    // Closing connectors in flight: the pointer lane is derived from x
    // (those columns have no occupancy entry to iterate).
    if (laneWidth > 0) {
      const probeLane = Math.round((x - originX) / laneWidth);
      if (
        Number.isFinite(probeLane) &&
        probeLane >= 0 &&
        Math.abs(x - this.getLaneX(probeLane)) <= slop
      ) {
        const inFlight = findClosingConnector(
          closingSpansByLane(rows, totalRows, rowOffset),
          localIdx,
          probeLane,
        );
        if (inFlight && inFlight.child >= 0 && inFlight.child < rows.length) {
          return {
            kind: "connector",
            row: rows[inFlight.child],
            connectorTarget:
              inFlight.target >= 0 && inFlight.target < rows.length
                ? rows[inFlight.target]
                : null,
          };
        }
        if (crossingEdges && crossingEdges.length > 0) {
          const sliceEnd = rowOffset + rows.length;
          for (const ce of crossingEdges) {
            if (ce.is_merge) continue;
            if (ce.from_lane !== probeLane || ce.from_lane === ce.to_lane) continue;
            if (ce.child_row < rowOffset || ce.child_row >= sliceEnd) continue;
            if (idx > ce.child_row && idx < ce.target_row) {
              const childLocal = ce.child_row - rowOffset;
              const targetLocal = ce.target_row - rowOffset;
              return {
                kind: "connector",
                row: rows[childLocal],
                connectorTarget:
                  targetLocal >= 0 && targetLocal < rows.length
                    ? rows[targetLocal]
                    : null,
              };
            }
          }
        }
      }
    }

    if (avatarCenterX !== null && avatar) {
      const ar = avatar.radius + AVATAR_HIT_SLOP;
      if (Math.abs(x - avatarCenterX) <= ar) {
        return { kind: "avatar", row, connectorTarget: null };
      }
    }
    return null;
  }

  /**
   * The canvas width this graph needs, so the gutter can be sized to the
   * history instead of clipping deep branches at a fixed width. Width is the
   * highest occupied column ({@link maxOccupiedLane}); the solver's interval
   * allocation keeps that equal to peak concurrent occupancy, so transient
   * holes never cost extra width beyond what the history genuinely needs.
   */
  public measureWidth(rows: VisualCommitRow[], knownMaxLane?: number): number {
    const { originX, laneWidth, nodeRadius } = this.config;
    const maxLane = Math.max(maxOccupiedLane(rows), knownMaxLane ?? 0);
    let maxRightExtent = nodeRadius;
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i];
      if (!row.supernode || row.lane !== maxLane) continue;
      const pill = this.supernodePillMetrics(row);
      if (pill && pill.width / 2 > maxRightExtent) {
        maxRightExtent = pill.width / 2;
      }
    }
    return originX + maxLane * laneWidth + maxRightExtent + originX;
  }

  /**
   * Visual metrics for a supernode badge pill, derived purely from the row's
   * `supernode.commit_count` and active density config. Returns null for
   * normal commits. Never computes lane coordinates.
   */
  private supernodePillMetrics(
    row: VisualCommitRow,
  ): { label: string; width: number; height: number; radius: number; fontPx: number } | null {
    if (!row.supernode) return null;
    const count = Math.max(1, Math.floor(row.supernode.commit_count));
    const label = `+${count}`;
    const compact = this.config.rowHeight <= 28;
    const fontPx = compact ? 8 : 9;
    const height = compact ? 13 : 16;
    const charWidth = compact ? 4.8 : 5.6;
    const width = Math.max(height + 4, Math.ceil(label.length * charWidth + (compact ? 7 : 9)));
    return { label, width, height, radius: height / 2, fontPx };
  }

  /** Traces a rounded-rectangle pill path centered at `(x, y)`. */
  private tracePillPath(
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    width: number,
    height: number,
    radius: number,
  ): void {
    const left = x - width / 2;
    const top = y - height / 2;
    const right = left + width;
    const bottom = top + height;
    const r = Math.min(radius, width / 2, height / 2);
    ctx.beginPath();
    ctx.moveTo(left + r, top);
    ctx.lineTo(right - r, top);
    ctx.arcTo(right, top, right, top + r, r);
    ctx.lineTo(right, bottom - r);
    ctx.arcTo(right, bottom, right - r, bottom, r);
    ctx.lineTo(left + r, bottom);
    ctx.arcTo(left, bottom, left, bottom - r, r);
    ctx.lineTo(left, top + r);
    ctx.arcTo(left, top, left + r, top, r);
    ctx.closePath();
  }


  public render(
    ctx: CanvasRenderingContext2D,
    rows: VisualCommitRow[],
    startIndex: number,
    endIndex: number,
    scrollOffset: number = 0,
    selectedCommitId?: string,
    optionsOrHeadId?: RenderOptions | string | null,
    hoveredCommitId?: string | null
  ) {
    const { rowHeight, nodeRadius, mergeNodeRadius, lineWidth } = this.config;
    let options: RenderOptions = {};
    if (typeof optionsOrHeadId === "string" || optionsOrHeadId === null) {
      options = {
        headCommitId: optionsOrHeadId,
        hoveredCommitId: hoveredCommitId ?? null,
      };
    } else if (optionsOrHeadId) {
      options = optionsOrHeadId;
    }
    const theme = options.theme ?? DEFAULT_THEME;

    resetLaneScratch();

    if (!rows || rows.length === 0) return;

    ctx.save();
    try {
      ctx.lineWidth = lineWidth;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.imageSmoothingEnabled = true;

    // Row arithmetic resolves through the shared yForRow closure; every
    // painter and the hit test see identical coordinates by construction.
    const calcY = this.yForRow(scrollOffset);

    const viewportHeight = options.viewportHeight ?? this.canvasHeight(ctx);
    // The connector loop runs five rows past endIndex so partially-scrolled
    // bottom rows render; the exact-extension query below MUST use that same
    // bound, or an edge landing inside the fudge band loses its upper segment
    // whenever its child sits beyond the fixed lookback.
    //
    // When this pass owns long connectors (any direct render), the window
    // also extends EXACTLY to the deepest child that targets a rendered row,
    // so an edge of any span draws whole from its own child row — there is
    // no scan cap left to silently drop history behind.
    //
    // Strip painters pass skipLongConnectors and hand us their PRIMED range:
    // primedRowRange owns the seam arithmetic, so this pass trusts the given
    // bounds verbatim. Extending further here would stack a second lookback
    // on top of the painter's and turn a priming regression into silent
    // over-draw instead of a caught failure.
    const rowOffset = options.rowOffset ?? 0;
    const sliceEnd = rowOffset + rows.length;
    const totalRows = options.totalRows ?? sliceEnd;
    const renderEnd = Math.min(sliceEnd, endIndex + 5);
    let renderStart = Math.max(rowOffset, startIndex);
    if (!options.skipLongConnectors && rowOffset === 0) {
      // Deepest child whose edge LANDS in the window…
      let deepest = deepestChildTargetingRange(
        buildIncomingEdgeIndex(rows),
        startIndex,
        renderEnd,
      );
      // …and children of long edges whose spans CROSS the window without
      // landing in it: their strokes are this pass's responsibility too,
      // and only reaching back to the child row draws them whole.
      for (const e of collectLongEdges(rows, LOOKBACK_ROWS, totalRows, rowOffset)) {
        if (e.child < startIndex && e.target >= renderEnd && e.child < deepest) {
          deepest = e.child;
        }
      }
      renderStart = Math.min(Math.max(0, startIndex - LOOKBACK_ROWS), deepest);
    } else if (!options.skipLongConnectors) {
      renderStart = Math.max(rowOffset, startIndex - LOOKBACK_ROWS);
    }

    // 1. Pass-through lanes, drawn as one straight vertical per unbroken run.
    //
    // Stroking a separate segment per row leaves a visible seam at every row
    // boundary once the line has any transparency or antialiasing, and costs
    // a path per row per lane. Lanes are stable columns, so a run only ever
    // extends downward at one x; it breaks when the lane's colour changes (a
    // recycled column's next occupant) or its rows stop being contiguous.
    if (!options.emphasisOnly) {
      const segTable = getLaneSegmentTable(rows);
      if (segTable !== null) {
        const localStart = Math.max(0, startIndex - rowOffset);
        const localEnd = Math.min(renderEnd - rowOffset, rows.length);
        const endSeg = upperBound(segTable.startRow, localEnd);
        for (let s = endSeg - 1; s >= 0; s--) {
          if (segTable.prefixMaxEnd[s] <= localStart) break;
          const segEnd = segTable.endRowExcl[s];
          if (segEnd <= localStart) continue;
          const clampedStart = Math.max(localStart, segTable.startRow[s]);
          const clampedEnd = Math.min(localEnd, segEnd, rows.length);
          const lane = segTable.column[s];
          const colorIndex = segTable.color[s];
          const x = this.getLaneX(lane);
          let runStart = -1;
          for (let localI = clampedStart; localI < clampedEnd; localI++) {
            if (segTable.laneOfRow(localI) === lane) {
              if (runStart !== -1) {
                scratchRuns.push(
                  acquireRun(
                    colorIndex,
                    x,
                    calcY(runStart + rowOffset) - rowHeight / 2,
                    calcY(localI - 1 + rowOffset) + rowHeight / 2,
                  ),
                );
                runStart = -1;
              }
            } else if (runStart === -1) {
              runStart = localI;
            }
          }
          if (runStart !== -1) {
            scratchRuns.push(
              acquireRun(
                colorIndex,
                x,
                calcY(runStart + rowOffset) - rowHeight / 2,
                calcY(clampedEnd - 1 + rowOffset) + rowHeight / 2,
              ),
            );
          }
        }
      } else {
        for (let i = Math.max(rowOffset, startIndex); i < renderEnd && i < sliceEnd; i++) {
          const row = rows[i - rowOffset];
          if (!row) continue;
          const yCenter = calcY(i);
          const yTop = yCenter - rowHeight / 2;
          const yBottom = yCenter + rowHeight / 2;
          scratchSeenLanes.length = 0;

          for (let l = 0; l < row.active_lanes.length; l++) {
            const lane = row.active_lanes[l];
            if (lane === row.lane) continue;
            if (!scratchSeenLanes.includes(lane)) scratchSeenLanes.push(lane);
            const colorIndex = row.active_lane_colors[l] ?? lane;
            const open = scratchOpenRuns.get(lane);
            if (
              open &&
              open.colorIndex === colorIndex &&
              Math.abs(open.yBottom - yTop) < 0.5
            ) {
              open.yBottom = yBottom;
            } else {
              if (open) scratchRuns.push(open);
              scratchOpenRuns.set(lane, acquireRun(colorIndex, this.getLaneX(lane), yTop, yBottom));
            }
          }
          for (const [lane, run] of scratchOpenRuns) {
            if (!scratchSeenLanes.includes(lane)) {
              scratchRuns.push(run);
              scratchOpenRuns.delete(lane);
            }
          }
        }
        // Flush surviving runs and drain the map in the same pass: leaving
        // entries here made releaseLaneScratch pool each of them twice, which
        // aliased two lanes onto one recycled object on the next paint.
        for (const [lane, run] of scratchOpenRuns) {
          scratchRuns.push(run);
          scratchOpenRuns.delete(lane);
        }
      }

      const appearance = theme.appearance ?? "dark";
      for (const run of scratchRuns) {
        ctx.strokeStyle = getBranchColor(run.colorIndex, appearance);
        ctx.beginPath();
        ctx.moveTo(run.x, run.yTop);
        ctx.lineTo(run.x, run.yBottom);
        ctx.stroke();
      }
    }

    // 2. Connectors: a vertical run with one rounded corner, not an S over the
    //    whole span. The corner sits at the end that owns the lane change — a
    //    merged-in branch peels away just under its merge commit, and a lane
    //    that closes stays straight until it arrives at its parent — which is
    //    what makes a dense graph readable rather than a bundle of diagonals.
    if (!options.emphasisOnly) {
      // Crossing edges supplied by server-side viewport slicing: during static
      // strip passes only draw edges whose child row sits strictly above
      // `rowOffset`, since short bottom-exiting edges starting inside the slice
      // are already drawn by the per-row loop below (and long ones are owned by
      // drawLongConnectors).
      if (options.crossingEdges && options.crossingEdges.length > 0) {
        const appearance = theme.appearance ?? "dark";
        for (const edge of options.crossingEdges) {
          if (edge.child_row >= rowOffset) continue;
          if (edge.target_row < startIndex) continue;
          const yFrom = calcY(edge.child_row);
          const yTo = calcY(edge.target_row);
          if (
            Math.max(yFrom, yTo) < -rowHeight ||
            Math.min(yFrom, yTo) > viewportHeight + rowHeight
          ) {
            continue;
          }
          ctx.strokeStyle = getBranchColor(edge.color_index, appearance);
          ctx.beginPath();
          this.strokeConnector(
            ctx,
            this.getLaneX(edge.from_lane),
            yFrom,
            this.getLaneX(edge.to_lane),
            yTo,
            edge.is_merge,
          );
          ctx.stroke();
        }
      }

      for (let i = renderStart; i < renderEnd && i < sliceEnd; i++) {
        const row = rows[i - rowOffset];
        if (!row) continue;
        const yFrom = calcY(i);

        for (const conn of row.connections) {
          if (conn.is_dangling) {
            // Dangling parents draw as fade stubs in the live overlay
            // (drawDanglingStubs), never here: baked into strip tiles the
            // translucent geometry would clip at every strip edge and show
            // alpha seams. See paintGraphFrame for the frame composition.
            continue;
          }
          if (options.skipLongConnectors && isLongConnection(conn, LOOKBACK_ROWS)) {
            // Owned by drawLongConnectors: baking a span longer than the
            // primed lookback into a tile guarantees a mid-edge seam clip.
            continue;
          }

          const targetRowIdx = connectionTargetIndex(i, conn.to_row_offset, totalRows);
          if (targetRowIdx === null) continue;

          const yTo = calcY(targetRowIdx);
          const fromLane = Number.isFinite(conn.from_lane) ? conn.from_lane : row.lane;
          if (!Number.isFinite(fromLane) || !Number.isFinite(conn.to_lane)) continue;

          if (Math.max(yFrom, yTo) < -rowHeight || Math.min(yFrom, yTo) > viewportHeight + rowHeight) {
            continue;
          }

          ctx.strokeStyle = getBranchColor(conn.color_index, theme.appearance ?? "dark");
          ctx.beginPath();
          this.strokeConnector(
            ctx,
            this.getLaneX(fromLane),
            yFrom,
            this.getLaneX(conn.to_lane),
            yTo,
            conn.is_merge,
          );
          ctx.stroke();
        }
      }
    }

    // 3. Nodes.
    for (let i = Math.max(rowOffset, startIndex); i < renderEnd && i < sliceEnd; i++) {
      const row = rows[i - rowOffset];
      if (!row) continue;
      const y = calcY(i);
      if (y < -rowHeight || y > viewportHeight + rowHeight) continue;
      const isSelected = selectedCommitId === row.id;
      const isHead = options.headCommitId === row.id;
      const isHovered = options.hoveredCommitId === row.id;
      if (options.emphasisOnly && !isSelected && !isHead && !isHovered) continue;
      const x = this.getLaneX(row.lane);
      const color = getBranchColor(row.color_index, theme.appearance ?? "dark");
      const r = row.is_merge ? mergeNodeRadius : nodeRadius;
      const pill = this.supernodePillMetrics(row);
      const hoverStrength = clamp01(options.hoverStrength ?? 1);
      const selectionStrength = clamp01(options.selectionStrength ?? 1);

      // Cutout so lanes passing behind the node or pill do not touch it.
      // Skipped in emphasis-only mode: punching a hole here would erase the static layer.
      if (!options.emphasisOnly) {
        if (pill) {
          this.paintSupernodeCutout(ctx, x, y, pill.width, pill.height, pill.radius, theme);
        } else {
          this.paintNodeCutout(ctx, x, y, r, theme);
        }
      }

      if (isHovered && !isSelected && hoverStrength > 0) {
        const previousAlpha = ctx.globalAlpha ?? 1;
        ctx.globalAlpha = previousAlpha * hoverStrength;
        ctx.strokeStyle = theme.muted;
        ctx.lineWidth = 1;
        if (pill) {
          const pad = 2 + 1.5 * hoverStrength;
          this.tracePillPath(ctx, x, y, pill.width + pad * 2, pill.height + pad * 2, pill.radius + pad);
        } else {
          ctx.beginPath();
          ctx.arc(x, y, emphasisRingRadius(r, hoverStrength), 0, Math.PI * 2);
        }
        ctx.stroke();
        ctx.globalAlpha = previousAlpha;
      }

      if (isSelected && selectionStrength > 0) {
        ctx.strokeStyle = theme.selection;
        ctx.lineWidth = 1 + selectionStrength;
        if (pill) {
          const pad = 2 + 1.5 * selectionStrength;
          this.tracePillPath(ctx, x, y, pill.width + pad * 2, pill.height + pad * 2, pill.radius + pad);
        } else {
          ctx.beginPath();
          ctx.arc(x, y, emphasisRingRadius(r, selectionStrength), 0, Math.PI * 2);
        }
        ctx.stroke();
      }

      // HEAD is marked in the lanes as well as in the ref chips: the chip says
      // which branch, the ring says which row your working tree is on.
      if (isHead) {
        ctx.strokeStyle = theme.head;
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        ctx.arc(x, y, r + (isSelected ? 6 : 5.5), 0, Math.PI * 2);
        ctx.stroke();
      }

      if (options.emphasisOnly) continue;

      if (pill) {
        this.paintSupernodePill(ctx, x, y, pill, color, theme);
      } else {
        this.paintNodeBodyAndMarks(ctx, row, x, y, color, theme);
      }
    }
    // 4. Author avatars. A dedicated column right of the lanes: the caller
    //    owns its X (it sizes the gutter), rows align by node Y, so authorship
    //    stays attributable without ever colliding with dense lane traffic.
    //    Static-layer only — emphasis passes must not stamp avatars over
    //    blitted strips.
    if (!options.emphasisOnly && options.showAvatars && options.avatarX !== null && options.avatarX !== undefined) {
      const avatarX = options.avatarX;
      if (Number.isFinite(avatarX)) {
        for (let i = Math.max(rowOffset, startIndex); i < renderEnd && i < sliceEnd; i++) {
          const row = rows[i - rowOffset];
          if (!row) continue;
          const y = calcY(i);
          if (y < -rowHeight || y > viewportHeight + rowHeight) continue;
          this.drawAuthorAvatar(ctx, avatarX, y, this.avatarStyle.radius, this.avatarStyle.fontPx, theme, row, options.avatarImageFor?.(row) ?? null);
        }
      }
    }
  } finally {
    ctx.restore();
    releaseLaneScratch();
  }
}

  /**
   * Draws the fading stubs for commits whose parent lies outside the loaded
   * window — the one owner of stub geometry, so the cached static layer and
   * this overlay cannot drift (render() itself skips dangling connections).
   *
   * Stubs are translucent on purpose; rasterized into per-strip tiles they
   * would clip mid-fade at every strip boundary and leave alpha seams where
   * tiles meet. Drawn here they land whole, uncropped, on the single visible
   * surface, between the strip blits and the emphasis rings.
   */
  public drawDanglingStubs(
    ctx: CanvasRenderingContext2D,
    rows: VisualCommitRow[],
    startIndex: number,
    endIndex: number,
    scrollOffset: number = 0,
    viewportHeight?: number,
    rowOffset: number = 0,
    appearance: Appearance = "dark",
  ): void {
    if (!rows || rows.length === 0) return;
    const { rowHeight } = this.config;
    const viewHeight = viewportHeight ?? this.canvasHeight(ctx);
    const calcY = this.yForRow(scrollOffset);
    const sliceEnd = rowOffset + rows.length;

    ctx.save();
    ctx.lineWidth = this.config.lineWidth;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    try {
      for (let i = Math.max(rowOffset, startIndex); i < endIndex && i < sliceEnd; i++) {
        const row = rows[i - rowOffset];
        if (!row) continue;
        if (!row.connections.some((conn) => conn.is_dangling)) continue;
        const yFrom = calcY(i);
        // Same cull band as every other row-anchored mark.
        if (yFrom < -rowHeight || yFrom > viewHeight + rowHeight) continue;
        for (const conn of row.connections) {
          if (!conn.is_dangling) continue;
          const fromLane = Number.isFinite(conn.from_lane) ? conn.from_lane : row.lane;
          // A live straight-down edge on the same lane (a promoted
          // continuation after a window-cut first parent) fully covers the
          // stub: translucent geometry over a solid line conveys nothing
          // and muddies the lane. Covered stubs are skipped; a stub beside
          // a departing close still draws — it marks the missing parent.
          const covered = row.connections.some(
            (other) =>
              !other.is_dangling &&
              other.from_lane === fromLane &&
              other.to_lane === fromLane,
          );
          if (covered) continue;
          this.strokeDanglingStub(
            ctx,
            this.laneXForRow(row, fromLane),
            yFrom,
            rowHeight,
            conn.color_index,
            appearance,
          );
        }
      }
    } finally {
      ctx.restore();
    }
  }

  /**
   * One stub: a two-segment fade out of the commit's underside — solid near
   * the commit, a whisper at the tip — restored to the caller's alpha so no
   * later mark inherits the fade.
   */
  private strokeDanglingStub(
    ctx: CanvasRenderingContext2D,
    xFrom: number,
    yFrom: number,
    rowHeight: number,
    colorIndex: number,
    appearance: Appearance,
  ): void {
    const previousAlpha = ctx.globalAlpha ?? 1;
    ctx.strokeStyle = getBranchColor(colorIndex, appearance);
    ctx.globalAlpha = previousAlpha * 0.55;
    ctx.beginPath();
    ctx.moveTo(xFrom, yFrom);
    ctx.lineTo(xFrom, yFrom + rowHeight * DANGLING_STUB_RATIO * 0.6);
    ctx.stroke();
    ctx.globalAlpha = previousAlpha * 0.22;
    ctx.beginPath();
    ctx.moveTo(xFrom, yFrom + rowHeight * DANGLING_STUB_RATIO * 0.6);
    ctx.lineTo(xFrom, yFrom + rowHeight * DANGLING_STUB_RATIO);
    ctx.stroke();
    ctx.globalAlpha = previousAlpha;
  }

  /**
   * One author avatar: a hue-coded disc carrying the author's initials, ringed
   * so it separates from the background in either theme. Identity resolution
   * (hash, hue, initials) is owned by authors/authorIdentity — the renderer
   * only places pixels, so canvas avatars can never drift from their DOM
   * counterparts.
   */
  private drawAuthorAvatar(
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    radius: number,
    fontPx: number,
    theme: GraphTheme,
    row: VisualCommitRow,
    image: CanvasImageSource | null = null,
  ): void {
    const identity = authorIdentity(row.author_name, row.author_email);
    ctx.save();
    try {
      // Ring first: keeps the disc legible over same-hue lane lines beneath.
      ctx.strokeStyle = theme.nodeStroke;
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.arc(x, y, radius + 1.25, 0, Math.PI * 2);
      ctx.stroke();

      if (image !== null) {
        // Profile picture clipped to the disc; it replaces the initials fill.
        ctx.save();
        ctx.beginPath();
        ctx.arc(x, y, radius, 0, Math.PI * 2);
        ctx.clip();
        ctx.drawImage(image, x - radius, y - radius, radius * 2, radius * 2);
        ctx.restore();
        return;
      }

      ctx.fillStyle = authorColor(identity.hue);
      ctx.beginPath();
      ctx.arc(x, y, radius, 0, Math.PI * 2);
      ctx.fill();

      if (radius >= 5 && identity.initials) {
        ctx.fillStyle = "#ffffff";
        const family = theme.fontFamily ?? "ui-sans-serif, system-ui, -apple-system, sans-serif";
        ctx.font = `700 ${fontPx}px ${family}`;
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText(identity.initials, x, y + fontPx * 0.05);
      }
    } finally {
      ctx.restore();
    }
  }

  /**
   * Punch a hole in what has already been drawn.
   *
   * On an opaque surface that is a disc in the colour behind the graph. On a
   * transparent one the same disc would be a visible blob, so the hole is cut
   * with `destination-out`, which erases rather than paints. Both leave the
   * surface behind showing through; only one of them can do it over glass.
   */
  private knockOut(ctx: CanvasRenderingContext2D, theme: GraphTheme, cut: () => void): void {
    if (theme.background !== null) {
      ctx.fillStyle = theme.background;
      cut();
      return;
    }
    const previous = ctx.globalCompositeOperation;
    ctx.globalCompositeOperation = "destination-out";
    // Any opaque colour erases; only the alpha channel is consulted.
    ctx.fillStyle = "#000";
    cut();
    ctx.globalCompositeOperation = previous;
  }

  /** The capsule punched under a supernode badge pill so lanes do not touch it. */
  private paintSupernodeCutout(
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    width: number,
    height: number,
    radius: number,
    theme: GraphTheme,
  ): void {
    this.knockOut(ctx, theme, () => {
      this.tracePillPath(ctx, x, y, width + 4, height + 4, radius + 2);
      ctx.fill();
    });
  }

  /**
   * Compact badge pill for a coarsened supernode row, painted directly on the
   * Rust-assigned `row.lane`. Restores lineWidth on exit.
   */
  private paintSupernodePill(
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    pill: { label: string; width: number; height: number; radius: number; fontPx: number },
    color: string,
    theme: GraphTheme,
  ): void {
    const { lineWidth } = this.config;
    ctx.save();
    try {
      // Opaque surface fill keeps the pill legible over adjacent lanes.
      ctx.fillStyle = theme.nodeStroke;
      this.tracePillPath(ctx, x, y, pill.width, pill.height, pill.radius);
      ctx.fill();

      // Subtle branch-colour tint over the pill body.
      const prevAlpha = ctx.globalAlpha ?? 1;
      ctx.globalAlpha = prevAlpha * 0.22;
      ctx.fillStyle = color;
      this.tracePillPath(ctx, x, y, pill.width, pill.height, pill.radius);
      ctx.fill();
      ctx.globalAlpha = prevAlpha;

      // Crisp branch-colour outline.
      ctx.strokeStyle = color;
      ctx.lineWidth = 1.4;
      this.tracePillPath(ctx, x, y, pill.width, pill.height, pill.radius);
      ctx.stroke();

      // Compact "+N" count label centered inside the pill.
      ctx.fillStyle = color;
      const family = theme.fontFamily ?? "ui-sans-serif, system-ui, -apple-system, sans-serif";
      ctx.font = `700 ${pill.fontPx}px ${family}`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(pill.label, x, y + pill.fontPx * 0.05);
    } finally {
      ctx.restore();
      ctx.lineWidth = lineWidth;
    }
  }

  /** The disc punched under a node so lanes do not touch it. */
  private paintNodeCutout(
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    r: number,
    theme: GraphTheme,
  ): void {
    this.knockOut(ctx, theme, () => {
      ctx.beginPath();
      ctx.arc(x, y, r + 2.5, 0, Math.PI * 2);
      ctx.fill();
    });
  }

  /**
   * Node body and shape marks (hollow merge / ringed root), shared by the
   * render loop and the long-connector repair pass so both produce
   * pixel-identical nodes. Restores the configured line width on exit.
   */
  private paintNodeBodyAndMarks(
    ctx: CanvasRenderingContext2D,
    row: VisualCommitRow,
    x: number,
    y: number,
    color: string,
    theme: GraphTheme,
  ): void {
    const { nodeRadius, mergeNodeRadius, lineWidth } = this.config;
    const r = row.is_merge ? mergeNodeRadius : nodeRadius;
    ctx.fillStyle = color;
    ctx.strokeStyle = theme.nodeStroke;
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fill();
    ctx.stroke();

    // A merge is hollow and a root is ringed: two shapes a reader can tell
    // apart at a glance, in either theme, without a legend.
    if (row.is_merge) {
      this.knockOut(ctx, theme, () => {
        ctx.beginPath();
        ctx.arc(x, y, Math.max(1.4, r * 0.42), 0, Math.PI * 2);
        ctx.fill();
      });
    } else if (row.is_root) {
      ctx.strokeStyle = color;
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.arc(x, y, r + 2, 0, Math.PI * 2);
      ctx.stroke();
    }

    ctx.lineWidth = lineWidth;
  }

  /**
   * Draws the connectors the static strip cache does not own — every edge
   * whose span exceeds {@link LOOKBACK_ROWS} and lands on a row in
   * `[startIndex, endIndex)` — whole, regardless of how far above the window
   * its child sits.
   *
   * Why these cannot live in the tiles: the tile showing an edge's parent
   * would have to rasterize all the way back to the child, and a span longer
   * than the primed lookback leaves the edge's middle drawn by NO tile — the
   * floating line fragments at strip seams this pass exists to kill. The
   * incoming-edge index makes enumeration exact and bounded by what is
   * visible: O(edges touching the window) per frame, never O(history).
   *
   * Edges are stroked OVER the blitted strips, so afterwards every visible
   * node the drawn geometry can touch gets its cutout and body re-stamped —
   * the same under-lanes/over-nothing relationship nodes had inside the
   * strips, restored per frame for just the affected rows.
   */
  public drawLongConnectors(
    ctx: CanvasRenderingContext2D,
    rows: VisualCommitRow[],
    startIndex: number,
    endIndex: number,
    scrollOffset: number = 0,
    viewportHeight?: number,
    options?: RenderOptions,
  ): void {
    if (!rows || rows.length === 0) return;
    const { rowHeight, lineWidth } = this.config;
    const theme = options?.theme ?? DEFAULT_THEME;
    const viewHeight = viewportHeight ?? this.canvasHeight(ctx);
    const calcY = this.yForRow(scrollOffset);

    const rowOffset = options?.rowOffset ?? 0;
    const sliceEnd = rowOffset + rows.length;
    const totalRows = options?.totalRows ?? sliceEnd;
    const lo = Math.max(0, startIndex);
    const hi = Math.min(totalRows, Math.max(endIndex, startIndex));

    // Every long edge whose span INTERSECTS the window — landing in it,
    // starting in it, or crossing clean through. Enumerating only edges
    // that LAND here (the old incoming-index walk) dropped the other two
    // cases; a closing descent has no occupancy entries, so its lane
    // simply vanished for any window strictly inside the span.
    type VisibleLongEdge = {
      j: number;
      t: number;
      fromLane: number;
      toLane: number;
      yFrom: number;
      yTo: number;
      colorIndex: number;
      isMerge: boolean;
    };
    const edges: VisibleLongEdge[] = [];
    const localLongEdges = collectLongEdges(rows, LOOKBACK_ROWS, totalRows, rowOffset);
    const hasCrossingEdges = Boolean(options?.crossingEdges && options.crossingEdges.length > 0);
    let derivedBottomExitingKeys: Set<string> | null = null;
    if (hasCrossingEdges) {
      derivedBottomExitingKeys = new Set<string>();
      for (const e of localLongEdges) {
        const targetAbs = e.target + rowOffset;
        if (targetAbs >= sliceEnd) {
          derivedBottomExitingKeys.add(
            `${e.child + rowOffset}:${targetAbs}:${e.fromLane}:${e.toLane}`,
          );
        }
      }
    }
    if (options?.crossingEdges && options.crossingEdges.length > 0) {
      for (const ce of options.crossingEdges) {
        const isTopCrossing = ce.child_row < rowOffset;
        const isBottomExitingLong =
          ce.child_row >= rowOffset &&
          ce.child_row < sliceEnd &&
          ce.target_row >= sliceEnd &&
          ce.target_row - ce.child_row > LOOKBACK_ROWS;
        if (!isTopCrossing && !isBottomExitingLong) continue;
        if (
          isBottomExitingLong &&
          derivedBottomExitingKeys?.has(
            `${ce.child_row}:${ce.target_row}:${ce.from_lane}:${ce.to_lane}`,
          )
        ) {
          continue;
        }
        if (ce.child_row >= hi || ce.target_row < lo) continue;
        const yFrom = calcY(ce.child_row);
        const yTo = calcY(ce.target_row);
        if (
          Math.max(yFrom, yTo) < -rowHeight ||
          Math.min(yFrom, yTo) > viewHeight + rowHeight
        ) {
          continue;
        }
        edges.push({
          j: ce.child_row,
          t: ce.target_row,
          fromLane: ce.from_lane,
          toLane: ce.to_lane,
          yFrom,
          yTo,
          colorIndex: ce.color_index,
          isMerge: ce.is_merge,
        });
      }
    }
    for (const e of localLongEdges) {
      const childAbs = e.child + rowOffset;
      const targetAbs = e.target + rowOffset;
      if (childAbs >= hi || targetAbs < lo) continue;
      const yFrom = calcY(childAbs);
      const yTo = calcY(targetAbs);
      if (
        Math.max(yFrom, yTo) < -rowHeight ||
        Math.min(yFrom, yTo) > viewHeight + rowHeight
      ) {
        continue;
      }
      edges.push({
        j: childAbs,
        t: targetAbs,
        fromLane: e.fromLane,
        toLane: e.toLane,
        yFrom,
        yTo,
        colorIndex: e.colorIndex,
        isMerge: e.isMerge,
      });
    }
    if (edges.length === 0) return;

    ctx.save();
    try {
      ctx.lineWidth = lineWidth;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";

      const appearance = theme.appearance ?? "dark";
      for (const e of edges) {
        ctx.strokeStyle = getBranchColor(e.colorIndex, appearance);
        ctx.beginPath();
        this.strokeConnector(
          ctx,
          this.getLaneX(e.fromLane),
          e.yFrom,
          this.getLaneX(e.toLane),
          e.yTo,
          e.isMerge,
        );
        ctx.stroke();
      }

      // Re-stamp every visible node the drawn geometry could overlap:
      // endpoints (the stroke starts and ends on their centres) and any node
      // whose disc sits inside an edge's bounding box.
      const { nodeRadius, mergeNodeRadius } = this.config;
      const pad = Math.max(nodeRadius, mergeNodeRadius) + 2.5 + lineWidth;
      const affected = new Set<number>();
      for (const e of edges) {
        const yMin = Math.min(e.yFrom, e.yTo) - pad;
        const yMax = Math.max(e.yFrom, e.yTo) + pad;
        // The edge's corner sweeps horizontally near one endpoint, so the
        // restamp band conservatively covers every visible row the edge
        // crosses, whatever column their nodes sit on.
        for (let t = lo; t < hi; t++) {
          if (t < e.j || t > e.t) continue;
          const y = calcY(t);
          if (y < yMin || y > yMax) continue;
          affected.add(t);
        }
      }
      const ordered = [...affected].sort((a, b) => a - b);
      for (const t of ordered) {
        const localIdx = t - rowOffset;
        if (localIdx < 0 || localIdx >= rows.length) continue;
        const row = rows[localIdx];
        if (!row) continue;
        const x = this.getLaneX(row.lane);
        const y = calcY(t);
        if (y < -rowHeight || y > viewHeight + rowHeight) continue;
        const pill = this.supernodePillMetrics(row);
        const color = getBranchColor(row.color_index, appearance);
        if (pill) {
          this.paintSupernodeCutout(ctx, x, y, pill.width, pill.height, pill.radius, theme);
          this.paintSupernodePill(ctx, x, y, pill, color, theme);
        } else {
          const r = row.is_merge ? mergeNodeRadius : nodeRadius;
          this.paintNodeCutout(ctx, x, y, r, theme);
          this.paintNodeBodyAndMarks(ctx, row, x, y, color, theme);
        }
      }
    } finally {
      ctx.restore();
    }
  }

  /**
   * Child→parent stroke between two stable columns: a straight vertical
   * when the columns agree, otherwise a RAIL — straight horizontal run,
   * one tight quarter-turn, straight vertical run. The horizontal run sits
   * on the row that owns the lane change: a merged-in branch peels along
   * its merge commit's row and then descends its own column; a closing
   * lane descends straight and approaches along its parent's row. Because
   * the horizontal legs live exactly on row centrelines, every edge landing
   * on one commit shares a single approach line — dense confluences read
   * as rails, never as a braid of crossing diagonals. Column exclusivity
   * is the solver's contract: nothing else ever occupies the span this
   * stroke descends through, so there is no per-row occupancy to track.
   *
   * A non-forward edge (hostile offset placing the parent at or above the
   * child) degrades to a plain line so corrupt input cannot bend geometry
   * into neighbouring rows.
   */
  private strokeConnector(
    ctx: CanvasRenderingContext2D,
    xFrom: number,
    yFrom: number,
    xTo: number,
    yTo: number,
    isMerge: boolean,
  ): void {
    if (Math.abs(xFrom - xTo) < 0.5 || yTo <= yFrom) {
      ctx.moveTo(xFrom, yFrom);
      ctx.lineTo(xTo, yTo);
      return;
    }
    if (isMerge) {
      this.cornerAtStart(ctx, xFrom, yFrom, xTo, yTo);
    } else {
      this.cornerAtEnd(ctx, xFrom, yFrom, xTo, yTo);
    }
  }

  /**
   * Corner on the child's row: the peel runs HORIZONTALLY along the child's
   * own row to the target column, takes one tight quarter-turn, then runs
   * straight down. The old shape — a cubic from endpoint to endpoint —
   * smeared the entire horizontal traversal diagonally across the span;
   * with several wide peels per screen that read as spaghetti, not rails.
   */
  private cornerAtStart(
    ctx: CanvasRenderingContext2D,
    xFrom: number,
    yFrom: number,
    xTo: number,
    yTo: number
  ) {
    const radius = this.cornerRadius(yTo - yFrom, xTo - xFrom);
    if (radius < 0.75) {
      // Sub-pixel corner: the whole edge fits in a band thinner than the
      // turn could render. A plain line is identical on screen.
      ctx.moveTo(xFrom, yFrom);
      ctx.lineTo(xTo, yTo);
      return;
    }
    const sgn = xTo > xFrom ? 1 : -1;
    ctx.moveTo(xFrom, yFrom);
    const turnStartX = xTo - sgn * radius;
    if (Math.abs(turnStartX - xFrom) > 0.1) ctx.lineTo(turnStartX, yFrom);
    ctx.bezierCurveTo(
      xTo - sgn * radius * (1 - QUARTER_ARC_K),
      yFrom,
      xTo,
      yFrom + radius * (1 - QUARTER_ARC_K),
      xTo,
      yFrom + radius,
    );
    if (yTo > yFrom + radius + 0.1) ctx.lineTo(xTo, yTo);
  }

  /**
   * Corner on the parent's row: the close runs straight down its own column,
   * takes one tight quarter-turn, then approaches HORIZONTALLY along the
   * parent's row. Every edge landing on one row therefore shares the same
   * approach line and simultaneous landings coincide instead of braiding —
   * the scholarlm confluence artifact.
   */
  private cornerAtEnd(
    ctx: CanvasRenderingContext2D,
    xFrom: number,
    yFrom: number,
    xTo: number,
    yTo: number
  ) {
    const radius = this.cornerRadius(yTo - yFrom, xTo - xFrom);
    if (radius < 0.75) {
      ctx.moveTo(xFrom, yFrom);
      ctx.lineTo(xTo, yTo);
      return;
    }
    const sgn = xTo > xFrom ? 1 : -1;
    ctx.moveTo(xFrom, yFrom);
    const turnStartY = yTo - radius;
    if (turnStartY > yFrom + 0.1) ctx.lineTo(xFrom, turnStartY);
    ctx.bezierCurveTo(
      xFrom,
      yTo - radius * (1 - QUARTER_ARC_K),
      xFrom + sgn * radius * (1 - QUARTER_ARC_K),
      yTo,
      xFrom + sgn * radius,
      yTo,
    );
    if (Math.abs(xTo - (xFrom + sgn * radius)) > 0.1) ctx.lineTo(xTo, yTo);
  }

  /**
   * The quarter-turn's radius: at most half a row (so the straight vertical
   * dominates and hovering the descent matches the closing-span hit model),
   * half the horizontal gap and half the vertical span (so neither the
   * horizontal run nor the vertical run can be consumed by the turn, and the
   * corner can never overshoot the parent).
   */
  private cornerRadius(deltaY: number, deltaX: number): number {
    const { rowHeight } = this.config;
    return Math.min(rowHeight * 0.5, Math.abs(deltaX) / 2, Math.abs(deltaY) / 2);
  }

  private canvasHeight(ctx: CanvasRenderingContext2D): number {
    const height = ctx.canvas?.height;
    if (!height) return 3000;
    const dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
    return height / dpr;
  }
}
