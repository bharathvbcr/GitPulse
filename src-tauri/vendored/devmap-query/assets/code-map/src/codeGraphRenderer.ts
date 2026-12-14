/**
 * Code-graph canvas renderer: a free 2D plane, or an opt-in globe.
 *
 * Pure drawing onto a CanvasRenderingContext2D the host hands in: the host owns
 * the canvas, the frame scheduler, the theme and the language palette.
 * Hit-test kinds are symbol/file oriented: `node` | `link`.
 */

import { nodeCommunity, nodeLanguageKey } from "./graphPayload";
import { isUndirectedGraphLink } from "./graphNavigation";
import type { CodeGraphModel, LaidOutNode } from "./graphPayload";
import type { ProjectedPoint } from "./globeLayout";
import type { GraphVizNode } from "./types";
import { defaultLanguageColor, type LanguageColorFor } from "./languages";

export type CodeGraphHitKind = "node" | "link";

export interface CodeGraphHit {
  kind: CodeGraphHitKind;
  /** Node id, or `source→target` for a link. */
  id: string;
  node?: LaidOutNode;
  linkIndex?: number;
}

/**
 * Every colour the renderer draws with. The host resolves its own tokens into
 * this object (a page reads its CSS custom properties); the defaults below are neutral and
 * exist only so a host that supplies nothing still draws something legible.
 */
export interface CodeGraphTheme {
  background: string | null;
  link: string;
  linkMuted: string;
  label: string;
  selection: string;
  hover: string;
  /** Opaque plate behind a label. Falls back to `background`, then this. */
  plate: string;
  /** Community field and globe limb ink; drawn at low alpha. */
  field: string;
  dead: string;
  unwired: string;
  entry: string;
  boundary?: string;
}

export const DEFAULT_CODE_GRAPH_THEME: CodeGraphTheme = {
  background: null,
  link: "rgba(120, 140, 170, 0.45)",
  linkMuted: "rgba(120, 140, 170, 0.22)",
  label: "rgba(180, 190, 210, 0.92)",
  selection: "#3d8bfd",
  hover: "#f0ad4e",
  plate: "#171e2b",
  field: "#94a3b8",
  dead: "#e35d6a",
  unwired: "#f0ad4e",
  entry: "#34d399",
  boundary: "#a78bfa",
};

/**
 * A globe frame: the host projects the unit-sphere layout for the current
 * rotation and hands the result in screen (CSS pixel) space. Pan and scale do
 * not apply; zoom is already folded into the projection.
 */
export interface CodeGraphGlobeFrame {
  /** One projected point per `model.nodes` entry, in the same order. */
  projection: readonly ProjectedPoint[];
  cx: number;
  cy: number;
  /** Sphere radius on screen, zoom included. */
  radius: number;
}

/** Nodes within this depth of the limb are foreshortened to a sliver: unlabelled. */
export const GLOBE_LABEL_MIN_DEPTH = 0.3;
const GLOBE_BACK_ALPHA = 0.18;
const LARGE_GRAPH_LOD_THRESHOLD = 5_000;
const OVERVIEW_LINK_BUDGET = 4_000;

/** Reusable 2x2 CSS-pixel occupancy grid for zoom-out LOD deduplication. */
let lodGrid = new Uint8Array(0);
function acquireLodGrid(cells: number): Uint8Array {
  if (lodGrid.length < cells) lodGrid = new Uint8Array(cells);
  lodGrid.fill(0, 0, cells);
  return lodGrid;
}

export interface CodeGraphPaintRequest {
  model: CodeGraphModel;
  widthCss: number;
  heightCss: number;
  /** Pan offset in content space. */
  panX: number;
  panY: number;
  scale: number;
  selectedId: string | null;
  hoveredId: string | null;
  theme: CodeGraphTheme;
  /** When true, draw name labels for nodes above a size threshold. */
  showLabels?: boolean;
  matchingIds?: ReadonlySet<string> | null;
  activeCommunity?: string | null;
  /** Hard filters affect both painting and picking. Trace sets only emphasize. */
  visibleIds?: ReadonlySet<string> | null;
  traceIds?: ReadonlySet<string> | null;
  traceEdges?: ReadonlySet<number> | null;
  light?: boolean;
  /** Colour of a node's language. Defaults to the package palette. */
  colorFor?: LanguageColorFor;
  /** Globe mode: positions come from the projection and pan/scale are ignored. */
  globe?: CodeGraphGlobeFrame | null;
}

