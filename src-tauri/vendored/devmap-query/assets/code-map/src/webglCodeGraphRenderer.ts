/**
 * Zero-dependency WebGL2 instanced SDF circle + instanced gl.LINES renderer
 * with an automatic batched Canvas2D fallback for software GL or devices
 * without hardware-accelerated WebGL2.
 *
 * Memory layout (strictly bounded):
 *   - Nodes: 12 B (x, y, radius f32) + 4 B (fill u8x4) + 4 B (flag u8x4)
 *          + 4 B (state u8x4) = 24 bytes/node (< 48 B budget).
 *   - Edges: 16 B (ax, ay, bx, by f32) + 4 B (rgba u8x4) = 20 bytes/edge (< 24 B budget).
 *   - 100k nodes + 150k edges = 5.4 MB GPU memory (< 12 MB budget).
 */

import {
  GLOBE_LABEL_MIN_DEPTH,
  getCodeGraphColor,
  type CodeGraphPaintRequest,
  type CodeGraphTheme,
} from "./codeGraphRenderer";
import { isUndirectedGraphLink } from "./graphNavigation";
import { nodeCommunity, type CodeGraphModel, type LaidOutNode } from "./graphPayload";
import type { ProjectedPoint } from "./globeLayout";
import type { LanguageColorFor } from "./languages";

export type CodeGraphRendererMode = "auto" | "webgl2" | "2d";
export type CodeGraphRendererBackend = "webgl2" | "2d";

export interface SoftwareWebGLInfo {
  software: boolean;
  renderer: string;
  vendor: string;
}

export interface CodeGraphRendererStats {
  backend: CodeGraphRendererBackend;
  softwareWebGL: boolean;
  rendererInfo: string;
  nodeCount: number;
  edgeCount: number;
  gpuBytes: number;
  geometryUploads: number;
  stateUploads: number;
}

export interface CodeGraphRendererOptions {
  /** Backing WebGL2 canvas stacked behind `overlayCanvas`. Optional; when omitted, uses batched 2D. */
  glCanvas?: HTMLCanvasElement | null;
  /** Interactive 2D canvas: draws labels/fields/limb in WebGL2 mode, or full batched 2D fallback. */
  overlayCanvas: HTMLCanvasElement;
  /** Selection policy. Defaults to `"auto"`. */
  mode?: CodeGraphRendererMode;
  /** Minimum node count before `"auto"` promotes to hardware WebGL2. Defaults to `500`. */
  webglNodeThreshold?: number;
  /** Allow WebGL2 even on detected software rasterizers (for parity testing). Defaults to `false`. */
  allowSoftwareWebGL?: boolean;
  /** Optional host 2D context acquirer (e.g. Waylode's `acquireGpu2dContext`). */
  acquire2dContext?: (canvas: HTMLCanvasElement) => CanvasRenderingContext2D | null;
  /** Called whenever the active backend switches between `"webgl2"` and `"2d"`. */
  onBackendChange?: (backend: CodeGraphRendererBackend) => void;
}

export interface CodeGraphRenderer {
  paint(req: CodeGraphPaintRequest, dpr?: number): void;
  getBackend(): CodeGraphRendererBackend;
  isSoftwareWebGL(): boolean;
  getStats(): CodeGraphRendererStats;
  handleContextLost(): void;
  handleContextRestored(): void;
  destroy(): void;
}

export const DEFAULT_WEBGL_NODE_THRESHOLD = 500;
export const WEBGL_NODE_BYTES_PER_INSTANCE = 24;
export const WEBGL_EDGE_BYTES_PER_INSTANCE = 20;

const GLOBE_BACK_ALPHA = 0.18;
const TWO_PI = Math.PI * 2;
const SOFTWARE_GL_RE =
  /swiftshader|llvmpipe|softpipe|lavapipe|basic render driver|microsoft basic|mesa offscreen|software/i;

/** Parse `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, `rgba(...)` into normalized `[r,g,b,a]`. */
export function parseCssColor(css: string): [number, number, number, number] {
  const s = css.trim();
  if (s[0] === "#") {
    const h = s.slice(1);
    const n = h.length;
    if (n === 3 || n === 4) {
      return [
        parseInt(h[0] + h[0], 16) / 255,
        parseInt(h[1] + h[1], 16) / 255,
        parseInt(h[2] + h[2], 16) / 255,
        n === 4 ? parseInt(h[3] + h[3], 16) / 255 : 1,
      ];
    }
    if (n === 6 || n === 8) {
      return [
        parseInt(h.slice(0, 2), 16) / 255,
        parseInt(h.slice(2, 4), 16) / 255,
        parseInt(h.slice(4, 6), 16) / 255,
        n === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1,
      ];
    }
  }
  const m = s.match(/^rgba?\(\s*([\d.]+)(%?)\s*[,\s]\s*([\d.]+)(%?)\s*[,\s]\s*([\d.]+)(%?)(?:\s*[,/]\s*([\d.]+)(%?))?\s*\)$/i);
  if (m) {
    const c = (v: string, p: string) => Math.max(0, Math.min(1, p ? Number(v) / 100 : Number(v) / 255));
    const a = m[7] !== undefined ? Math.max(0, Math.min(1, m[8] ? Number(m[7]) / 100 : Number(m[7]))) : 1;
    return [c(m[1], m[2]), c(m[3], m[4]), c(m[5], m[6]), a];
  }
  return [0.58, 0.64, 0.72, 1];
}

const toByte = (n: number) => Math.max(0, Math.min(255, Math.round(n * 255)));

/** Detect software WebGL2 rasterizers (SwiftShader, llvmpipe, Basic Render Driver, etc.). */
export function detectSoftwareWebGL(gl: WebGL2RenderingContext): SoftwareWebGLInfo {
  let renderer = "";
  let vendor = "";
  try {
    const ext = gl.getExtension("WEBGL_debug_renderer_info");
    if (ext) {
      renderer = String(gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) ?? "");
      vendor = String(gl.getParameter(ext.UNMASKED_VENDOR_WEBGL) ?? "");
    }
    if (!renderer) renderer = String(gl.getParameter(gl.RENDERER) ?? "");
    if (!vendor) vendor = String(gl.getParameter(gl.VENDOR) ?? "");
  } catch {
    return { software: true, renderer: "", vendor: "" };
  }
  return { software: SOFTWARE_GL_RE.test(`${vendor} ${renderer}`), renderer, vendor };
}

function globeRadius(node: LaidOutNode, pt: ProjectedPoint): number {
  return node.radius * (pt.front ? 0.7 + 0.3 * pt.depth : 0.6);
}

