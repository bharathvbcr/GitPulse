/**
 * Map a viz / map-preview payload into a render model and truncation legend.
 *
 * Never paper over `counts.nodes_truncated`: the legend always states shown
 * vs total when the sample is capped.
 */

import { DOC_GRAPH_EXTENT, type GraphVizCounts, type GraphVizLink, type GraphVizNode } from "./types";
import { languageDisplayName, resolveLanguageKey, type LanguageKey } from "./languages";
import { nodeFilePath } from "./nodeLabel";
import { disambiguateSuffixes, splitSegments } from "./labelDisambiguation";
import { asRecord } from "./record";

/**
 * Metadata wins; older payloads can still identify a language by source path.
 *
 * The `::` prefix is consulted only when it actually names a file. Taking it
 * unconditionally handed bare namespaces to the language resolver, so a symbol
 * like `Rust::new` or `Swift::make` was labelled by its namespace rather than
 * by its file.
 */
export function nodeLanguageKey(node: GraphVizNode): LanguageKey {
  for (const candidate of [node.language, node.lang, node.path, nodeFilePath(node.id), node.kind === "file" ? node.name : ""]) {
    const key = resolveLanguageKey(candidate ?? "");
    if (key !== "file") return key;
  }
  return "file";
}

/** Counts describe the rendered sample, including nodes of unknown language. */
export function graphLanguageLegend(nodes: GraphVizNode[]): Array<{ key: LanguageKey; name: string; count: number }> {
  const counts = new Map<LanguageKey, number>();
  for (const node of nodes) {
    const key = nodeLanguageKey(node);
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  return [...counts].map(([key, count]) => ({
    key, name: key === "file" ? "Other / unknown" : languageDisplayName(key), count,
  })).sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
}

export interface LaidOutNode extends GraphVizNode {
  /**
   * What the canvas shows: the shortest path suffix that is unique among the
   * model's nodes of the same kind. Display only: search, ids and open-in-editor
   * keep using `id`, `name` and `path`.
   */
  label: string;
  x: number;
  y: number;
  radius: number;
  colorIndex: number;
}

export interface GraphCommunity {
  name: string;
  label: string;
  count: number;
  shown: number;
  colorIndex: number;
  bounds: { x: number; y: number; radius: number } | null;
}

export function nodeCommunity(node: GraphVizNode): string {
  return (node.community || node.area || "").trim() || "_";
}

export interface CodeGraphModel {
  nodes: LaidOutNode[];
  links: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }>;
  communities: GraphCommunity[];
  counts: GraphVizCounts | null;
  level: string | null;
  generationId: string | null;
  warnings: string[];
}

export interface TruncationLegend {
  /** Short status for the legend strip, e.g. "42 of 1200 nodes". */
  nodesLabel: string;
  linksLabel: string | null;
  /** True when the picture is a ranked sample, not the whole graph. */
  nodesTruncated: boolean;
  maxNodes: number | null;
  /** Human-readable honesty line when truncated. */
  honesty: string | null;
  coverageLabel: string | null;
}

function asFinite(n: unknown, fallback = 0): number {
  return typeof n === "number" && Number.isFinite(n) ? n : fallback;
}

function count(value: unknown): number {
  return Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.floor(asFinite(value))));
}

function textValue(value: unknown): string | undefined {
  return typeof value === "string" && value.length <= 16_384 ? value : undefined;
}

export function normalizeCounts(raw: unknown): GraphVizCounts | null {
  const value = asRecord(raw);
  if (!value) return null;
  const nodes_shown = count(value.nodes_shown);
  const nodes_total = Math.max(nodes_shown, count(value.nodes_total));
  return {
    nodes_shown, nodes_total,
    nodes_truncated: value.nodes_truncated === true || nodes_shown < nodes_total,
    links_shown: value.links_shown != null ? count(value.links_shown) : undefined,
    links_total: value.links_total != null ? Math.max(count(value.links_shown), count(value.links_total)) : undefined,
    max_nodes: value.max_nodes != null ? count(value.max_nodes) : undefined,
  };
}

function graphCoverageLabel(raw: unknown): string | null {
  const value = asRecord(raw);
  const indexed = value?.indexed_total, inSubs = value?.in_subsystems;
  if (typeof indexed !== "number" || typeof inSubs !== "number" ||
      !Number.isSafeInteger(indexed) || !Number.isSafeInteger(inSubs) ||
      indexed < 0 || inSubs < 0 || inSubs > indexed) return null;
  return `${inSubs} of ${indexed} indexed files in subsystems`;
}

/**
 * Legend copy. Truncated samples always get an honesty line that names the
 * cap — never a bare "N nodes".
 */
export function truncationLegend(
  counts: GraphVizCounts | null,
  coverage?: unknown,
): TruncationLegend {
  const coverageLabel = graphCoverageLabel(coverage);
  if (!counts) {
    return {
      nodesLabel: "—",
      linksLabel: null,
      nodesTruncated: false,
      maxNodes: null,
      honesty: null,
      coverageLabel,
    };
  }

  const nodesTruncated = counts.nodes_truncated || counts.nodes_shown < counts.nodes_total;
  const nodesLabel = nodesTruncated
    ? `${counts.nodes_shown} of ${counts.nodes_total} nodes`
    : `${counts.nodes_total} nodes`;

  let linksLabel: string | null = null;
  if (counts.links_shown != null && counts.links_total != null) {
    linksLabel =
      counts.links_shown < counts.links_total
        ? `${counts.links_shown} of ${counts.links_total} links`
        : `${counts.links_total} links`;
  } else if (counts.links_shown != null) {
    linksLabel = `${counts.links_shown} links`;
  }

  const maxNodes = counts.max_nodes ?? null;
  let honesty = nodesTruncated
    ? maxNodes != null
      ? `Showing ${counts.nodes_shown} of ${counts.nodes_total} nodes (cap ${maxNodes}). This is not the whole graph.`
      : `Showing ${counts.nodes_shown} of ${counts.nodes_total}. This is not the whole graph.`
    : null;

  if (counts.links_shown != null && counts.links_total != null && counts.links_shown < counts.links_total) {
    honesty = [honesty, `Showing ${counts.links_shown} of ${counts.links_total} links; some relationships are outside this view.`].filter(Boolean).join(" ");
  }

  return {
    nodesLabel,
    linksLabel,
    nodesTruncated,
    maxNodes,
    honesty,
    coverageLabel,
  };
}