/** On-screen radius of a node: depth shrinks it toward the limb. */
function globeRadius(node: LaidOutNode, point: ProjectedPoint): number {
  return node.radius * (point.front ? 0.7 + 0.3 * point.depth : 0.6);
}

function dist2(ax: number, ay: number, bx: number, by: number): number {
  const dx = ax - bx;
  const dy = ay - by;
  return dx * dx + dy * dy;
}

/** Distance from point P to segment AB, in content space. */
function distToSegment(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
): number {
  const abx = bx - ax;
  const aby = by - ay;
  const apx = px - ax;
  const apy = py - ay;
  const ab2 = abx * abx + aby * aby;
  if (ab2 < 1e-9) return Math.sqrt(dist2(px, py, ax, ay));
  let t = (apx * abx + apy * aby) / ab2;
  t = Math.max(0, Math.min(1, t));
  return Math.sqrt(dist2(px, py, ax + t * abx, ay + t * aby));
}

function flagColor(node: LaidOutNode, theme: CodeGraphTheme): string | null {
  const flags = node.flags ?? [];
  if (flags.some((f) => f.flag === "dead")) return theme.dead;
  if (flags.some((f) => f.flag === "unwired")) return theme.unwired;
  if (flags.some((f) => f.flag === "entry") || node.entry) return theme.entry;
  if (flags.some((f) => f.flag === "boundary_hub") || node.boundary_hub) return theme.boundary ?? theme.selection;
  return null;
}

/** The node's language swatch for the theme; `colorFor` is the host's palette. */
export function getCodeGraphColor(node: GraphVizNode, light = false, colorFor: LanguageColorFor = defaultLanguageColor): string {
  return colorFor(nodeLanguageKey(node), light ? "light" : "dark");
}