function flagColor(node: LaidOutNode, theme: CodeGraphTheme): string | null {
  const flags = node.flags ?? [];
  if (flags.some((f) => f.flag === "dead")) return theme.dead;
  if (flags.some((f) => f.flag === "unwired")) return theme.unwired;
  if (flags.some((f) => f.flag === "entry") || node.entry) return theme.entry;
  if (flags.some((f) => f.flag === "boundary_hub") || (node as { boundary_hub?: boolean }).boundary_hub) {
    return (theme as { boundary?: string }).boundary ?? theme.selection;
  }
  return null;
}

function computeNeighbors(model: CodeGraphModel, focus: string | null, traceIds?: ReadonlySet<string> | null): Set<string> | null {
  if (!focus || traceIds) return null;
  const set = new Set<string>([focus]);
  for (let i = 0; i < model.links.length; i++) {
    const l = model.links[i];
    if (l.source === focus) set.add(l.target);
    if (l.target === focus) set.add(l.source);
  }
  return set;
}

function isEmphasized(node: LaidOutNode, req: CodeGraphPaintRequest, focus: string | null, neighbors: Set<string> | null): boolean {
  if (req.traceIds) return req.traceIds.has(node.id);
  if (focus) return neighbors ? neighbors.has(node.id) : false;
  return (!req.activeCommunity || nodeCommunity(node) === req.activeCommunity) && (!req.matchingIds || req.matchingIds.has(node.id));
}

function drawArrowhead(ctx: CanvasRenderingContext2D, ax: number, ay: number, bx: number, by: number, tr: number, scale: number): void {
  const ang = Math.atan2(by - ay, bx - ax);
  const tx = bx - Math.cos(ang) * (tr + 2 / scale);
  const ty = by - Math.sin(ang) * (tr + 2 / scale);
  const len = 6 / scale;
  ctx.moveTo(tx - Math.cos(ang - 0.5) * len, ty - Math.sin(ang - 0.5) * len);
  ctx.lineTo(tx, ty);
  ctx.lineTo(tx - Math.cos(ang + 0.5) * len, ty - Math.sin(ang + 0.5) * len);
}

/**
 * Draw community fields, globe limb outline, active directed arrowheads (when
 * requested by WebGL2 mode), and collision-checked labels onto a transparent 2D
 * canvas stacked above the WebGL2 canvas.
 */