export interface CommunityCenter {
  x: number;
  y: number;
}

export type CommunityCenters =
  | ReadonlyMap<string, CommunityCenter>
  | Readonly<Record<string, CommunityCenter>>;

export interface LayoutNodesOptions {
  scaleDocExtent?: boolean;
  links?: readonly GraphVizLink[];
  prevCenters?: CommunityCenters;
}

export interface BuildCodeGraphModelOptions {
  prevCenters?: CommunityCenters;
}

const COMMUNITY_DISK_PAD = 12;
const STRESS_COLD_PASSES = 40;
const STRESS_WARM_PASSES = 12;
const STRESS_ALL_PAIRS_LIMIT = 160;
const OVERLAP_MAX_PASSES = 120;
const ANCHOR_RESTORE_WEIGHT = 4.0;
const REFINE_SINGLE_GROUP_BUDGET = 160_000;
const REFINE_MULTI_GROUP_BUDGET = 24_000;

function compareCodeUnits(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

interface CommunityGroup {
  name: string;
  members: LaidOutNode[];
  radius: number;
  x: number;
  y: number;
}

function fnv1a32(text: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

function readPrevCenter(prevCenters: CommunityCenters | undefined, name: string): CommunityCenter | null {
  if (!prevCenters) return null;
  const raw = prevCenters instanceof Map
    ? prevCenters.get(name)
    : Object.prototype.hasOwnProperty.call(prevCenters, name)
      ? (prevCenters as Readonly<Record<string, CommunityCenter>>)[name]
      : undefined;
  if (!raw || typeof raw.x !== "number" || !Number.isFinite(raw.x) ||
      typeof raw.y !== "number" || !Number.isFinite(raw.y)) {
    return null;
  }
  return { x: raw.x, y: raw.y };
}

function estimatePrevCenterScale(
  groups: readonly CommunityGroup[],
  matched: ReadonlyArray<{ index: number; center: CommunityCenter }>,
  width: number,
  height: number,
  totalArea: number,
): number {
  if (matched.length >= 2) {
    let minRatio = Infinity;
    const sampleLimit = Math.min(matched.length, 160);
    for (let a = 0; a < sampleLimit; a++) {
      const ma = matched[a];
      const ra = groups[ma.index].radius;
      for (let b = a + 1; b < sampleLimit; b++) {
        const mb = matched[b];
        const dist = Math.hypot(ma.center.x - mb.center.x, ma.center.y - mb.center.y);
        if (dist <= 1e-6) continue;
        const rawMin = ra + groups[mb.index].radius + COMMUNITY_DISK_PAD;
        const ratio = dist / rawMin;
        if (ratio < minRatio) minRatio = ratio;
      }
    }
    if (Number.isFinite(minRatio) && minRatio > 1e-6) return minRatio;
  }
  const estSpan = Math.max(1, Math.sqrt(totalArea));
  return Math.max(1e-6, Math.min((width - 48) / estSpan, (height - 64) / estSpan));
}

function deterministicUnitVector(i: number, j: number): [number, number] {
  const angle = (((i * 73 + j * 137 + 19) % 360) * Math.PI) / 180;
  return [Math.cos(angle), Math.sin(angle)];
}

/**
 * Lay out community disks with weighted Gansner-Koren-North stress majorization
 * over the community quotient graph, optional warm-start anchoring, and
 * deterministic pairwise overlap removal.
 */
function layoutCommunityQuotient(
  groups: CommunityGroup[],
  linkSrc: Int32Array,
  linkDst: Int32Array,
  linkCount: number,
  groupIndexByNode: Int32Array,
  width: number,
  height: number,
  prevCenters?: CommunityCenters,
): void {
  const k = groups.length;
  if (k <= 1) return;

  const useDense = k <= STRESS_ALL_PAIRS_LIMIT;
  // Symmetric cross-community link counts (order-invariant).
  const denseAdj = useDense ? new Int32Array(k * k) : null;
  const sparseAdj: Array<Map<number, number>> | null = useDense
    ? null
    : Array.from({ length: k }, () => new Map<number, number>());

  for (let li = 0; li < linkCount; li++) {
    const a = groupIndexByNode[linkSrc[li]];
    const b = groupIndexByNode[linkDst[li]];
    if (a < 0 || b < 0 || a === b) continue;
    if (denseAdj) {
      denseAdj[a * k + b]++;
      denseAdj[b * k + a]++;
    } else if (sparseAdj) {
      sparseAdj[a].set(b, (sparseAdj[a].get(b) ?? 0) + 1);
      sparseAdj[b].set(a, (sparseAdj[b].get(a) ?? 0) + 1);
    }
  }

  const totalArea = groups.reduce((sum, g) => sum + (g.radius * 2 + COMMUNITY_DISK_PAD) ** 2, 0);
  const initRadius = Math.max(100, Math.sqrt(totalArea) * 0.55);

  const matched: Array<{ index: number; center: CommunityCenter }> = [];
  for (let i = 0; i < k; i++) {
    const prev = readPrevCenter(prevCenters, groups[i].name);
    if (prev) matched.push({ index: i, center: prev });
  }

  const hasWarmStart = matched.length > 0;
  const anchored = new Uint8Array(k);
  const anchorX = new Float64Array(k);
  const anchorY = new Float64Array(k);
  let anchorSumX = 0;
  let anchorSumY = 0;

  if (hasWarmStart) {
    const scale = estimatePrevCenterScale(groups, matched, width, height, totalArea);
    for (const { index, center } of matched) {
      const rx = center.x / scale;
      const ry = center.y / scale;
      anchored[index] = 1;
      anchorX[index] = rx;
      anchorY[index] = ry;
      groups[index].x = rx;
      groups[index].y = ry;
      anchorSumX += rx;
      anchorSumY += ry;
    }
  }

  const baseCx = hasWarmStart ? anchorSumX / matched.length : 0;
  const baseCy = hasWarmStart ? anchorSumY / matched.length : 0;

  for (let i = 0; i < k; i++) {
    if (anchored[i]) continue;
    const h1 = fnv1a32(groups[i].name);
    const h2 = fnv1a32(`${groups[i].name}\0y`);
    const angle = (h1 / 0x100000000) * Math.PI * 2;
    const radial = (0.15 + 0.85 * Math.sqrt(h2 / 0x100000000)) * initRadius;
    groups[i].x = baseCx + Math.cos(angle) * radial;
    groups[i].y = baseCy + Math.sin(angle) * radial;
  }

  const passes = hasWarmStart ? STRESS_WARM_PASSES : STRESS_COLD_PASSES;

  if (denseAdj) {
    // All-pairs shortest-path target distances (Floyd-Warshall) on the quotient graph.
    const dist = new Float64Array(k * k);
    const weight = new Float64Array(k * k);
    dist.fill(Infinity);
    for (let i = 0; i < k; i++) dist[i * k + i] = 0;
    for (let i = 0; i < k; i++) {
      const ik = i * k;
      const ri = groups[i].radius;
      for (let j = i + 1; j < k; j++) {
        if (denseAdj[ik + j] <= 0) continue;
        const d = ri + groups[j].radius + COMMUNITY_DISK_PAD;
        dist[ik + j] = d;
        dist[j * k + i] = d;
      }
    }
    for (let m = 0; m < k; m++) {
      const mk = m * k;
      for (let i = 0; i < k; i++) {
        const im = dist[i * k + m];
        if (!Number.isFinite(im)) continue;
        const ik = i * k;
        for (let j = 0; j < k; j++) {
          const cand = im + dist[mk + j];
          if (cand < dist[ik + j]) dist[ik + j] = cand;
        }
      }
    }

    const disconnectedSpan = Math.max(120, Math.sqrt(totalArea) * 0.7);
    for (let i = 0; i < k; i++) {
      const ik = i * k;
      const ri = groups[i].radius;
      for (let j = i + 1; j < k; j++) {
        const directCount = denseAdj[ik + j];
        const minDiskDist = ri + groups[j].radius + COMMUNITY_DISK_PAD;
        let d = dist[ik + j];
        let w: number;
        if (directCount > 0) {
          d = minDiskDist;
          w = (1 + 2 * Math.log(1 + directCount)) / (d * d);
        } else if (Number.isFinite(d)) {
          d = Math.max(minDiskDist, d);
          w = 1 / (d * d);
        } else {
          d = Math.max(minDiskDist, disconnectedSpan);
          w = 0.08 / (d * d);
        }
        dist[ik + j] = d;
        dist[j * k + i] = d;
        weight[ik + j] = w;
        weight[j * k + i] = w;
      }
    }

    const gx = new Float64Array(k);
    const gy = new Float64Array(k);
    for (let i = 0; i < k; i++) {
      gx[i] = groups[i].x;
      gy[i] = groups[i].y;
    }
    const nextX = new Float64Array(k);
    const nextY = new Float64Array(k);
    for (let pass = 0; pass < passes; pass++) {
      for (let i = 0; i < k; i++) {
        const ik = i * k;
        const xi = gx[i];
        const yi = gy[i];
        let sumX = 0;
        let sumY = 0;
        let sumW = 0;
        for (let j = 0; j < k; j++) {
          if (i === j) continue;
          const w = weight[ik + j];
          if (w <= 0) continue;
          const d = dist[ik + j];
          const dx = xi - gx[j];
          const dy = yi - gy[j];
          const cur = Math.sqrt(dx * dx + dy * dy);
          let ux: number;
          let uy: number;
          if (cur > 1e-6) {
            ux = dx / cur;
            uy = dy / cur;
          } else {
            [ux, uy] = deterministicUnitVector(i, j);
          }
          sumX += w * (gx[j] + d * ux);
          sumY += w * (gy[j] + d * uy);
          sumW += w;
        }
        if (anchored[i]) {
          const aw = Math.max(1e-6, sumW) * ANCHOR_RESTORE_WEIGHT;
          sumX += aw * anchorX[i];
          sumY += aw * anchorY[i];
          sumW += aw;
        }
        if (sumW > 0) {
          nextX[i] = sumX / sumW;
          nextY[i] = sumY / sumW;
        } else {
          nextX[i] = xi;
          nextY[i] = yi;
        }
      }
      for (let i = 0; i < k; i++) {
        gx[i] = nextX[i];
        gy[i] = nextY[i];
      }
    }
    for (let i = 0; i < k; i++) {
      groups[i].x = gx[i];
      groups[i].y = gy[i];
    }
  } else if (sparseAdj) {
    // Sparse stress majorization for graphs with many (>160) communities.
    const sparseEdges: Array<Array<{ target: number; dist: number; weight: number }>> = Array.from({ length: k }, () => []);
    const disconnectedSpan = Math.max(120, Math.sqrt(totalArea) * 0.7);
    const pivotStep = Math.max(1, Math.floor(k / 8));
    for (let i = 0; i < k; i++) {
      const ri = groups[i].radius;
      const seen = new Set<number>();
      for (const [j, edgeCount] of sparseAdj[i]) {
        if (edgeCount <= 0) continue;
        const d = ri + groups[j].radius + COMMUNITY_DISK_PAD;
        const w = (1 + 2 * Math.log(1 + edgeCount)) / (d * d);
        sparseEdges[i].push({ target: j, dist: d, weight: w });
        seen.add(j);
      }
      for (let p = 0; p < 8; p++) {
        const j = (i + 1 + p * pivotStep) % k;
        if (j === i || seen.has(j)) continue;
        seen.add(j);
        const d = Math.max(ri + groups[j].radius + COMMUNITY_DISK_PAD, disconnectedSpan);
        sparseEdges[i].push({ target: j, dist: d, weight: 0.08 / (d * d) });
      }
    }
    const sparsePasses = Math.min(passes, 16);
    const nextX = new Float64Array(k);
    const nextY = new Float64Array(k);
    for (let pass = 0; pass < sparsePasses; pass++) {
      for (let i = 0; i < k; i++) {
        const xi = groups[i].x;
        const yi = groups[i].y;
        let sumX = 0;
        let sumY = 0;
        let sumW = 0;
        for (const edge of sparseEdges[i]) {
          const other = groups[edge.target];
          const dx = xi - other.x;
          const dy = yi - other.y;
          const cur = Math.sqrt(dx * dx + dy * dy);
          let ux: number;
          let uy: number;
          if (cur > 1e-6) {
            ux = dx / cur;
            uy = dy / cur;
          } else {
            [ux, uy] = deterministicUnitVector(i, edge.target);
          }
          sumX += edge.weight * (other.x + edge.dist * ux);
          sumY += edge.weight * (other.y + edge.dist * uy);
          sumW += edge.weight;
        }
        if (anchored[i]) {
          const aw = Math.max(1e-6, sumW) * ANCHOR_RESTORE_WEIGHT;
          sumX += aw * anchorX[i];
          sumY += aw * anchorY[i];
          sumW += aw;
        }
        if (sumW > 0) {
          nextX[i] = sumX / sumW;
          nextY[i] = sumY / sumW;
        } else {
          nextX[i] = xi;
          nextY[i] = yi;
        }
      }
      for (let i = 0; i < k; i++) {
        groups[i].x = nextX[i];
        groups[i].y = nextY[i];
      }
    }
  }

  removeCommunityOverlaps(groups);
}

/**
 * Deterministically separate intersecting community disks using sweep-and-prune
 * over x-extents for large community counts and bounded passes.
 */
function removeCommunityOverlaps(groups: CommunityGroup[]): void {
  const k = groups.length;
  if (k <= 1) return;
  const order = Array.from({ length: k }, (_, i) => i);
  const maxPasses = k > 256 ? 60 : OVERLAP_MAX_PASSES;

  for (let pass = 0; pass < maxPasses; pass++) {
    let overlaps = 0;
    if (k > 64) {
      order.sort((a, b) => (groups[a].x - groups[a].radius) - (groups[b].x - groups[b].radius) || a - b);
      for (let oi = 0; oi < k; oi++) {
        const i = order[oi];
        const a = groups[i];
        const aRight = a.x + a.radius + COMMUNITY_DISK_PAD;
        for (let oj = oi + 1; oj < k; oj++) {
          const j = order[oj];
          const b = groups[j];
          if (b.x - b.radius >= aRight) break;
          const minDist = a.radius + b.radius + COMMUNITY_DISK_PAD;
          const dx = b.x - a.x;
          const dy = b.y - a.y;
          const distSq = dx * dx + dy * dy;
          if (distSq >= minDist * minDist) continue;
          overlaps++;
          const dist = Math.sqrt(distSq);
          let ux: number;
          let uy: number;
          if (dist > 1e-6) {
            ux = dx / dist;
            uy = dy / dist;
          } else {
            [ux, uy] = deterministicUnitVector(Math.min(i, j), Math.max(i, j));
          }
          const push = (minDist - dist) * 0.5 + 0.05;
          a.x -= ux * push;
          a.y -= uy * push;
          b.x += ux * push;
          b.y += uy * push;
        }
      }
    } else {
      for (let i = 0; i < k; i++) {
        const a = groups[i];
        for (let j = i + 1; j < k; j++) {
          const b = groups[j];
          const minDist = a.radius + b.radius + COMMUNITY_DISK_PAD;
          const dx = b.x - a.x;
          const dy = b.y - a.y;
          const distSq = dx * dx + dy * dy;
          if (distSq >= minDist * minDist) continue;
          overlaps++;
          const dist = Math.sqrt(distSq);
          let ux: number;
          let uy: number;
          if (dist > 1e-6) {
            ux = dx / dist;
            uy = dy / dist;
          } else {
            [ux, uy] = deterministicUnitVector(i, j);
          }
          const push = (minDist - dist) * 0.5 + 0.05;
          a.x -= ux * push;
          a.y -= uy * push;
          b.x += ux * push;
          b.y += uy * push;
        }
      }
    }
    if (overlaps === 0) break;
  }
}

/**
 * Lay out communities using weighted community-quotient stress majorization
 * with optional warm-start anchoring and deterministic overlap removal, then
 * fit the whole arrangement into the viewport. A golden-angle disk distributes
 * members through each group's interior; high-degree nodes start near its
 * center. Bounded intra-community slot refinement shortens local edges without
 * introducing collisions. Supplied coordinates (including the document graph)
 * remain authoritative.
 */
export function layoutNodes(
  nodes: GraphVizNode[],
  width: number,
  height: number,
  options?: LayoutNodesOptions,
): LaidOutNode[] {
  width = Math.max(160, asFinite(width, 800));
  height = Math.max(160, asFinite(height, 560));
  const nodeCommunities = new Array<string>(nodes.length);
  const nameSet = new Set<string>();
  for (let i = 0; i < nodes.length; i++) {
    const comm = nodeCommunity(nodes[i]);
    nodeCommunities[i] = comm;
    nameSet.add(comm);
  }
  const names = [...nameSet].sort();
  const colors = new Map(names.map((name, index) => [name, index]));
  const byCommunity = new Map<string, LaidOutNode[]>();
  const nodeIndexById = new Map<string, number>();
  const result = new Array<LaidOutNode>(nodes.length);
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    const comm = nodeCommunities[i];
    const degree = Math.max(1, asFinite(node.degree, asFinite(node.val, 1)));
    const laidOut: LaidOutNode = {
      ...node, label: node.name || node.id, x: 0, y: 0,
      radius: Math.min(9, 4 + Math.sqrt(degree)),
      colorIndex: colors.get(comm) ?? 0,
    };
    result[i] = laidOut;
    nodeIndexById.set(node.id, i);
    if (typeof node.x === "number" && Number.isFinite(node.x) &&
        typeof node.y === "number" && Number.isFinite(node.y)) {
      laidOut.x = options?.scaleDocExtent ? 24 + node.x * (width - 48) / DOC_GRAPH_EXTENT : node.x;
      laidOut.y = options?.scaleDocExtent ? 24 + node.y * (height - 48) / DOC_GRAPH_EXTENT : node.y;
    } else {
      let members = byCommunity.get(comm);
      if (!members) {
        members = [];
        byCommunity.set(comm, members);
      }
      members.push(laidOut);
    }
  }
  const groups: CommunityGroup[] = [...byCommunity].map(([name, members]) => ({
    name, members, radius: 24 * Math.sqrt(members.length) + 34, x: 0, y: 0,
  })).sort((a, b) => b.members.length - a.members.length || compareCodeUnits(a.name, b.name));

  if (groups.length > 0) {
    const links = options?.links ?? [];
    const linkSrc = new Int32Array(links.length);
    const linkDst = new Int32Array(links.length);
    let linkCount = 0;
    for (let li = 0; li < links.length; li++) {
      const link = links[li];
      const ai = nodeIndexById.get(link.source);
      const bi = nodeIndexById.get(link.target);
      if (ai == null || bi == null || ai === bi) continue;
      linkSrc[linkCount] = ai;
      linkDst[linkCount] = bi;
      linkCount++;
    }
    const groupIndexByNode = new Int32Array(nodes.length);
    groupIndexByNode.fill(-1);
    for (let gi = 0; gi < groups.length; gi++) {
      const members = groups[gi].members;
      for (let mi = 0; mi < members.length; mi++) {
        const idx = nodeIndexById.get(members[mi].id);
        if (idx != null) groupIndexByNode[idx] = gi;
      }
    }
    layoutCommunityQuotient(groups, linkSrc, linkDst, linkCount, groupIndexByNode, width, height, options?.prevCenters);
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (let gi = 0; gi < groups.length; gi++) {
      const group = groups[gi];
      if (group.x - group.radius < minX) minX = group.x - group.radius;
      if (group.x + group.radius > maxX) maxX = group.x + group.radius;
      if (group.y - group.radius < minY) minY = group.y - group.radius;
      if (group.y + group.radius > maxY) maxY = group.y + group.radius;
    }
    const usedWidth = Math.max(1, maxX - minX);
    const usedHeight = Math.max(1, maxY - minY);
    const fit = Math.min((width - 48) / usedWidth, (height - 64) / usedHeight);
    const offsetX = (width - usedWidth * fit) / 2 - minX * fit;
    const offsetY = (height - usedHeight * fit) / 2 - minY * fit;
    const radiusScale = Math.min(1.6, fit);
    const goldenAngle = Math.PI * (3 - Math.sqrt(5));
    for (let gi = 0; gi < groups.length; gi++) {
      const group = groups[gi];
      const members = group.members;
      members.sort((a, b) => b.radius - a.radius || compareCodeUnits(a.id, b.id));
      for (let index = 0; index < members.length; index++) {
        const node = members[index];
        const angle = index * goldenAngle;
        const distance = 24 * Math.sqrt(index);
        node.x = offsetX + (group.x + Math.cos(angle) * distance) * fit;
        node.y = offsetY + (group.y + Math.sin(angle) * distance) * fit;
        node.radius *= radiusScale;
      }
    }
    if (linkCount > 0) {
      refineDependencyLayout(result, groups, linkSrc, linkDst, linkCount, nodeIndexById);
    }
  }
  return result;
}

/**
 * Swap occupied slots only when total squared edge length decreases. Spacing
 * and group separation survive by construction; supplied coordinates never
 * move. Stable node/neighbor order and a per-community operation budget make
 * refreshes deterministic and prevent edits in one community from shifting
 * refinement budgets of unchanged communities.
 */
function refineDependencyLayout(
  nodes: LaidOutNode[],
  groups: readonly CommunityGroup[],
  linkSrc: Int32Array,
  linkDst: Int32Array,
  linkCount: number,
  nodeIndexById: ReadonlyMap<string, number>,
): void {
  if (!linkCount || !groups.length) return;
  const n = nodes.length;
  // Assign a canonical rank independent of input row order so neighbor lists
  // can be sorted by integer rank rather than string comparison.
  const canonRank = new Int32Array(n);
  canonRank.fill(-1);
  let nextRank = 0;
  for (let gi = 0; gi < groups.length; gi++) {
    const members = groups[gi].members;
    for (let mi = 0; mi < members.length; mi++) {
      const idx = nodeIndexById.get(members[mi].id);
      if (idx != null) canonRank[idx] = nextRank++;
    }
  }
  const ungrouped: number[] = [];
  for (let i = 0; i < n; i++) {
    if (canonRank[i] < 0) ungrouped.push(i);
  }
  if (ungrouped.length > 1) {
    ungrouped.sort((a, b) => compareCodeUnits(nodes[a].id, nodes[b].id));
  }
  for (let i = 0; i < ungrouped.length; i++) canonRank[ungrouped[i]] = nextRank++;

  const nodeByRank = new Array<LaidOutNode>(n);
  for (let i = 0; i < n; i++) nodeByRank[canonRank[i]] = nodes[i];

  const neighborRanks: number[][] = Array.from({ length: n }, () => []);
  for (let li = 0; li < linkCount; li++) {
    const ra = canonRank[linkSrc[li]];
    const rb = canonRank[linkDst[li]];
    neighborRanks[ra].push(rb);
    neighborRanks[rb].push(ra);
  }
  for (let r = 0; r < n; r++) {
    const row = neighborRanks[r];
    if (row.length > 1) row.sort((a, b) => a - b);
  }

  const multiCommunity = groups.length > 1;
  const passes = multiCommunity ? 2 : 8;
  const totalBudget = multiCommunity ? REFINE_MULTI_GROUP_BUDGET : REFINE_SINGLE_GROUP_BUDGET;
  const perGroupBudget = Math.max(400, Math.floor(totalBudget / groups.length));
  let rankOffset = 0;
  for (let gi = 0; gi < groups.length; gi++) {
    const members = groups[gi].members;
    const len = members.length;
    if (len < 2) {
      rankOffset += len;
      continue;
    }
    let visits = 0;
    for (let pass = 0; pass < passes && visits <= perGroupBudget; pass++) {
      for (let i = 0; i < len && visits <= perGroupBudget; i++) {
        const ra = rankOffset + i;
        const a = nodeByRank[ra];
        const from = neighborRanks[ra];
        for (let trial = 0; trial < 3; trial++) {
          // Three reproducible candidates per pass; no random or wall-clock seed.
          const j = (i + 1 + ((i * 31 + pass * 131 + trial * 47) % len)) % len;
          if (i === j) continue;
          const rb = rankOffset + j;
          const b = nodeByRank[rb];
          const to = neighborRanks[rb];
          visits += from.length + to.length;
          if (visits > perGroupBudget) break;
          if (from.length === 0 && to.length === 0) continue;
          let delta = 0;
          const ax = a.x, ay = a.y, bx = b.x, by = b.y;
          for (let k = 0; k < from.length; k++) {
            const nr = from[k];
            if (nr === rb) continue;
            const neighbor = nodeByRank[nr];
            const nx = neighbor.x, ny = neighbor.y;
            delta += (bx - nx) * (bx - nx) + (by - ny) * (by - ny) - (ax - nx) * (ax - nx) - (ay - ny) * (ay - ny);
          }
          for (let k = 0; k < to.length; k++) {
            const nr = to[k];
            if (nr === ra) continue;
            const neighbor = nodeByRank[nr];
            const nx = neighbor.x, ny = neighbor.y;
            delta += (ax - nx) * (ax - nx) + (ay - ny) * (ay - ny) - (bx - nx) * (bx - nx) - (by - ny) * (by - ny);
          }
          if (delta < -1e-8) {
            a.x = bx; b.x = ax;
            a.y = by; b.y = ay;
          }
        }
      }
    }
    rankOffset += len;
  }
}

/** Naming convention only: used consistently by captions and the test filter. */
export function isGraphTestPath(path: string): boolean {
  const parts = path.replace(/\\/g, "/").split("/");
  const stem = (parts.pop() || "").replace(/\.[^.]+$/, "");
  return parts.some(part => /^(?:__)?(?:tests?|specs?)(?:__)?$/i.test(part)) ||
    /(?:^test[_.-]|[._-](?:tests?|specs?)$|(?:Tests?|Specs?)$)/.test(stem);
}

/** The directory a node lives in, or its whole area for a subsystem. */
function nodePathSegments(node: GraphVizNode): string[] {
  const path = node.path?.trim() || node.area?.trim() || nodeFilePath(node.id) || node.id;
  const segments = splitSegments(path);
  const name = node.name || node.id;
  // A symbol lives inside its file: `a/b.rs` + `new` reads `b.rs/new`.
  if (segments.length === 0 || segments[segments.length - 1] !== name) segments.push(name);
  return segments;
}

/**
 * Give every node the shortest path suffix that is unique among nodes of its
 * kind (`src/mod.rs` vs `framework/muda/src`). Computed once over the whole
 * model, so a label that is unique here is unique in any filtered subset.
 * Nodes that no suffix can separate (same path, same name) keep their name.
 */
function assignNodeLabels(nodes: LaidOutNode[]): void {
  const byKind = new Map<string, LaidOutNode[]>();
  for (const node of nodes) {
    const bucket = byKind.get(node.kind ?? "") ?? [];
    bucket.push(node);
    byKind.set(node.kind ?? "", bucket);
  }
  for (const group of byKind.values()) {
    const byId = new Map(group.map(node => [node.id, node]));
    const segments = new Map(group.map(node => [node.id, nodePathSegments(node)]));
    const labels = disambiguateSuffixes(
      group.map(node => node.id),
      id => segments.get(id) ?? [],
      id => byId.get(id)?.name || id,
    );
    for (const node of group) node.label = labels.get(node.id) ?? (node.name || node.id);
  }
}

interface CommunityCaption {
  label: string;
  /** Dominant source directory, whole; empty when the caption is not path-derived. */
  directory: string;
}

function communityLabel(name: string, nodes: LaidOutNode[]): CommunityCaption {
  if (name !== "_" && !/^community[-_]\d+$/.test(name)) return { label: name, directory: "" };
  // Test suites often outnumber the source files in a community. Prefer its
  // source area for the caption, without excluding tests from the graph.
  // Each file gets one vote even in a graph with many symbols per file.
  const paths = [...new Set(nodes.map(node => (node.path || "").replace(/\\/g, "/")).filter(Boolean))];
  const sourcePaths = paths.filter(path => !isGraphTestPath(path));
  const directories = new Map<string, number>();
  const whole = new Map<string, string>();
  for (const path of sourcePaths.length ? sourcePaths : paths) {
    const parts = path.split("/");
    parts.pop();
    const directory = parts.slice(-2).join("/");
    if (directory) {
      directories.set(directory, (directories.get(directory) ?? 0) + 1);
      if (!whole.has(directory)) whole.set(directory, parts.join("/"));
    }
  }
  const top = [...directories].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))[0]?.[0];
  if (top) return { label: top, directory: whole.get(top) ?? top };
  return { label: name === "_" ? "Ungrouped" : name.replace(/^community[-_]/, "Group "), directory: "" };
}

