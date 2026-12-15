/**
 * Lane occupancy helpers for solved graph rows.
 *
 * The lane solver assigns each branch segment ONE column for its entire
 * lifetime (interval allocation over the segment's full visual span,
 * in-flight connectors included), and recycles a column only after its
 * previous occupant has fully ended. A solver lane index therefore IS the
 * final visual column: `x = originX + lane * laneWidth`, on every row,
 * forever.
 *
 * The old per-row display packing that used to live here — renaming the
 * lanes live on each row onto 0..k-1 — is deliberately gone. It existed to
 * hide the holes the old greedy allocator left, and it is what made every
 * lane right of a dying neighbour jog sideways (the stair-step artifacts)
 * and hit-testing drift off the drawn pixels. A transient hole between two
 * live branches is now honest, stable whitespace, exactly as GitKraken
 * draws it; total width still equals peak concurrent occupancy because the
 * solver's interval allocation is optimal.
 */

export interface LaneSpanLike {
  lane: number;
  color_index: number;
  start_row: number;
  end_row: number;
}

export interface LaneDisplayRow {
  lane?: number;
  active_lanes?: readonly number[] | null;
  connections?: readonly {
    from_lane?: number;
    to_lane?: number;
    is_dangling?: boolean;
  }[];
}

function isLiveLane(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

function addLive(used: Set<number>, value: unknown): void {
  if (isLiveLane(value)) used.add(value);
}

/**
 * Sorted unique lanes that occupy or leave this row — the node's own lane,
 * pass-throughs, and connector origins. Used by hit-testing to know which
 * columns are interactive on a row.
 */
export function collectLiveLanes(
  row: LaneDisplayRow,
  spanLanes?: readonly number[],
): number[] {
  const used = new Set<number>();
  addLive(used, row.lane);
  if (spanLanes) {
    for (const lane of spanLanes) addLive(used, lane);
  }
  if (row.active_lanes) {
    for (const lane of row.active_lanes) addLive(used, lane);
  }
  if (row.connections) {
    for (const conn of row.connections) {
      addLive(used, conn.from_lane);
    }
  }
  return [...used].sort((a, b) => a - b);
}

/**
 * Live lanes on a single row `rowIdx`, using payload-level `laneSpans` when
 * provided (without materializing an O(rows * width) table) and falling back
 * to `row.active_lanes` for legacy/test payloads.
 */
export function liveLanesAtRow(
  rows: readonly LaneDisplayRow[],
  rowIdx: number,
  laneSpans?: readonly LaneSpanLike[],
): number[] {
  const row = rows[rowIdx];
  if (!row) return [];
  if (laneSpans && laneSpans.length > 0) {
    const used = new Set<number>();
    addLive(used, row.lane);
    for (let i = 0; i < laneSpans.length; i++) {
      const span = laneSpans[i];
      if (span.start_row <= rowIdx && rowIdx <= span.end_row) {
        addLive(used, span.lane);
      }
    }
    if (row.connections) {
      for (const conn of row.connections) {
        addLive(used, conn.from_lane);
      }
    }
    return [...used].sort((a, b) => a - b);
  }
  return liveLanesByRow(rows)[rowIdx] ?? collectLiveLanes(row);
}

/**
 * Highest column index anything in these rows occupies: nodes,
 * pass-throughs, connector origins, and live connector destinations (an
 * edge needs its target column even when the parent row is far below).
 * Dangling to_lanes are ignored — stubs draw on from_lane.
 */
export function maxOccupiedLane(
  rows: readonly LaneDisplayRow[],
  laneSpans?: readonly LaneSpanLike[],
  maxLaneHint?: number,
): number {
  let max = isLiveLane(maxLaneHint) ? maxLaneHint : 0;
  if (laneSpans && laneSpans.length > 0) {
    for (let i = 0; i < laneSpans.length; i++) {
      const lane = laneSpans[i].lane;
      if (isLiveLane(lane) && lane > max) max = lane;
    }
    if (isLiveLane(maxLaneHint)) return max;
  } else if (isLiveLane(maxLaneHint) && maxLaneHint > 0) {
    return max;
  }
  for (const row of rows) {
    if (isLiveLane(row.lane) && row.lane > max) max = row.lane;
    if (row.active_lanes) {
      for (const lane of row.active_lanes) {
        if (isLiveLane(lane) && lane > max) max = lane;
      }
    }
    if (row.connections) {
      for (const conn of row.connections) {
        if (isLiveLane(conn.from_lane) && conn.from_lane > max) max = conn.from_lane;
        if (!conn.is_dangling && isLiveLane(conn.to_lane) && conn.to_lane > max) {
          max = conn.to_lane;
        }
      }
    }
  }
  return max;
}

const liveCache = new WeakMap<object, number[][]>();

/** Per-row live sets, memoized on the payload array identity. */
export function liveLanesByRow(
  rows: readonly LaneDisplayRow[],
  laneSpans?: readonly LaneSpanLike[],
): number[][] {
  if (laneSpans && laneSpans.length > 0) {
    const sets: Set<number>[] = rows.map((row) => {
      const used = new Set<number>();
      addLive(used, row.lane);
      if (row.connections) {
        for (const conn of row.connections) addLive(used, conn.from_lane);
      }
      return used;
    });
    for (const span of laneSpans) {
      if (!isLiveLane(span.lane)) continue;
      const start = Math.max(0, span.start_row);
      const end = Math.min(rows.length - 1, span.end_row);
      for (let r = start; r <= end; r++) {
        sets[r].add(span.lane);
      }
    }
    return sets.map((s) => [...s].sort((a, b) => a - b));
  }
  const hit = liveCache.get(rows as object);
  if (hit && hit.length === rows.length) return hit;
  const lives = rows.map((row) => collectLiveLanes(row));
  liveCache.set(rows as object, lives);
  return lives;
}