export function paintCodeGraphOverlay(
  ctx: CanvasRenderingContext2D,
  req: CodeGraphPaintRequest,
  clearFirst = true,
  precomputedNeighbors?: Set<string> | null,
  drawActiveArrows = false,
): void {
  const { model, widthCss, heightCss, theme } = req;
  const globe = req.globe ?? null;
  const proj = globe?.projection ?? null;
  const panX = globe ? 0 : req.panX;
  const panY = globe ? 0 : req.panY;
  const scale = globe ? 1 : req.scale;
  const left = -panX / scale;
  const right = (widthCss - panX) / scale;
  const top = -panY / scale;
  const bottom = (heightCss - panY) / scale;

  ctx.save();
  if (clearFirst) ctx.clearRect(0, 0, widthCss, heightCss);
  ctx.translate(panX, panY);
  ctx.scale(scale, scale);

  const focus = req.selectedId || req.hoveredId;
  const neighbors = precomputedNeighbors !== undefined ? precomputedNeighbors : computeNeighbors(model, focus, req.traceIds);

  const occupied: Array<{ x: number; y: number; w: number; h: number }> = [];
  const label = (text: string, x: number, y: number, priority = false) => {
    const short = text.length > 32 ? text.slice(0, 29) + "…" : text;
    const w = (short.length * 6.7 + 10) / scale;
    const h = 18 / scale;
    const bx = x - w / 2;
    if (!priority && occupied.some((b) => bx < b.x + b.w && bx + w > b.x && y < b.y + b.h && y + h > b.y)) return;
    occupied.push({ x: bx, y, w, h });
    ctx.fillStyle = theme.background || theme.plate;
    ctx.fillRect(bx, y, w, h);
    ctx.fillStyle = theme.label;
    ctx.font = `${priority ? "600 " : ""}${11 / scale}px ui-monospace, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "top";
    ctx.fillText(short, x, y + 3 / scale);
  };

  if (globe) {
    ctx.globalAlpha = 0.35;
    ctx.beginPath();
    ctx.arc(globe.cx, globe.cy, globe.radius, 0, TWO_PI);
    ctx.strokeStyle = theme.field;
    ctx.lineWidth = 1;
    ctx.stroke();
    ctx.globalAlpha = 1;

    if (proj) {
      const caps = new Map<string, { n: number; front: number; x: number; y: number }>();
      for (let i = 0; i < model.nodes.length; i++) {
        const node = model.nodes[i];
        if (req.visibleIds && !req.visibleIds.has(node.id)) continue;
        const key = nodeCommunity(node);
        const cap = caps.get(key) ?? { n: 0, front: 0, x: 0, y: 0 };
        cap.n++;
        if (proj[i].depth > GLOBE_LABEL_MIN_DEPTH) {
          cap.front++;
          cap.x += proj[i].x;
          cap.y += proj[i].y;
        }
        caps.set(key, cap);
      }
      const ordered = model.communities
        .filter((g) => caps.has(g.name))
        .sort((a, b) => (caps.get(b.name)?.n ?? 0) - (caps.get(a.name)?.n ?? 0));
      for (const g of ordered.slice(0, 24)) {
        const cap = caps.get(g.name);
        if (!cap || cap.front === 0 || cap.front * 2 < cap.n) continue;
        if (req.activeCommunity && req.activeCommunity !== g.name) continue;
        label(`${g.label} · ${cap.n}`, cap.x / cap.front, cap.y / cap.front - 9);
      }
    }
  } else if (model.communities.length > 0) {
    const visCom = new Map<string, number>();
    if (req.visibleIds) {
      for (let i = 0; i < model.nodes.length; i++) {
        const n = model.nodes[i];
        if (req.visibleIds.has(n.id)) {
          const k = nodeCommunity(n);
          visCom.set(k, (visCom.get(k) ?? 0) + 1);
        }
      }
    }
    for (const g of model.communities) {
      if (!g.bounds || g.shown < 2) continue;
      const vc = req.visibleIds ? visCom.get(g.name) ?? 0 : g.shown;
      if (!vc) continue;
      const { x, y, radius: r } = g.bounds;
      const pad = 30 / scale;
      if (x + r + pad < left || x - r - pad > right || y + r + pad < top || y - r - pad > bottom) continue;
      const dim = req.activeCommunity && req.activeCommunity !== g.name ? 0.25 : 1;
      ctx.beginPath();
      ctx.arc(x, y, r + 12 / scale, 0, TWO_PI);
      ctx.fillStyle = theme.field;
      ctx.globalAlpha = dim * 0.035;
      ctx.fill();
      ctx.strokeStyle = theme.field;
      ctx.globalAlpha = dim * 0.14;
      ctx.lineWidth = 1 / scale;
      ctx.stroke();
      ctx.globalAlpha = 1;
      if (r * scale > 28 && occupied.length < 40 && y - r >= top && y - r <= bottom) {
        label(`${g.label} · ${vc}`, x, y - r - 26 / scale);
      }
    }
  }

  if (drawActiveArrows && (focus || req.traceEdges)) {
    ctx.lineWidth = 1.7 / scale;
    for (let i = 0; i < model.links.length; i++) {
      const link = model.links[i];
      const a = model.nodes[link.sourceIndex];
      const b = model.nodes[link.targetIndex];
      if (!a || !b || isUndirectedGraphLink(link)) continue;
      if (req.visibleIds && (!req.visibleIds.has(a.id) || !req.visibleIds.has(b.id))) continue;
      const active = req.traceEdges ? req.traceEdges.has(i) : focus === a.id || focus === b.id;
      if (!active) continue;
      const ax = proj ? proj[link.sourceIndex].x : a.x;
      const ay = proj ? proj[link.sourceIndex].y : a.y;
      const bx = proj ? proj[link.targetIndex].x : b.x;
      const by = proj ? proj[link.targetIndex].y : b.y;
      const pad = 8 / scale;
      if (Math.max(ax, bx) + pad < left || Math.min(ax, bx) - pad > right || Math.max(ay, by) + pad < top || Math.min(ay, by) - pad > bottom) continue;
      const bothFront = !proj || (proj[link.sourceIndex].front && proj[link.targetIndex].front);
      ctx.globalAlpha = 0.9 * (bothFront ? 1 : 0.3);
      ctx.strokeStyle = getCodeGraphColor(a, req.light, req.colorFor);
      ctx.beginPath();
      drawArrowhead(ctx, ax, ay, bx, by, proj ? globeRadius(b, proj[link.targetIndex]) : b.radius, scale);
      ctx.stroke();
    }
  }

  ctx.globalAlpha = 1;
  const candidates: LaidOutNode[] = [];
  const index = new Map<string, number>();
  const allowReg = req.showLabels !== false;
  const small = model.nodes.length <= 40;
  const zoomed = scale >= 1.8;
  for (let i = 0; i < model.nodes.length; i++) {
    const n = model.nodes[i];
    if (req.visibleIds && !req.visibleIds.has(n.id)) continue;
    if (proj && proj[i].depth <= GLOBE_LABEL_MIN_DEPTH) continue;
    const prio = n.id === focus || n.id === req.hoveredId;
    if (!prio && (!allowReg || (!focus && !small && !zoomed && n.radius < 6))) continue;
    const px = proj ? proj[i].x : n.x;
    const py = proj ? proj[i].y : n.y;
    const sx = px * scale + panX;
    const sy = py * scale + panY;
    if (sx < 0 || sx > widthCss || sy < 0 || sy > heightCss) continue;
    if (prio || isEmphasized(n, req, focus, neighbors)) {
      candidates.push(n);
      index.set(n.id, i);
    }
  }
  candidates.sort((a, b) => Number(b.id === focus) - Number(a.id === focus) || b.radius - a.radius);
  for (let c = 0; c < Math.min(80, candidates.length); c++) {
    const node = candidates[c];
    const i = index.get(node.id) ?? 0;
    const px = proj ? proj[i].x : node.x;
    const py = proj ? proj[i].y : node.y;
    const r = proj ? globeRadius(node, proj[i]) : node.radius;
    label(node.label || node.name || node.id, px, py + r + 5 / scale, node.id === focus || node.id === req.selectedId);
  }
  ctx.restore();
}

const colorCacheByModel = new WeakMap<CodeGraphModel, { key: string; colorFor: LanguageColorFor | undefined; colors: string[] }>();

function cachedNodeColors(model: CodeGraphModel, light: boolean | undefined, colorFor: LanguageColorFor | undefined): string[] {
  const key = light ? "1" : "0";
  const prev = colorCacheByModel.get(model);
  if (prev && prev.key === key && prev.colorFor === colorFor && prev.colors.length === model.nodes.length) {
    return prev.colors;
  }
  const colors = new Array<string>(model.nodes.length);
  for (let i = 0; i < model.nodes.length; i++) {
    colors[i] = getCodeGraphColor(model.nodes[i], light, colorFor);
  }
  colorCacheByModel.set(model, { key, colorFor, colors });
  return colors;
}

/**
 * Batched Canvas2D fallback renderer. Groups overview links and same-color/alpha
 * nodes into bounded Skia-friendly path chunks to minimize Canvas2D state
 * transitions and avoid quadratic winding-rule overhead on huge single paths.
 */
export function paintCodeGraphBatched(ctx: CanvasRenderingContext2D, req: CodeGraphPaintRequest): void {
  const { model, widthCss, heightCss, theme } = req;
  const globe = req.globe ?? null;
  const proj = globe?.projection ?? null;
  const panX = globe ? 0 : req.panX;
  const panY = globe ? 0 : req.panY;
  const scale = globe ? 1 : req.scale;
  const left = -panX / scale;
  const right = (widthCss - panX) / scale;
  const top = -panY / scale;
  const bottom = (heightCss - panY) / scale;

  ctx.save();
  if (theme.background) {
    ctx.fillStyle = theme.background;
    ctx.fillRect(0, 0, widthCss, heightCss);
  } else {
    ctx.clearRect(0, 0, widthCss, heightCss);
  }
  ctx.translate(panX, panY);
  ctx.scale(scale, scale);

  const focus = req.selectedId || req.hoveredId;
  const neighbors = computeNeighbors(model, focus, req.traceIds);
  const n = model.nodes.length;
  const colors = cachedNodeColors(model, req.light, req.colorFor);
  const vis = new Uint8Array(n);
  const emph = new Uint8Array(n);
  for (let i = 0; i < n; i++) {
    const node = model.nodes[i];
    if (req.visibleIds && !req.visibleIds.has(node.id)) continue;
    vis[i] = 1;
    if (isEmphasized(node, req, focus, neighbors)) emph[i] = 1;
  }

  const pushBucket = (map: Map<string, number[]>, key: string, idx: number) => {
    let list = map.get(key);
    if (!list) {
      list = [];
      map.set(key, list);
    }
    list.push(idx);
  };

  const NODE_CHUNK = 96;
  const EDGE_CHUNK = 1024;
  const useRectForTiny = scale < 1.25;

  const paintNodes = (hemi: 0 | 1 | 2) => {
    const fills = new Map<string, number[]>();
    const rings = new Map<string, number[]>();
    const hi: number[] = [];
    for (let i = 0; i < n; i++) {
      if (!vis[i]) continue;
      const front = !proj || proj[i].front;
      if ((hemi === 1 && front) || (hemi === 2 && !front)) continue;
      const node = model.nodes[i];
      const x = proj ? proj[i].x : node.x;
      const y = proj ? proj[i].y : node.y;
      const r = proj ? globeRadius(node, proj[i]) : node.radius;
      const pad = r + 6 / scale;
      if (x + pad < left || x - pad > right || y + pad < top || y - pad > bottom) continue;
      if (req.selectedId === node.id || req.hoveredId === node.id) {
        hi.push(i);
        continue;
      }
      const aKey = front ? (emph[i] ? "1" : "0.16") : (emph[i] ? "0.18" : "0.09");
      pushBucket(fills, `${aKey}|${colors[i]}`, i);
      const fc = flagColor(node, theme);
      if (fc) pushBucket(rings, `${aKey}|${fc}`, i);
    }

    const traceBatch = (map: Map<string, number[]>, stroke: boolean) => {
      if (stroke) ctx.lineWidth = 1.5 / scale;
      for (const [key, list] of map) {
        const sep = key.indexOf("|");
        ctx.globalAlpha = Number(key.slice(0, sep));
        if (stroke) ctx.strokeStyle = key.slice(sep + 1);
        else ctx.fillStyle = key.slice(sep + 1);
        let inPath = 0;
        for (let k = 0; k < list.length; k++) {
          const i = list[k];
          const node = model.nodes[i];
          const x = proj ? proj[i].x : node.x;
          const y = proj ? proj[i].y : node.y;
          const r = proj ? globeRadius(node, proj[i]) : node.radius;
          if (!stroke && useRectForTiny && r * scale <= 2.25) {
            ctx.fillRect(x - r, y - r, r * 2, r * 2);
            continue;
          }
          if (inPath === 0) ctx.beginPath();
          ctx.moveTo(x + r, y);
          ctx.arc(x, y, r, 0, TWO_PI);
          inPath++;
          if (inPath >= NODE_CHUNK) {
            if (stroke) ctx.stroke();
            else ctx.fill();
            inPath = 0;
          }
        }
        if (inPath > 0) {
          if (stroke) ctx.stroke();
          else ctx.fill();
        }
      }
    };
    traceBatch(fills, false);
    if (rings.size > 0) traceBatch(rings, true);

    for (let k = 0; k < hi.length; k++) {
      const i = hi[k];
      const node = model.nodes[i];
      const x = proj ? proj[i].x : node.x;
      const y = proj ? proj[i].y : node.y;
      const r = proj ? globeRadius(node, proj[i]) : node.radius;
      const front = !proj || proj[i].front;
      const col = colors[i];
      ctx.globalAlpha = front ? (emph[i] ? 1 : 0.16) : (emph[i] ? GLOBE_BACK_ALPHA : GLOBE_BACK_ALPHA / 2);
      ctx.beginPath();
      ctx.arc(x, y, r + 5 / scale, 0, TWO_PI);
      ctx.fillStyle = col + "30";
      ctx.fill();
      ctx.beginPath();
      ctx.arc(x, y, r, 0, TWO_PI);
      ctx.fillStyle = col;
      ctx.fill();
      ctx.strokeStyle = theme.selection;
      ctx.lineWidth = 2 / scale;
      ctx.stroke();
    }
  };

  const paintLinks = () => {
    const overviewAlpha = Math.min(0.35, Math.max(0.018, 0.7 / (1 + model.links.length / Math.max(1, n))));
    const pad = 8 / scale;
    const qLit: number[] = [];
    const qDim: number[] = [];
    const act: number[] = [];
    for (let i = 0; i < model.links.length; i++) {
      const l = model.links[i];
      const si = l.sourceIndex;
      const ti = l.targetIndex;
      if (!vis[si] || !vis[ti]) continue;
      const a = model.nodes[si];
      const b = model.nodes[ti];
      const ax = proj ? proj[si].x : a.x;
      const ay = proj ? proj[si].y : a.y;
      const bx = proj ? proj[ti].x : b.x;
      const by = proj ? proj[ti].y : b.y;
      if (Math.max(ax, bx) + pad < left || Math.min(ax, bx) - pad > right || Math.max(ay, by) + pad < top || Math.min(ay, by) - pad > bottom) continue;
      const isAct = req.traceEdges ? req.traceEdges.has(i) : focus === a.id || focus === b.id;
      const bothFront = !proj || (proj[si].front && proj[ti].front);
      if (globe && !bothFront && !isAct) continue;
      if (isAct) act.push(i);
      else if (emph[si] && emph[ti]) qLit.push(i);
      else qDim.push(i);
    }

    const strokeQuiet = (list: number[], alpha: number) => {
      if (list.length === 0) return;
      ctx.globalAlpha = alpha;
      ctx.strokeStyle = theme.linkMuted;
      ctx.lineWidth = 0.7 / scale;
      for (let start = 0; start < list.length; start += EDGE_CHUNK) {
        const end = Math.min(list.length, start + EDGE_CHUNK);
        ctx.beginPath();
        for (let k = start; k < end; k++) {
          const l = model.links[list[k]];
          const si = l.sourceIndex;
          const ti = l.targetIndex;
          ctx.moveTo(proj ? proj[si].x : model.nodes[si].x, proj ? proj[si].y : model.nodes[si].y);
          ctx.lineTo(proj ? proj[ti].x : model.nodes[ti].x, proj ? proj[ti].y : model.nodes[ti].y);
        }
        ctx.stroke();
      }
    };
    strokeQuiet(qDim, 0.025);
    strokeQuiet(qLit, overviewAlpha);

    if (act.length > 0) {
      ctx.lineWidth = 1.7 / scale;
      for (let k = 0; k < act.length; k++) {
        const l = model.links[act[k]];
        const si = l.sourceIndex;
        const ti = l.targetIndex;
        const a = model.nodes[si];
        const b = model.nodes[ti];
        const ax = proj ? proj[si].x : a.x;
        const ay = proj ? proj[si].y : a.y;
        const bx = proj ? proj[ti].x : b.x;
        const by = proj ? proj[ti].y : b.y;
        const bothFront = !proj || (proj[si].front && proj[ti].front);
        ctx.globalAlpha = 0.9 * (bothFront ? 1 : 0.3);
        ctx.strokeStyle = colors[si];
        ctx.beginPath();
        ctx.moveTo(ax, ay);
        ctx.lineTo(bx, by);
        if (!isUndirectedGraphLink(l)) drawArrowhead(ctx, ax, ay, bx, by, proj ? globeRadius(b, proj[ti]) : b.radius, scale);
        ctx.stroke();
      }
    }
  };

  if (globe) {
    paintNodes(1);
    paintLinks();
    paintNodes(2);
  } else {
    paintLinks();
    paintNodes(0);
  }
  ctx.restore();
  paintCodeGraphOverlay(ctx, req, false, neighbors, false);
}

// ---- GLSL ES 3.00 shaders --------------------------------------------------

const NODE_VS = `#version 300 es
precision highp float;
layout(location=0)in vec2 q;layout(location=1)in vec3 pr;layout(location=2)in vec4 fi;layout(location=3)in vec4 fl;layout(location=4)in vec4 st;
uniform vec2 uR,uP;uniform float uS,uH;
out vec2 vL;out float vR;out vec4 vF,vG,vT;
void main(){
if(st.x<=.001||(uH>.5&&st.z<.5)||(uH<-.5&&st.z>=.5)){gl_Position=vec4(2.,2.,0.,1.);return;}
vec2 c=pr.xy*uS+uP;float r=pr.z*uS,e=r+(st.y>.5?6.5:3.);
if(c.x+e<0.||c.x-e>uR.x||c.y+e<0.||c.y-e>uR.y){gl_Position=vec4(2.,2.,0.,1.);return;}
vec2 l=q*e,n=((c+l)/uR)*2.-1.;gl_Position=vec4(n.x,-n.y,0.,1.);
vL=l;vR=r;vF=fi;vG=fl;vT=st;}`;

const NODE_FS = `#version 300 es
precision highp float;
in vec2 vL;in float vR;in vec4 vF,vG,vT;
uniform float uD;uniform vec4 uC;
out vec4 o;
void main(){
float d=length(vL),aa=max(.75/max(uD,1.),.35),hi=step(.5,vT.y),ba=vT.x,a=0.;vec3 col=vec3(0.);
if(hi>.5){float ha=.1882*ba*(1.-smoothstep(vR+5.-aa,vR+5.+aa,d));col=vF.rgb*ha;a=ha;}
float bm=ba*(1.-smoothstep(vR-aa,vR+aa,d));col=vF.rgb*bm+col*(1.-bm);a=bm+a*(1.-bm);
if(vT.w>.5){float rm=ba*(1.-smoothstep(-aa,aa,abs(d-vR)-(hi>.5?1.:.75)));vec3 rc=hi>.5?uC.rgb:vG.rgb;col=rc*rm+col*(1.-rm);a=rm+a*(1.-rm);}
if(a<=.001)discard;o=vec4(col,a);}`;

const EDGE_VS = `#version 300 es
precision highp float;
layout(location=0)in float e;layout(location=1)in vec4 p;layout(location=2)in vec4 c;
uniform vec2 uR,uP;uniform float uS;
out vec4 vC;
void main(){
if(c.a<=.001){gl_Position=vec4(2.,2.,0.,1.);vC=vec4(0.);return;}
vec2 n=((mix(p.xy,p.zw,e)*uS+uP)/uR)*2.-1.;gl_Position=vec4(n.x,-n.y,0.,1.);vC=c;}`;

const EDGE_FS = `#version 300 es
precision highp float;
in vec4 vC;out vec4 o;
void main(){if(vC.a<=.001)discard;o=vec4(vC.rgb*vC.a,vC.a);}`;

function linkProgram(gl: WebGL2RenderingContext, vsSrc: string, fsSrc: string): WebGLProgram | null {
  const compile = (type: number, src: string) => {
    const s = gl.createShader(type);
    if (!s) return null;
    gl.shaderSource(s, src);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
      gl.deleteShader(s);
      return null;
    }
    return s;
  };
  const vs = compile(gl.VERTEX_SHADER, vsSrc);
  const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
  if (!vs || !fs) {
    if (vs) gl.deleteShader(vs);
    if (fs) gl.deleteShader(fs);
    return null;
  }
  const prog = gl.createProgram();
  if (!prog) {
    gl.deleteShader(vs);
    gl.deleteShader(fs);
    return null;
  }
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    gl.deleteProgram(prog);
    return null;
  }
  return prog;
}

interface WebGL2Backend {
  gl: WebGL2RenderingContext;
  paint(req: CodeGraphPaintRequest, dpr: number): Set<string> | null;
  stats(): { nodeCount: number; edgeCount: number; gpuBytes: number; geometryUploads: number; stateUploads: number };
  destroy(): void;
}

function createWebGL2Backend(gl: WebGL2RenderingContext): WebGL2Backend {
  const nodeProg = linkProgram(gl, NODE_VS, NODE_FS);
  const edgeProg = linkProgram(gl, EDGE_VS, EDGE_FS);
  if (!nodeProg || !edgeProg) {
    if (nodeProg) gl.deleteProgram(nodeProg);
    if (edgeProg) gl.deleteProgram(edgeProg);
    throw new Error("WebGL2 shader compilation failed");
  }

  const uNR = gl.getUniformLocation(nodeProg, "uR");
  const uNP = gl.getUniformLocation(nodeProg, "uP");
  const uNS = gl.getUniformLocation(nodeProg, "uS");
  const uNH = gl.getUniformLocation(nodeProg, "uH");
  const uND = gl.getUniformLocation(nodeProg, "uD");
  const uNC = gl.getUniformLocation(nodeProg, "uC");

  const uER = gl.getUniformLocation(edgeProg, "uR");
  const uEP = gl.getUniformLocation(edgeProg, "uP");
  const uES = gl.getUniformLocation(edgeProg, "uS");

  const mkBuf = () => {
    const b = gl.createBuffer();
    if (!b) throw new Error("WebGL2 buffer allocation failed");
    return b;
  };
  const mkVao = () => {
    const v = gl.createVertexArray();
    if (!v) throw new Error("WebGL2 VAO allocation failed");
    return v;
  };

  const quadBuf = mkBuf();
  const nodePosBuf = mkBuf();
  const nodeFillBuf = mkBuf();
  const nodeFlagBuf = mkBuf();
  const nodeStateBuf = mkBuf();
  const edgeEndBuf = mkBuf();
  const edgePosBuf = mkBuf();
  const edgeColBuf = mkBuf();
  const nodeVao = mkVao();
  const edgeVao = mkVao();

  const bindAttr = (buf: WebGLBuffer, loc: number, size: number, type: number, norm: boolean, div: number) => {
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, size, type, norm, 0, 0);
    if (div) gl.vertexAttribDivisor(loc, div);
  };

  gl.bindVertexArray(nodeVao);
  bindAttr(quadBuf, 0, 2, gl.FLOAT, false, 0);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
  bindAttr(nodePosBuf, 1, 3, gl.FLOAT, false, 1);
  bindAttr(nodeFillBuf, 2, 4, gl.UNSIGNED_BYTE, true, 1);
  bindAttr(nodeFlagBuf, 3, 4, gl.UNSIGNED_BYTE, true, 1);
  bindAttr(nodeStateBuf, 4, 4, gl.UNSIGNED_BYTE, true, 1);

  gl.bindVertexArray(edgeVao);
  bindAttr(edgeEndBuf, 0, 1, gl.FLOAT, false, 0);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 1]), gl.STATIC_DRAW);
  bindAttr(edgePosBuf, 1, 4, gl.FLOAT, false, 1);
  bindAttr(edgeColBuf, 2, 4, gl.UNSIGNED_BYTE, true, 1);

  gl.bindVertexArray(null);
  gl.disable(gl.DEPTH_TEST);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

  let nodePos = new Float32Array(0);
  let nodeFill = new Uint8Array(0);
  let nodeFlag = new Uint8Array(0);
  let nodeState = new Uint8Array(0);
  let edgePos = new Float32Array(0);
  let edgeCol = new Uint8Array(0);

  let upModel: CodeGraphModel | null = null;
  let upMode: "flat" | "globe" | null = null;
  let upPalette = "";
  let stModel: CodeGraphModel | null = null;
  let stVis: ReadonlySet<string> | null | undefined;
  let stMatch: ReadonlySet<string> | null | undefined;
  let stCom: string | null | undefined;
  let stSel: string | null = null;
  let stHov: string | null = null;
  let stTrace: ReadonlySet<string> | null | undefined;
  let stTraceE: ReadonlySet<number> | null | undefined;
  let stGlobe = false;
  let stMuted = "";
  let stColorFor: LanguageColorFor | undefined;
  let stLight: boolean | undefined;

  let nodeCount = 0;
  let edgeCount = 0;
  let geometryUploads = 0;
  let stateUploads = 0;
  let disposed = false;

  const uploadStatic = (req: CodeGraphPaintRequest): boolean => {
    const { model, theme } = req;
    const isGlobe = Boolean(req.globe);
    const pKey = `${req.light ? 1 : 0}|${theme.dead}|${theme.unwired}|${theme.entry}|${(theme as { boundary?: string }).boundary ?? ""}|${theme.selection}`;
    const modelChanged = upModel !== model;
    const palChanged = modelChanged || upPalette !== pKey || stColorFor !== req.colorFor;
    const needFlat = modelChanged || (!isGlobe && upMode !== "flat");
    const n = model.nodes.length;
    const e = model.links.length;
    nodeCount = n;
    edgeCount = e;

    if (modelChanged) {
      if (nodePos.length !== n * 3) nodePos = new Float32Array(n * 3);
      if (nodeFill.length !== n * 4) nodeFill = new Uint8Array(n * 4);
      if (nodeFlag.length !== n * 4) nodeFlag = new Uint8Array(n * 4);
      if (nodeState.length !== n * 4) nodeState = new Uint8Array(n * 4);
      if (edgePos.length !== e * 4) edgePos = new Float32Array(e * 4);
      if (edgeCol.length !== e * 4) edgeCol = new Uint8Array(e * 4);
    }

    let did = false;
    if (palChanged) {
      const cache = new Map<string, [number, number, number, number]>();
      const getCol = (css: string) => {
        let c = cache.get(css);
        if (!c) {
          c = parseCssColor(css);
          cache.set(css, c);
        }
        return c;
      };
      for (let i = 0; i < n; i++) {
        const node = model.nodes[i];
        const o = i * 4;
        const fc = getCol(getCodeGraphColor(node, req.light, req.colorFor));
        nodeFill[o] = toByte(fc[0]);
        nodeFill[o + 1] = toByte(fc[1]);
        nodeFill[o + 2] = toByte(fc[2]);
        nodeFill[o + 3] = toByte(fc[3]);
        const fl = flagColor(node, theme);
        if (fl) {
          const rc = getCol(fl);
          nodeFlag[o] = toByte(rc[0]);
          nodeFlag[o + 1] = toByte(rc[1]);
          nodeFlag[o + 2] = toByte(rc[2]);
          nodeFlag[o + 3] = 255;
        } else {
          nodeFlag[o + 3] = 0;
        }
      }
      gl.bindBuffer(gl.ARRAY_BUFFER, nodeFillBuf);
      gl.bufferData(gl.ARRAY_BUFFER, nodeFill, gl.STATIC_DRAW);
      gl.bindBuffer(gl.ARRAY_BUFFER, nodeFlagBuf);
      gl.bufferData(gl.ARRAY_BUFFER, nodeFlag, gl.STATIC_DRAW);
      upPalette = pKey;
      did = true;
    }

    if (needFlat) {
      for (let i = 0; i < n; i++) {
        const node = model.nodes[i];
        const o = i * 3;
        nodePos[o] = node.x;
        nodePos[o + 1] = node.y;
        nodePos[o + 2] = node.radius;
      }
      for (let i = 0; i < e; i++) {
        const l = model.links[i];
        const a = model.nodes[l.sourceIndex];
        const b = model.nodes[l.targetIndex];
        const o = i * 4;
        if (a && b) {
          edgePos[o] = a.x;
          edgePos[o + 1] = a.y;
          edgePos[o + 2] = b.x;
          edgePos[o + 3] = b.y;
        }
      }
      gl.bindBuffer(gl.ARRAY_BUFFER, nodePosBuf);
      gl.bufferData(gl.ARRAY_BUFFER, nodePos, gl.DYNAMIC_DRAW);
      gl.bindBuffer(gl.ARRAY_BUFFER, edgePosBuf);
      gl.bufferData(gl.ARRAY_BUFFER, edgePos, gl.DYNAMIC_DRAW);
      upMode = "flat";
      did = true;
    }

    if (isGlobe && req.globe) {
      const proj = req.globe.projection;
      for (let i = 0; i < n; i++) {
        const pt = proj[i];
        const o = i * 3;
        nodePos[o] = pt.x;
        nodePos[o + 1] = pt.y;
        nodePos[o + 2] = globeRadius(model.nodes[i], pt);
      }
      for (let i = 0; i < e; i++) {
        const l = model.links[i];
        const pa = proj[l.sourceIndex];
        const pb = proj[l.targetIndex];
        const o = i * 4;
        if (pa && pb) {
          edgePos[o] = pa.x;
          edgePos[o + 1] = pa.y;
          edgePos[o + 2] = pb.x;
          edgePos[o + 3] = pb.y;
        }
      }
      gl.bindBuffer(gl.ARRAY_BUFFER, nodePosBuf);
      if (modelChanged) gl.bufferData(gl.ARRAY_BUFFER, nodePos, gl.DYNAMIC_DRAW);
      else gl.bufferSubData(gl.ARRAY_BUFFER, 0, nodePos);
      gl.bindBuffer(gl.ARRAY_BUFFER, edgePosBuf);
      if (modelChanged) gl.bufferData(gl.ARRAY_BUFFER, edgePos, gl.DYNAMIC_DRAW);
      else gl.bufferSubData(gl.ARRAY_BUFFER, 0, edgePos);
      upMode = "globe";
      did = true;
    }

    if (did) {
      upModel = model;
      geometryUploads += 1;
    }
    return modelChanged || palChanged;
  };

  const uploadState = (req: CodeGraphPaintRequest, force: boolean): Set<string> | null => {
    const { model, theme } = req;
    const isGlobe = Boolean(req.globe);
    const dirty =
      force ||
      isGlobe ||
      stModel !== model ||
      stVis !== req.visibleIds ||
      stMatch !== req.matchingIds ||
      stCom !== req.activeCommunity ||
      stSel !== req.selectedId ||
      stHov !== req.hoveredId ||
      stTrace !== req.traceIds ||
      stTraceE !== req.traceEdges ||
      stGlobe !== isGlobe ||
      stMuted !== theme.linkMuted ||
      stColorFor !== req.colorFor ||
      stLight !== req.light;
    if (!dirty) return null;

    const proj = req.globe?.projection ?? null;
    const focus = req.selectedId || req.hoveredId;
    const neighbors = computeNeighbors(model, focus, req.traceIds);
    const n = model.nodes.length;
    const e = model.links.length;
    const vis = new Uint8Array(n);
    const emph = new Uint8Array(n);

    for (let i = 0; i < n; i++) {
      const node = model.nodes[i];
      const o = i * 4;
      if (req.visibleIds && !req.visibleIds.has(node.id)) {
        nodeState[o] = 0;
        continue;
      }
      vis[i] = 1;
      const lit = isEmphasized(node, req, focus, neighbors);
      if (lit) emph[i] = 1;
      const front = !proj || proj[i].front;
      const alpha = front ? (lit ? 1 : 0.16) : (lit ? GLOBE_BACK_ALPHA : GLOBE_BACK_ALPHA / 2);
      const hi = req.selectedId === node.id || req.hoveredId === node.id;
      nodeState[o] = toByte(alpha);
      nodeState[o + 1] = hi ? 255 : 0;
      nodeState[o + 2] = front ? 255 : 0;
      nodeState[o + 3] = hi || nodeFlag[o + 3] > 0 ? 255 : 0;
    }

    const muted = parseCssColor(theme.linkMuted);
    const mr = toByte(muted[0]);
    const mg = toByte(muted[1]);
    const mb = toByte(muted[2]);
    const ma = muted[3];
    const overviewAlpha = Math.min(0.35, Math.max(0.018, 0.7 / (1 + e / Math.max(1, n))));

    for (let i = 0; i < e; i++) {
      const l = model.links[i];
      const si = l.sourceIndex;
      const ti = l.targetIndex;
      const o = i * 4;
      if (!vis[si] || !vis[ti]) {
        edgeCol[o + 3] = 0;
        continue;
      }
      const a = model.nodes[si];
      const b = model.nodes[ti];
      const active = req.traceEdges ? req.traceEdges.has(i) : focus === a.id || focus === b.id;
      const bothFront = !proj || (proj[si].front && proj[ti].front);
      if (isGlobe && !bothFront && !active) {
        edgeCol[o + 3] = 0;
        continue;
      }
      const hemiMul = bothFront ? 1 : 0.3;
      if (active) {
        const fo = si * 4;
        edgeCol[o] = nodeFill[fo];
        edgeCol[o + 1] = nodeFill[fo + 1];
        edgeCol[o + 2] = nodeFill[fo + 2];
        edgeCol[o + 3] = toByte(0.9 * hemiMul);
      } else {
        edgeCol[o] = mr;
        edgeCol[o + 1] = mg;
        edgeCol[o + 2] = mb;
        edgeCol[o + 3] = toByte((emph[si] && emph[ti] ? overviewAlpha : 0.025) * hemiMul * ma);
      }
    }

    gl.bindBuffer(gl.ARRAY_BUFFER, nodeStateBuf);
    if (stModel !== model || force) gl.bufferData(gl.ARRAY_BUFFER, nodeState, gl.DYNAMIC_DRAW);
    else gl.bufferSubData(gl.ARRAY_BUFFER, 0, nodeState);

    gl.bindBuffer(gl.ARRAY_BUFFER, edgeColBuf);
    if (stModel !== model || force) gl.bufferData(gl.ARRAY_BUFFER, edgeCol, gl.DYNAMIC_DRAW);
    else gl.bufferSubData(gl.ARRAY_BUFFER, 0, edgeCol);

    stModel = model;
    stVis = req.visibleIds;
    stMatch = req.matchingIds;
    stCom = req.activeCommunity;
    stSel = req.selectedId;
    stHov = req.hoveredId;
    stTrace = req.traceIds;
    stTraceE = req.traceEdges;
    stGlobe = isGlobe;
    stMuted = theme.linkMuted;
    stColorFor = req.colorFor;
    stLight = req.light;
    stateUploads += 1;
    return neighbors;
  };

  return {
    gl,
    paint(req, dpr) {
      const { widthCss, heightCss, theme } = req;
      const isGlobe = Boolean(req.globe);
      const panX = isGlobe ? 0 : req.panX;
      const panY = isGlobe ? 0 : req.panY;
      const scale = isGlobe ? 1 : req.scale;

      const forceState = uploadStatic(req);
      const neighbors = uploadState(req, forceState);

      gl.viewport(0, 0, gl.canvas.width, gl.canvas.height);
      if (theme.background) {
        const bg = parseCssColor(theme.background);
        gl.clearColor(bg[0] * bg[3], bg[1] * bg[3], bg[2] * bg[3], bg[3]);
      } else {
        gl.clearColor(0, 0, 0, 0);
      }
      gl.clear(gl.COLOR_BUFFER_BIT);

      const sel = parseCssColor(theme.selection);
      const drawNodes = (hemi: number) => {
        if (nodeCount === 0) return;
        gl.useProgram(nodeProg);
        gl.bindVertexArray(nodeVao);
        gl.uniform2f(uNR, widthCss, heightCss);
        gl.uniform2f(uNP, panX, panY);
        gl.uniform1f(uNS, scale);
        gl.uniform1f(uNH, hemi);
        gl.uniform1f(uND, dpr);
        gl.uniform4f(uNC, sel[0], sel[1], sel[2], sel[3]);
        gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, nodeCount);
      };
      const drawEdges = () => {
        if (edgeCount === 0) return;
        gl.useProgram(edgeProg);
        gl.bindVertexArray(edgeVao);
        gl.uniform2f(uER, widthCss, heightCss);
        gl.uniform2f(uEP, panX, panY);
        gl.uniform1f(uES, scale);
        gl.drawArraysInstanced(gl.LINES, 0, 2, edgeCount);
      };

      if (isGlobe) {
        drawNodes(-1);
        drawEdges();
        drawNodes(1);
      } else {
        drawEdges();
        drawNodes(0);
      }
      gl.bindVertexArray(null);
      return neighbors;
    },
    stats() {
      return {
        nodeCount,
        edgeCount,
        gpuBytes: nodeCount * WEBGL_NODE_BYTES_PER_INSTANCE + edgeCount * WEBGL_EDGE_BYTES_PER_INSTANCE,
        geometryUploads,
        stateUploads,
      };
    },
    destroy() {
      if (disposed) return;
      disposed = true;
      gl.deleteVertexArray(nodeVao);
      gl.deleteVertexArray(edgeVao);
      gl.deleteBuffer(quadBuf);
      gl.deleteBuffer(nodePosBuf);
      gl.deleteBuffer(nodeFillBuf);
      gl.deleteBuffer(nodeFlagBuf);
      gl.deleteBuffer(nodeStateBuf);
      gl.deleteBuffer(edgeEndBuf);
      gl.deleteBuffer(edgePosBuf);
      gl.deleteBuffer(edgeColBuf);
      gl.deleteProgram(nodeProg);
      gl.deleteProgram(edgeProg);
      upModel = null;
      stModel = null;
    },
  };
}

function syncCanvasSize(canvas: HTMLCanvasElement, widthCss: number, heightCss: number, dpr: number): void {
  const w = Math.max(1, Math.round(widthCss * dpr));
  const h = Math.max(1, Math.round(heightCss * dpr));
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
  }
}

/**
 * Create a code-graph renderer that automatically chooses hardware WebGL2
 * above `webglNodeThreshold` (or when `mode === "webgl2"`) and seamlessly
 * falls back to batched Canvas2D on software GL, shader failure, or context loss.
 */
export function createCodeGraphRenderer(options: CodeGraphRendererOptions): CodeGraphRenderer {
  const {
    glCanvas = null,
    overlayCanvas,
    mode = "auto",
    webglNodeThreshold = DEFAULT_WEBGL_NODE_THRESHOLD,
    allowSoftwareWebGL = false,
    acquire2dContext,
    onBackendChange,
  } = options;

  let overlayCtx: CanvasRenderingContext2D | null = null;
  let glBackend: WebGL2Backend | null = null;
  let glAttempted = false;
  let glFailed = false;
  let contextLost = false;
  let softwareWebGL = false;
  let rendererInfo = "";
  let activeBackend: CodeGraphRendererBackend = "2d";
  let destroyed = false;

  const setBackend = (next: CodeGraphRendererBackend) => {
    if (activeBackend !== next) {
      activeBackend = next;
      if (glCanvas) glCanvas.style.visibility = next === "webgl2" ? "" : "hidden";
      onBackendChange?.(next);
    }
  };

  const ensureWebGL = (): WebGL2Backend | null => {
    if (destroyed || contextLost || glFailed || !glCanvas || mode === "2d") return null;
    if (glBackend) return glBackend;
    if (glAttempted) return null;
    glAttempted = true;
    try {
      const attrs: WebGLContextAttributes = {
        alpha: true,
        antialias: false,
        depth: false,
        stencil: false,
        premultipliedAlpha: true,
        preserveDrawingBuffer: false,
        powerPreference: "high-performance",
        failIfMajorPerformanceCaveat: !allowSoftwareWebGL,
      };
      const gl = glCanvas.getContext("webgl2", attrs) as WebGL2RenderingContext | null;
      if (!gl) {
        if (!allowSoftwareWebGL) {
          const probe = glCanvas.getContext("webgl2", { ...attrs, failIfMajorPerformanceCaveat: false }) as WebGL2RenderingContext | null;
          if (probe) {
            const info = detectSoftwareWebGL(probe);
            softwareWebGL = true;
            rendererInfo = info.renderer;
          }
        }
        glFailed = true;
        return null;
      }
      const info = detectSoftwareWebGL(gl);
      softwareWebGL = info.software;
      rendererInfo = info.renderer;
      if (info.software && !allowSoftwareWebGL) {
        glFailed = true;
        return null;
      }
      glBackend = createWebGL2Backend(gl);
      return glBackend;
    } catch {
      glFailed = true;
      return null;
    }
  };

  if (glCanvas) glCanvas.style.visibility = "hidden";

  return {
    paint(req, dprArg) {
      if (destroyed) return;
      const dpr = dprArg && dprArg > 0 ? dprArg : (typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1);
      if (!overlayCtx) {
        overlayCtx = acquire2dContext ? acquire2dContext(overlayCanvas) : overlayCanvas.getContext("2d");
      }
      if (!overlayCtx) return;
      syncCanvasSize(overlayCanvas, req.widthCss, req.heightCss, dpr);
      overlayCtx.setTransform(dpr, 0, 0, dpr, 0, 0);

      const wantWebGL = mode === "webgl2" || (mode === "auto" && req.model.nodes.length >= webglNodeThreshold);
      if (wantWebGL && glCanvas) {
        const backend = ensureWebGL();
        if (backend && !backend.gl.isContextLost()) {
          syncCanvasSize(glCanvas, req.widthCss, req.heightCss, dpr);
          setBackend("webgl2");
          const neighbors = backend.paint(req, dpr);
          paintCodeGraphOverlay(overlayCtx, req, true, neighbors ?? undefined, true);
          return;
        }
      }
      setBackend("2d");
      paintCodeGraphBatched(overlayCtx, req);
    },
    getBackend: () => activeBackend,
    isSoftwareWebGL: () => softwareWebGL,
    getStats() {
      const s = glBackend?.stats();
      return {
        backend: activeBackend,
        softwareWebGL,
        rendererInfo,
        nodeCount: s?.nodeCount ?? 0,
        edgeCount: s?.edgeCount ?? 0,
        gpuBytes: s?.gpuBytes ?? 0,
        geometryUploads: s?.geometryUploads ?? 0,
        stateUploads: s?.stateUploads ?? 0,
      };
    },
    handleContextLost() {
      contextLost = true;
      if (glBackend) {
        glBackend.destroy();
        glBackend = null;
      }
      setBackend("2d");
    },
    handleContextRestored() {
      if (destroyed) return;
      contextLost = false;
      glAttempted = false;
      glFailed = false;
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      if (glBackend) {
        glBackend.destroy();
        glBackend = null;
      }
      overlayCtx = null;
    },
  };
}