/**
 * Chips whose captions collide are widened with path segments until they
 * differ. Two groups that share the same dominant directory cannot be told
 * apart by path, so the next discriminator is their most connected member.
 */
function disambiguateCommunities(communities: GraphCommunity[], directories: ReadonlyMap<string, string>, hubs: ReadonlyMap<string, string>): void {
  const counts = new Map<string, number>();
  for (const group of communities) counts.set(group.label, (counts.get(group.label) ?? 0) + 1);
  const colliding = communities.filter(group => (counts.get(group.label) ?? 0) > 1 && group.label !== group.name);
  if (!colliding.length) return;
  const byName = new Map(colliding.map(group => [group.name, group]));
  const widened = disambiguateSuffixes(
    colliding.map(group => group.name),
    name => splitSegments(directories.get(name) ?? ""),
    name => byName.get(name)?.label ?? name,
  );
  for (const group of colliding) {
    const label = widened.get(group.name);
    if (label && directories.get(group.name)) group.label = label;
    else if (hubs.get(group.name)) group.label += ` · ${hubs.get(group.name)}`;
  }
}

/**
 * The content space a graph is laid out in. Fixed, so the layout depends on
 * the payload alone and a viewport resize never recomputes it.
 */
export const CODE_GRAPH_LAYOUT_WIDTH = 800;
export const CODE_GRAPH_LAYOUT_HEIGHT = 560;