export function paintCodeGraph(
  ctx: CanvasRenderingContext2D,
  req: CodeGraphPaintRequest,
): void {
  const { model, widthCss, heightCss, theme } = req;
  const globe = req.globe ?? null;
  const proj = globe?.projection ?? null;
  const buf = model.buffers && model.buffers.nodeCount === model.nodes.length ? model.buffers : null;
  const bufX = buf ? buf.x : null;
  const bufY = buf ? buf.y : null;
  const bufR = buf ? buf.radius : null;
  const linkBuf = buf && buf.linkCount === model.links.length ? buf : null;
  // Globe positions are already screen pixels: identity pan/scale.
  const panX = globe ? 0 : req.panX, panY = globe ? 0 : req.panY, scale = globe ? 1 : req.scale;
  const left = -panX / scale, right = (widthCss - panX) / scale;
  const top = -panY / scale, bottom = (heightCss - panY) / scale;
  const outside = (minX: number, minY: number, maxX: number, maxY: number) =>
    maxX < left || minX > right || maxY < top || minY > bottom;
  const nx = (i: number) => proj ? proj[i].x : (bufX ? bufX[i] : model.nodes[i].x);
  const ny = (i: number) => proj ? proj[i].y : (bufY ? bufY[i] : model.nodes[i].y);
  const isFront = (i: number) => !proj || proj[i].front;
  const nr = (i: number) => proj ? globeRadius(model.nodes[i], proj[i]) : (bufR ? bufR[i] : model.nodes[i].radius);
  ctx.save();
  if (theme.background) {
    ctx.fillStyle = theme.background;
    ctx.fillRect(0, 0, widthCss, heightCss);
  } else ctx.clearRect(0, 0, widthCss, heightCss);
  ctx.translate(panX, panY);
  ctx.scale(scale, scale);

  const focus = req.selectedId || req.hoveredId;
  const neighbors = new Set<string>();
  if (focus && !req.traceIds) {
    neighbors.add(focus);
    for (const link of model.links) {
      if (link.source === focus) neighbors.add(link.target);
      if (link.target === focus) neighbors.add(link.source);
    }
  }
  const emphasized = (node: LaidOutNode) => req.traceIds ? req.traceIds.has(node.id) : focus ? neighbors.has(node.id) :
    (!req.activeCommunity || nodeCommunity(node) === req.activeCommunity) &&
    (!req.matchingIds || req.matchingIds.has(node.id));
  const occupied: Array<{ x: number; y: number; w: number; h: number }> = [];
  const label = (text: string, x: number, y: number, priority = false) => {
    const short = text.length > 32 ? text.slice(0, 29) + "…" : text;
    const w = short.length * 6.7 / scale + 10 / scale, h = 18 / scale;
    const box = { x: x - w / 2, y, w, h };
    if (!priority && occupied.some(b => box.x < b.x + b.w && box.x + w > b.x && y < b.y + b.h && y + h > b.y)) return;
    occupied.push(box);
    ctx.fillStyle = theme.background || theme.plate;
    ctx.fillRect(box.x, y, w, h);
    ctx.fillStyle = theme.label;
    ctx.font = `${priority ? "600 " : ""}${11 / scale}px ui-monospace, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "top";
    ctx.fillText(short, x, y + 3 / scale);
  };

  const visibleCommunities = new Map<string, number>();
  if (req.visibleIds) for (const node of model.nodes) {
    if (req.visibleIds.has(node.id)) {
      const name = nodeCommunity(node);
      visibleCommunities.set(name, (visibleCommunities.get(name) ?? 0) + 1);
    }
  }

  if (globe) {
    // The limb: a faint outline so the sphere reads as a sphere.
    ctx.globalAlpha = 0.35;
    ctx.beginPath();
    ctx.arc(globe.cx, globe.cy, globe.radius, 0, Math.PI * 2);
    ctx.strokeStyle = theme.field;
    ctx.lineWidth = 1;
    ctx.stroke();
    ctx.globalAlpha = 1;
  } else {
    // Subtle group fields keep disconnected files understandable without
    // inventing edges. Captions use paths while the legend retains group IDs.
    for (const group of model.communities) {
      if (!group.bounds || group.shown < 2) continue;
      const visibleCount = req.visibleIds ? visibleCommunities.get(group.name) ?? 0 : group.shown;
      if (!visibleCount) continue;
      const { x, y, radius } = group.bounds;
      const pad = 30 / scale;
      if (outside(x - radius - pad, y - radius - pad, x + radius + pad, y + radius + pad)) continue;
      const dim = req.activeCommunity && req.activeCommunity !== group.name ? 0.25 : 1;
      ctx.beginPath();
      ctx.arc(x, y, radius + 12 / scale, 0, Math.PI * 2);
      ctx.fillStyle = theme.field;
      ctx.globalAlpha = dim * 0.035;
      ctx.fill();
      ctx.strokeStyle = theme.field;
      ctx.globalAlpha = dim * 0.14;
      ctx.lineWidth = 1 / scale;
      ctx.stroke();
      ctx.globalAlpha = 1;
      if (radius * scale > 28 && occupied.length < 40 && y - radius >= top && y - radius <= bottom) label(`${group.label} · ${visibleCount}`, x, y - radius - 26 / scale);
    }
  }
  ctx.globalAlpha = 1;

  const paintNode = (i: number) => {
    const node = model.nodes[i];
    if (req.visibleIds && !req.visibleIds.has(node.id)) return;
    const x = nx(i), y = ny(i), r = nr(i);
    const pad = r + 6 / scale;
    if (outside(x - pad, y - pad, x + pad, y + pad)) return;
    const selected = req.selectedId === node.id, hovered = req.hoveredId === node.id;
    const color = getCodeGraphColor(node, req.light, req.colorFor);
    const front = isFront(i);
    const lit = emphasized(node);
    ctx.globalAlpha = front ? (lit ? 1 : 0.16) : (lit ? GLOBE_BACK_ALPHA : GLOBE_BACK_ALPHA / 2);
    if (selected || hovered) {
      ctx.beginPath();
      ctx.arc(x, y, r + 5 / scale, 0, Math.PI * 2);
      ctx.fillStyle = color + "30";
      ctx.fill();
    }
    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
    const flag = flagColor(node, theme);
    if (selected || hovered || flag) {
      ctx.strokeStyle = selected || hovered ? theme.selection : flag || color;
      ctx.lineWidth = (selected || hovered ? 2 : 1.5) / scale;
      ctx.stroke();
    }
  };

  const paintLinks = () => {
    const overviewAlpha = Math.min(0.35, Math.max(0.018, 0.7 / (1 + model.links.length / Math.max(1, model.nodes.length))));
    for (const [linkIndex, link] of model.links.entries()) {
      const a = model.nodes[link.sourceIndex], b = model.nodes[link.targetIndex];
      if (!a || !b) continue;
      if (req.visibleIds && (!req.visibleIds.has(a.id) || !req.visibleIds.has(b.id))) continue;
      const ax = nx(link.sourceIndex), ay = ny(link.sourceIndex), bx = nx(link.targetIndex), by = ny(link.targetIndex);
      const pad = 8 / scale;
      if (outside(Math.min(ax,bx)-pad, Math.min(ay,by)-pad, Math.max(ax,bx)+pad, Math.max(ay,by)+pad)) continue;
      const active = req.traceEdges ? req.traceEdges.has(linkIndex) : focus === a.id || focus === b.id;
      const bothFront = isFront(link.sourceIndex) && isFront(link.targetIndex);
      // Quiet overview edges only exist on the visible hemisphere; a traced or
      // selected edge that wraps round the back stays, faintly.
      if (globe && !bothFront && !active) continue;
      const visible = emphasized(a) && emphasized(b);
      // Dense overviews need quiet edges; selecting a node reveals its full
      // neighborhood. All relationships remain available for inspection.
      ctx.globalAlpha = (active ? 0.9 : (visible ? overviewAlpha : 0.025)) * (bothFront ? 1 : 0.3);
      ctx.beginPath();
      ctx.moveTo(ax, ay);
      ctx.lineTo(bx, by);
      ctx.strokeStyle = active ? getCodeGraphColor(a, req.light, req.colorFor) : theme.linkMuted;
      ctx.lineWidth = (active ? 1.7 : 0.7) / scale;
      ctx.stroke();
      if (active && !isUndirectedGraphLink(link)) {
        const angle = Math.atan2(by - ay, bx - ax);
        const tipX = bx - Math.cos(angle) * (nr(link.targetIndex) + 2 / scale);
        const tipY = by - Math.sin(angle) * (nr(link.targetIndex) + 2 / scale);
        ctx.beginPath();
        ctx.moveTo(tipX - Math.cos(angle - 0.5) * 6 / scale, tipY - Math.sin(angle - 0.5) * 6 / scale);
        ctx.lineTo(tipX, tipY);
        ctx.lineTo(tipX - Math.cos(angle + 0.5) * 6 / scale, tipY - Math.sin(angle + 0.5) * 6 / scale);
        ctx.stroke();
      }
    }
  };

  const useLargeFlatLod = !globe && bufX !== null && bufY !== null && bufR !== null && model.nodes.length > LARGE_GRAPH_LOD_THRESHOLD;

  const paintLinksLargeFlat = () => {
    const srcBuf = linkBuf ? linkBuf.sourceIndex : null;
    const tgtBuf = linkBuf ? linkBuf.targetIndex : null;
    const totalLinks = model.links.length;
    if (totalLinks === 0 || !bufX || !bufY) return;
    const overviewAlpha = Math.min(0.35, Math.max(0.018, 0.7 / (1 + totalLinks / Math.max(1, model.nodes.length))));
    const pad = 8 / scale;
    const minLen2 = (2 / scale) ** 2;
    const stride = totalLinks > OVERVIEW_LINK_BUDGET ? Math.max(1, Math.floor(totalLinks / OVERVIEW_LINK_BUDGET)) : 1;
    const activeIndices: number[] = [];

    // Batched overview edges with frustum culling, sub-pixel culling, and zoom-based LOD stride.
    ctx.globalAlpha = overviewAlpha;
    ctx.strokeStyle = theme.linkMuted;
    ctx.lineWidth = 0.7 / scale;
    ctx.beginPath();
    let overviewCount = 0;
    for (let i = 0; i < totalLinks; i++) {
      const si = srcBuf ? srcBuf[i] : model.links[i].sourceIndex;
      const ti = tgtBuf ? tgtBuf[i] : model.links[i].targetIndex;
      const a = model.nodes[si], b = model.nodes[ti];
      if (!a || !b) continue;
      if (req.visibleIds && (!req.visibleIds.has(a.id) || !req.visibleIds.has(b.id))) continue;
      const ax = bufX[si], ay = bufY[si], bx = bufX[ti], by = bufY[ti];
      const minX = ax < bx ? ax : bx, maxX = ax > bx ? ax : bx;
      const minY = ay < by ? ay : by, maxY = ay > by ? ay : by;
      if (maxX + pad < left || minX - pad > right || maxY + pad < top || minY - pad > bottom) continue;
      const active = req.traceEdges ? req.traceEdges.has(i) : focus === a.id || focus === b.id;
      if (active) {
        activeIndices.push(i);
        continue;
      }
      if (stride > 1 && (i % stride) !== 0) continue;
      const dx = bx - ax, dy = by - ay;
      if (dx * dx + dy * dy < minLen2) continue;
      if (overviewCount >= OVERVIEW_LINK_BUDGET) continue;
      ctx.moveTo(ax, ay);
      ctx.lineTo(bx, by);
      overviewCount++;
    }
    if (overviewCount > 0) ctx.stroke();

    // Active / traced links always paint in full detail with arrowheads.
    for (let k = 0; k < activeIndices.length; k++) {
      const i = activeIndices[k];
      const link = model.links[i];
      const si = srcBuf ? srcBuf[i] : link.sourceIndex;
      const ti = tgtBuf ? tgtBuf[i] : link.targetIndex;
      const a = model.nodes[si];
      const ax = bufX[si], ay = bufY[si], bx = bufX[ti], by = bufY[ti];
      ctx.globalAlpha = 0.9;
      ctx.beginPath();
      ctx.moveTo(ax, ay);
      ctx.lineTo(bx, by);
      ctx.strokeStyle = getCodeGraphColor(a, req.light, req.colorFor);
      ctx.lineWidth = 1.7 / scale;
      ctx.stroke();
      if (!isUndirectedGraphLink(link)) {
        const angle = Math.atan2(by - ay, bx - ax);
        const tipX = bx - Math.cos(angle) * (bufR![ti] + 2 / scale);
        const tipY = by - Math.sin(angle) * (bufR![ti] + 2 / scale);
        ctx.beginPath();
        ctx.moveTo(tipX - Math.cos(angle - 0.5) * 6 / scale, tipY - Math.sin(angle - 0.5) * 6 / scale);
        ctx.lineTo(tipX, tipY);
        ctx.lineTo(tipX - Math.cos(angle + 0.5) * 6 / scale, tipY - Math.sin(angle + 0.5) * 6 / scale);
        ctx.stroke();
      }
    }
  };

  const paintNodesLargeFlat = () => {
    if (!bufX || !bufY || !bufR) return;
    const gridW = Math.max(1, Math.ceil(widthCss / 2));
    const gridH = Math.max(1, Math.ceil(heightCss / 2));
    const grid = acquireLodGrid(gridW * gridH);
    const padScale = 6 / scale;
    const nCount = model.nodes.length;
    const focusedIndices: number[] = [];

    for (let i = 0; i < nCount; i++) {
      const px: number = bufX[i];
      const py: number = bufY[i];
      const pr: number = bufR[i];
      const pad = pr + padScale;
      if (px + pad < left || px - pad > right || py + pad < top || py - pad > bottom) continue;
      const node = model.nodes[i];
      if (req.visibleIds && !req.visibleIds.has(node.id)) continue;
      const selected = req.selectedId === node.id, hovered = req.hoveredId === node.id;
      if (selected || hovered) {
        focusedIndices.push(i);
        continue;
      }
      const screenR = pr * scale;
      const lit = emphasized(node);
      if (screenR < 1.5 && (!focus || !lit)) {
        const cellX: number = ((px * scale + panX) * 0.5) | 0;
        const cellY: number = ((py * scale + panY) * 0.5) | 0;
        if (cellX >= 0 && cellX < gridW && cellY >= 0 && cellY < gridH) {
          const cell = cellY * gridW + cellX;
          if (grid[cell] !== 0) continue;
          grid[cell] = 1;
        }
        ctx.globalAlpha = lit ? 1 : 0.16;
        ctx.fillStyle = getCodeGraphColor(node, req.light, req.colorFor);
        ctx.fillRect(px - pr, py - pr, pr * 2, pr * 2);
        continue;
      }
      const color = getCodeGraphColor(node, req.light, req.colorFor);
      ctx.globalAlpha = lit ? 1 : 0.16;
      ctx.beginPath();
      ctx.arc(px, py, pr, 0, Math.PI * 2);
      ctx.fillStyle = color;
      ctx.fill();
      const flag = flagColor(node, theme);
      if (flag) {
        ctx.strokeStyle = flag;
        ctx.lineWidth = 1.5 / scale;
        ctx.stroke();
      }
    }
    for (let k = 0; k < focusedIndices.length; k++) paintNode(focusedIndices[k]);
  };

  if (globe) {
    // Back to front: the far hemisphere first, its edges and the near
    // hemisphere over it.
    for (let i = 0; i < model.nodes.length; i++) if (!isFront(i)) paintNode(i);
    paintLinks();
    for (let i = 0; i < model.nodes.length; i++) if (isFront(i)) paintNode(i);
  } else if (useLargeFlatLod) {
    paintLinksLargeFlat();
    paintNodesLargeFlat();
  } else {
    paintLinks();
    for (let i = 0; i < model.nodes.length; i++) paintNode(i);
  }
  ctx.globalAlpha = 1;

  if (globe && proj) {
    // Cap captions replace the flat community outlines: one per group whose
    // members mostly face the viewer, at their visible centre.
    const caps = new Map<string, { n: number; front: number; x: number; y: number }>();
    for (let i = 0; i < model.nodes.length; i++) {
      const node = model.nodes[i];
      if (req.visibleIds && !req.visibleIds.has(node.id)) continue;
      const key = nodeCommunity(node);
      const cap = caps.get(key) ?? { n: 0, front: 0, x: 0, y: 0 };
      cap.n++;
      if (proj[i].depth > GLOBE_LABEL_MIN_DEPTH) { cap.front++; cap.x += proj[i].x; cap.y += proj[i].y; }
      caps.set(key, cap);
    }
    const ordered = model.communities.filter(g => caps.has(g.name)).sort((a, b) => (caps.get(b.name)?.n ?? 0) - (caps.get(a.name)?.n ?? 0));
    for (const group of ordered.slice(0, 24)) {
      const cap = caps.get(group.name);
      if (!cap || cap.front === 0 || cap.front * 2 < cap.n) continue;
      if (req.activeCommunity && req.activeCommunity !== group.name) continue;
      label(`${group.label} · ${cap.n}`, cap.x / cap.front, cap.y / cap.front - 9);
    }
  }

  // Selected/hovered labels survive density suppression; ordinary labels are
  // collision-checked and bounded so zooming into a large repo stays readable.
  // Back-face and limb-hugging nodes are never labelled.
  const candidates: LaidOutNode[] = [];
  const index = new Map<string, number>();
  for (let i = 0; i < model.nodes.length; i++) {
    const n = model.nodes[i];
    if (req.visibleIds && !req.visibleIds.has(n.id)) continue;
    if (proj && proj[i].depth <= GLOBE_LABEL_MIN_DEPTH) continue;
    const x = nx(i) * scale + panX, y = ny(i) * scale + panY;
    if (x >= 0 && x <= widthCss && y >= 0 && y <= heightCss &&
      (n.id === focus || n.id === req.hoveredId ||
      (req.showLabels !== false && emphasized(n) && (Boolean(focus) || model.nodes.length <= 40 || scale >= 1.8 || n.radius >= 6)))) {
      candidates.push(n);
      index.set(n.id, i);
    }
  }
  candidates.sort((a, b) => Number(b.id === focus) - Number(a.id === focus) || b.radius - a.radius);
  for (const node of candidates.slice(0, 80)) {
    const i = index.get(node.id) ?? 0;
    label(node.label || node.name || node.id, nx(i), ny(i) + nr(i) + 5 / scale, node.id === focus || node.id === req.selectedId);
  }
  ctx.restore();
}

/**
 * Hit-test in CSS pixel space (same as the canvas element's client coords
 * relative to its top-left). Converts through pan/scale into content space.
 * In globe mode pass pan 0 / scale 1 and the frame: back-hemisphere nodes and
 * links are never hit.
 */
export function hitTestCodeGraph(
  model: CodeGraphModel,
  cssX: number,
  cssY: number,
  panX: number,
  panY: number,
  scale: number,
  visibleIds?: ReadonlySet<string> | null,
  globe?: CodeGraphGlobeFrame | null,
): CodeGraphHit | null {
  const proj = globe?.projection ?? null;
  // Globe positions are screen pixels already: pan and scale do not apply.
  if (globe) { panX = 0; panY = 0; scale = 1; }
  if (!Number.isFinite(scale) || scale <= 0) return null;
  const x = (cssX - panX) / scale;
  const y = (cssY - panY) / scale;

  // Pick the nearest center within a usable CSS-pixel target. Reverse draw
  // order breaks ties, but a neighbor's padding cannot steal a direct hit.
  const buf = !proj && model.buffers && model.buffers.nodeCount === model.nodes.length ? model.buffers : null;
  const bufX = buf ? buf.x : null;
  const bufY = buf ? buf.y : null;
  const bufR = buf ? buf.radius : null;
  const minHitR = 5 / scale;
  const padHitR = 2 / scale;
  let nearest: LaidOutNode | null = null;
  let nearestDistance = Infinity;
  for (let i = model.nodes.length - 1; i >= 0; i--) {
    if (proj && !proj[i].front) continue;
    const px = proj ? proj[i].x : (bufX ? bufX[i] : model.nodes[i].x);
    const py = proj ? proj[i].y : (bufY ? bufY[i] : model.nodes[i].y);
    const radius = proj ? globeRadius(model.nodes[i], proj[i]) : (bufR ? bufR[i] : model.nodes[i].radius);
    const r = (radius > minHitR ? radius : minHitR) + padHitR;
    const dx = x - px;
    if (dx > r || dx < -r) continue;
    const dy = y - py;
    if (dy > r || dy < -r) continue;
    const node = model.nodes[i];
    if (visibleIds && !visibleIds.has(node.id)) continue;
    const distance = dx * dx + dy * dy;
    if (distance <= r * r && distance < nearestDistance) {
      nearest = node;
      nearestDistance = distance;
    }
  }
  if (nearest) return { kind: "node", id: nearest.id, node: nearest };

  // Links — thicker pick tolerance in content space.
  const linkTol = 4 / scale;
  for (let i = 0; i < model.links.length; i++) {
    const link = model.links[i];
    const si = link.sourceIndex, ti = link.targetIndex;
    const a = model.nodes[si];
    const b = model.nodes[ti];
    if (!a || !b) continue;
    if (proj && !(proj[si].front && proj[ti].front)) continue;
    const ax = proj ? proj[si].x : (bufX ? bufX[si] : a.x);
    const ay = proj ? proj[si].y : (bufY ? bufY[si] : a.y);
    const bx = proj ? proj[ti].x : (bufX ? bufX[ti] : b.x);
    const by = proj ? proj[ti].y : (bufY ? bufY[ti] : b.y);
    const minX = ax < bx ? ax : bx, maxX = ax > bx ? ax : bx;
    if (x < minX - linkTol || x > maxX + linkTol) continue;
    const minY = ay < by ? ay : by, maxY = ay > by ? ay : by;
    if (y < minY - linkTol || y > maxY + linkTol) continue;
    if (visibleIds && (!visibleIds.has(a.id) || !visibleIds.has(b.id))) continue;
    if (distToSegment(x, y, ax, ay, bx, by) <= linkTol) {
      return {
        kind: "link",
        id: `${link.source}→${link.target}`,
        linkIndex: i,
      };
    }
  }

  return null;
}