export function buildCodeGraphModel(
  payload: unknown,
  width = CODE_GRAPH_LAYOUT_WIDTH,
  height = CODE_GRAPH_LAYOUT_HEIGHT,
  options?: BuildCodeGraphModelOptions,
): CodeGraphModel {
  const data = asRecord(payload) ?? {};
  const nodeRows: unknown[] = Array.isArray(data.nodes) ? data.nodes : [];
  const linkRows: unknown[] = Array.isArray(data.links) ? data.links : [];
  const counts = normalizeCounts(data.counts);
  const warnings: string[] = [];
  const coverage = asRecord(data.meta)?.coverage;
  if (coverage != null && !graphCoverageLabel(coverage)) warnings.push("Invalid subsystem coverage metadata; indexed-file coverage is unavailable.");
  if (payload != null && (!Array.isArray(data.nodes) || !Array.isArray(data.links))) {
    warnings.push("Invalid graph payload: nodes and links must be arrays.");
  }
  const nodeIds = new Map<string, GraphVizNode | null>();
  let invalidNodes = 0;
  const scanNodes = Math.min(nodeRows.length, 100_000);
  for (let i = 0; i < scanNodes; i++) {
    const row = asRecord(nodeRows[i]);
    const id = textValue(row?.id);
    if (!row || !id) { invalidNodes++; continue; }
    if (nodeIds.has(id)) {
      invalidNodes += nodeIds.get(id) === null ? 1 : 2;
      nodeIds.set(id, null);
      continue;
    }
    const flags = Array.isArray(row.flags) ? row.flags.slice(0, 50).flatMap((raw: unknown) => {
      const flag = asRecord(raw);
      const name = textValue(flag?.flag);
      return name ? [{ flag: name, confidence: textValue(flag?.confidence) }] : [];
    }) : [];
    nodeIds.set(id, {
      id, name: textValue(row.name) || id, path: textValue(row.path), kind: textValue(row.kind),
      community: textValue(row.community), area: textValue(row.area), language: textValue(row.language), lang: textValue(row.lang),
      degree: Math.max(0, asFinite(row.degree, asFinite(row.val, 1))),
      val: asFinite(row.val), file_count: count(row.file_count), summary: textValue(row.summary),
      line: count(row.line), entry: row.entry === true,
      boundary_hub: row.boundary_hub === true,
      boundary_count: count(row.boundary_count),
      flags,
      documentation: row.documentation === true,
      x: typeof row.x === "number" && Number.isFinite(row.x) && Math.abs(row.x) <= 1e7 ? row.x : undefined,
      y: typeof row.y === "number" && Number.isFinite(row.y) && Math.abs(row.y) <= 1e7 ? row.y : undefined,
    });
  }
  const nodesRaw = [...nodeIds.values()].filter((node): node is GraphVizNode => node !== null);
  if (nodesRaw.length > 5000) {
    nodesRaw.sort((a, b) => (b.degree ?? 0) - (a.degree ?? 0) || a.id.localeCompare(b.id));
    nodesRaw.length = 5000;
  }
  if (invalidNodes) warnings.push(`${invalidNodes} invalid or ambiguous node rows omitted.`);
  if (scanNodes < nodeRows.length) warnings.push(`Examined ${scanNodes} of ${nodeRows.length} node rows; input exceeds the processing limit.`);
  const projection = asRecord(asRecord(data.meta)?.projection);
  const omitted = count(projection?.invalid_nodes) + count(projection?.invalid_edges);
  if (omitted) warnings.push(`${omitted} invalid or unresolved graph records omitted by the index projection.`);
  const level = textValue(data.level) ?? null;
  const indexById = new Map(nodesRaw.map((n, i) => [n.id, i]));

  const links: CodeGraphModel["links"] = [];
  const linkKeys = new Set<string>();
  let invalidLinks = 0, duplicateLinks = 0;
  const scanLinks = Math.min(linkRows.length, 500_000);
  for (let i = 0; i < scanLinks; i++) {
    const row = asRecord(linkRows[i]);
    const source = textValue(row?.source), target = textValue(row?.target);
    if (!row || !source || !target || !nodeIds.get(source) || !nodeIds.get(target)) { invalidLinks++; continue; }
    const sourceIndex = indexById.get(source), targetIndex = indexById.get(target);
    if (sourceIndex == null || targetIndex == null) continue;
    const kind = textValue(row.kind);
    const key = JSON.stringify([source, target, kind ?? ""]);
    if (linkKeys.has(key)) { duplicateLinks++; continue; }
    linkKeys.add(key);
    if (links.length >= 50_000) continue;
    const confidence = typeof row.confidence === "number" && Number.isFinite(row.confidence) && row.confidence >= 0 && row.confidence <= 1 ? row.confidence : null;
    links.push({ source, target, sourceIndex, targetIndex, kind, confidence,
      resolution: textValue(row.resolution), label: textValue(row.label), evidence_count: Math.max(1, count(row.evidence_count)),
    });
  }
  if (invalidLinks) warnings.push(`${invalidLinks} invalid links or links with ambiguous endpoints omitted.`);
  if (duplicateLinks) warnings.push(`${duplicateLinks} duplicate links merged.`);
  if (scanLinks < linkRows.length) warnings.push(`Examined ${scanLinks} of ${linkRows.length} link rows; input exceeds the processing limit.`);
  const nodes = layoutNodes(nodesRaw, width, height, {
    scaleDocExtent: level === "doc",
    links,
    prevCenters: options?.prevCenters,
  });
  const nodesTotal = Math.max(nodeRows.length, counts?.nodes_total ?? 0);
  const linksTotal = Math.max(linkRows.length, counts?.links_total ?? 0);
  const effectiveCounts: GraphVizCounts | null = payload == null ? null : {
    nodes_shown: nodes.length, nodes_total: nodesTotal,
    nodes_truncated: Boolean(counts?.nodes_truncated) || nodes.length < nodesTotal,
    links_shown: links.length, links_total: linksTotal,
    max_nodes: nodeRows.length > 5000 ? 5000 : counts?.max_nodes,
  };
  const communityCounts = asRecord(data.communities);

  const grouped = new Map<string, LaidOutNode[]>();
  for (const node of nodes) {
    const name = nodeCommunity(node);
    const members = grouped.get(name) ?? [];
    members.push(node);
    grouped.set(name, members);
  }
  assignNodeLabels(nodes);
  const directories = new Map<string, string>();
  const hubs = new Map<string, string>();
  const communities: GraphCommunity[] = [...grouped].map(([name, members]) => {
    const minX = Math.min(...members.map(n => n.x - n.radius));
    const maxX = Math.max(...members.map(n => n.x + n.radius));
    const minY = Math.min(...members.map(n => n.y - n.radius));
    const maxY = Math.max(...members.map(n => n.y + n.radius));
    const x = (minX + maxX) / 2, y = (minY + maxY) / 2;
    const radius = Math.max(...members.map(n => Math.hypot(n.x - x, n.y - y) + n.radius));
    const hasCoordinates = members.some(n => {
      const raw = nodesRaw[indexById.get(n.id) ?? -1];
      return Number.isFinite(raw?.x) && Number.isFinite(raw?.y);
    });
    const caption = communityLabel(name, members);
    directories.set(name, caption.directory);
    const hub = members.reduce((best, n) => (n.degree ?? 0) > (best.degree ?? 0) || ((n.degree ?? 0) === (best.degree ?? 0) && n.id < best.id) ? n : best);
    hubs.set(name, hub.label);
    return {
      name, label: caption.label, shown: members.length,
      count: Math.max(members.length, count(communityCounts?.[name])),
      colorIndex: members[0].colorIndex,
      bounds: hasCoordinates ? null : { x, y, radius },
    };
  }).sort((a, b) => b.shown - a.shown || a.name.localeCompare(b.name));

  disambiguateCommunities(communities, directories, hubs);

  const gen = typeof data.generation_id === "number" && Number.isFinite(data.generation_id) ? data.generation_id : textValue(data.generation_id);
  return {
    nodes,
    links,
    communities,
    counts: effectiveCounts,
    level,
    warnings,
    generationId: gen == null ? null : String(gen),
  };
}
