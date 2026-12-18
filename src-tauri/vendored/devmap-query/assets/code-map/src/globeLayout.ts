/**
 * Opt-in "globe" layout for the Files/Symbols graph canvases.
 *
 * Pure: no Svelte, store or DOM. Communities become caps on a unit sphere;
 * members spiral inside their cap; an orthographic projection turns the unit
 * points into screen coordinates for any yaw/pitch.
 *
 * Positions come back in the SAME order as `model.nodes`, so link
 * `sourceIndex`/`targetIndex` stay valid without remapping.
 */

import type { GraphVizNode } from "./types";

export interface SpherePoint {
  x: number;
  y: number;
  z: number;
}

export interface GlobeModelLink {
  sourceIndex: number;
  targetIndex: number;
}

/** The slice of `CodeGraphModel` the layout reads. */
export interface GlobeModelInput {
  nodes: ReadonlyArray<Pick<GraphVizNode, "id" | "community" | "area" | "degree" | "val">>;
  links?: ReadonlyArray<GlobeModelLink>;
}

export interface GlobeLayoutOptions {
  /** Optional warm-start cap centres from a prior layout, keyed by community name. */
  previousCaps?: ReadonlyMap<string, SpherePoint>;
}

export interface GlobeView {
  yaw: number;
  pitch: number;
  zoom: number;
  cx: number;
  cy: number;
  radius: number;
}

export interface ProjectedPoint {
  x: number;
  y: number;
  /** Rotated z: positive faces the viewer. */
  depth: number;
  front: boolean;
}

export const MAX_PITCH = (85 * Math.PI) / 180;
/** Share of the sphere's area the caps may cover before relaxation. */
const CAP_FILL = 0.8;
const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));
const MAX_RELAX_PASSES = 24;
/** Cap pair checks allowed per layout; larger graphs relax fewer (or zero) passes. */
const RELAX_PAIR_BUDGET = 6_000_000;
const REPULSE_MARGIN = 0.85;
const REPULSE_DAMP = 0.5;
const ATTRACT_MARGIN = 1.15;
const ATTRACT_STRENGTH = 0.005;
const MAX_ATTRACT_PULL = 0.025;
const ANCHOR_SPRING = 0.25;
const MAX_RELAX_STEP = 0.25;

export function clampPitch(pitch: number): number {
  if (!Number.isFinite(pitch)) return 0;
  return Math.max(-MAX_PITCH, Math.min(MAX_PITCH, pitch));
}

/** Same rule as `nodeCommunity` in graphPayload; duplicated to keep this module dependency-free. */
function communityKey(node: GlobeModelInput["nodes"][number]): string {
  return (node.community || node.area || "").trim() || "_";
}

function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function normalize(p: SpherePoint): SpherePoint {
  const len = Math.hypot(p.x, p.y, p.z);
  if (len < 1e-12) return { x: 0, y: 0, z: 1 };
  return { x: p.x / len, y: p.y / len, z: p.z / len };
}

function validUnitPoint(p: SpherePoint | undefined): SpherePoint | null {
  if (!p) return null;
  if (!Number.isFinite(p.x) || !Number.isFinite(p.y) || !Number.isFinite(p.z)) return null;
  const len = Math.hypot(p.x, p.y, p.z);
  if (len < 1e-12) return null;
  return { x: p.x / len, y: p.y / len, z: p.z / len };
}

/** Deterministic FNV-1a 32-bit hash with avalanche mixing, returning an unsigned 32-bit integer. */
function hash32(text: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  h ^= h >>> 16;
  h = Math.imul(h, 0x85ebca6b);
  h ^= h >>> 13;
  h = Math.imul(h, 0xc2b2ae35);
  h ^= h >>> 16;
  return h >>> 0;
}

/**
 * Invariant unit-sphere anchor derived solely from the community key via
 * FNV-1a hashing: `hash32(key)` chooses the vertical coordinate `z` and
 * `hash32(key + "::y")` chooses the longitude. Adding or removing other
 * communities never shifts an existing community's anchor.
 */
function hashAnchor(key: string): SpherePoint {
  const u1 = (hash32(key) + 0.5) / 4294967296;
  const u2 = (hash32(`${key}::y`) + 0.5) / 4294967296;
  const z = 1 - 2 * u1;
  const r = Math.sqrt(Math.max(0, 1 - z * z));
  const lon = u2 * Math.PI * 2;
  return normalize({ x: r * Math.cos(lon), y: z, z: r * Math.sin(lon) });
}

interface Cap {
  members: number[];
  theta: number;
  center: SpherePoint;
  anchor: SpherePoint;
}

interface InterCommunityEdges {
  edgeI: Int32Array;
  edgeJ: Int32Array;
  edgeLogW: Float64Array;
}

function buildInterCommunityEdges(
  links: ReadonlyArray<GlobeModelLink> | undefined,
  nodeToCap: Int32Array,
  capCount: number,
): InterCommunityEdges {
  if (!links || links.length === 0 || capCount < 2) {
    return { edgeI: new Int32Array(0), edgeJ: new Int32Array(0), edgeLogW: new Float64Array(0) };
  }
  const totalNodes = nodeToCap.length;
  const weights = new Map<number, number>();
  for (let k = 0; k < links.length; k++) {
    const link = links[k];
    const s = link.sourceIndex;
    const t = link.targetIndex;
    if (!Number.isInteger(s) || !Number.isInteger(t) || s < 0 || s >= totalNodes || t < 0 || t >= totalNodes) {
      continue;
    }
    const ci = nodeToCap[s];
    const cj = nodeToCap[t];
    if (ci === cj) continue;
    const a = ci < cj ? ci : cj;
    const b = ci < cj ? cj : ci;
    const pairKey = a * capCount + b;
    weights.set(pairKey, (weights.get(pairKey) ?? 0) + 1);
  }
  const count = weights.size;
  const edgeI = new Int32Array(count);
  const edgeJ = new Int32Array(count);
  const edgeLogW = new Float64Array(count);
  let idx = 0;
  weights.forEach((w, pairKey) => {
    const a = Math.floor(pairKey / capCount);
    const b = pairKey - a * capCount;
    edgeI[idx] = a;
    edgeJ[idx] = b;
    edgeLogW[idx] = Math.log1p(w);
    idx++;
  });
  return { edgeI, edgeJ, edgeLogW };
}

/**
 * Tangent-space relaxation over community caps combining:
 * 1. Cap overlap repulsion when geodesic `gap < want`.
 * 2. Logarithmic dependency attraction when `w > 0` and `gap > want * 1.15`.
 * 3. Mild anchor restoring spring toward each cap's hash slot or warm-start vector.
 */
function relax(caps: Cap[], edges: InterCommunityEdges): void {
  const n = caps.length;
  if (n < 2) return;
  const pairs = (n * (n - 1)) / 2;
  const passes = Math.min(MAX_RELAX_PASSES, Math.floor(RELAX_PAIR_BUDGET / pairs));
  if (passes <= 0) return;

  const cx = new Float64Array(n), cy = new Float64Array(n), cz = new Float64Array(n);
  const ax = new Float64Array(n), ay = new Float64Array(n), az = new Float64Array(n);
  const wantR = new Float64Array(n);
  const cosR = new Float64Array(n);
  const sinR = new Float64Array(n);
  const mass = new Float64Array(n);
  for (let i = 0; i < n; i++) {
    cx[i] = caps[i].center.x; cy[i] = caps[i].center.y; cz[i] = caps[i].center.z;
    ax[i] = caps[i].anchor.x; ay[i] = caps[i].anchor.y; az[i] = caps[i].anchor.z;
    const r = caps[i].theta * REPULSE_MARGIN;
    wantR[i] = r;
    cosR[i] = Math.cos(r);
    sinR[i] = Math.sin(r);
    mass[i] = caps[i].members.length;
  }

  const dx = new Float64Array(n), dy = new Float64Array(n), dz = new Float64Array(n);
  const { edgeI, edgeJ, edgeLogW } = edges;
  const edgeCount = edgeI.length;

  for (let pass = 0; pass < passes; pass++) {
    dx.fill(0); dy.fill(0); dz.fill(0);

    // 1. Pairwise cap overlap repulsion (size-weighted so small new caps yield into open space).
    for (let i = 0; i < n; i++) {
      const aix = cx[i], aiy = cy[i], aiz = cz[i];
      const ri = wantR[i], cri = cosR[i], sri = sinR[i], mi = mass[i];
      for (let j = i + 1; j < n; j++) {
        const want = ri + wantR[j];
        if (want >= Math.PI) continue;
        const bjx = cx[j], bjy = cy[j], bjz = cz[j];
        let dot = aix * bjx + aiy * bjy + aiz * bjz;
        const cosWant = cri * cosR[j] - sri * sinR[j];
        if (dot <= cosWant) continue;
        if (dot > 1) dot = 1; else if (dot < -1) dot = -1;
        const gap = Math.acos(dot);
        if (gap >= want) continue;
        const overlap = (want - gap) * REPULSE_DAMP;
        const mj = mass[j];
        const invMass = 1 / (mi + mj);
        const pushA = overlap * (mj * invMass);
        const pushB = overlap * (mi * invMass);
        const tax = aix * dot - bjx, tay = aiy * dot - bjy, taz = aiz * dot - bjz;
        const tbx = bjx * dot - aix, tby = bjy * dot - aiy, tbz = bjz * dot - aiz;
        const la = Math.hypot(tax, tay, taz), lb = Math.hypot(tbx, tby, tbz);
        if (la < 1e-9 || lb < 1e-9) {
          if (dot > 0) {
            const p = perpendicular({ x: aix, y: aiy, z: aiz });
            dx[i] += p.x * pushA; dy[i] += p.y * pushA; dz[i] += p.z * pushA;
            dx[j] -= p.x * pushB; dy[j] -= p.y * pushB; dz[j] -= p.z * pushB;
          }
          continue;
        }
        const sa = pushA / la, sb = pushB / lb;
        dx[i] += tax * sa; dy[i] += tay * sa; dz[i] += taz * sa;
        dx[j] += tbx * sb; dy[j] += tby * sb; dz[j] += tbz * sb;
      }
    }

    // 2. Logarithmic dependency attraction over inter-community links.
    for (let e = 0; e < edgeCount; e++) {
      const i = edgeI[e], j = edgeJ[e];
      const want = wantR[i] + wantR[j];
      if (want >= Math.PI) continue;
      const attractFloor = want * ATTRACT_MARGIN;
      const aix = cx[i], aiy = cy[i], aiz = cz[i];
      const bjx = cx[j], bjy = cy[j], bjz = cz[j];
      let dot = aix * bjx + aiy * bjy + aiz * bjz;
      if (dot > 1) dot = 1; else if (dot < -1) dot = -1;
      const gap = Math.acos(dot);
      if (gap <= attractFloor) continue;
      // Tangent at a pointing toward b (and vice versa).
      const tax = bjx - aix * dot, tay = bjy - aiy * dot, taz = bjz - aiz * dot;
      const tbx = aix - bjx * dot, tby = aiy - bjy * dot, tbz = aiz - bjz * dot;
      const la = Math.hypot(tax, tay, taz), lb = Math.hypot(tbx, tby, tbz);
      if (la < 1e-9 || lb < 1e-9) continue;
      const pull = Math.min(MAX_ATTRACT_PULL, ATTRACT_STRENGTH * edgeLogW[e] * (gap - attractFloor));
      const sa = pull / la, sb = pull / lb;
      dx[i] += tax * sa; dy[i] += tay * sa; dz[i] += taz * sa;
      dx[j] += tbx * sb; dy[j] += tby * sb; dz[j] += tbz * sb;
    }

    // 3. Mild anchor restoring spring.
    for (let i = 0; i < n; i++) {
      const cix = cx[i], ciy = cy[i], ciz = cz[i];
      const ancx = ax[i], ancy = ay[i], ancz = az[i];
      let adot = cix * ancx + ciy * ancy + ciz * ancz;
      if (adot > 1) adot = 1; else if (adot < -1) adot = -1;
      const agap = Math.acos(adot);
      if (agap <= 1e-6) continue;
      const tx = ancx - cix * adot, ty = ancy - ciy * adot, tz = ancz - ciz * adot;
      const len = Math.hypot(tx, ty, tz);
      if (len < 1e-9) continue;
      const s = (agap * ANCHOR_SPRING) / len;
      dx[i] += tx * s; dy[i] += ty * s; dz[i] += tz * s;
    }

    let maxMove = 0;
    for (let i = 0; i < n; i++) {
      let stepX = dx[i], stepY = dy[i], stepZ = dz[i];
      const stepLen = Math.hypot(stepX, stepY, stepZ);
      if (stepLen < 1e-12) continue;
      if (stepLen > MAX_RELAX_STEP) {
        const clamp = MAX_RELAX_STEP / stepLen;
        stepX *= clamp; stepY *= clamp; stepZ *= clamp;
      }
      const nx = cx[i] + stepX, ny = cy[i] + stepY, nz = cz[i] + stepZ;
      const nlen = Math.hypot(nx, ny, nz);
      if (nlen >= 1e-12) {
        const ux = nx / nlen, uy = ny / nlen, uz = nz / nlen;
        const move = Math.hypot(ux - cx[i], uy - cy[i], uz - cz[i]);
        if (move > maxMove) maxMove = move;
        cx[i] = ux; cy[i] = uy; cz[i] = uz;
      }
    }
    if (maxMove < 1e-5) break;
  }

  for (let i = 0; i < n; i++) {
    caps[i].center = { x: cx[i], y: cy[i], z: cz[i] };
  }
}

/**
 * Smooth unit vector perpendicular to `c`: uses world-up everywhere except
 * within a tiny polar cap (`|y| >= 0.99`), avoiding octant-boundary 90-degree
 * frame flips when a cap centre shifts slightly across edits.
 */
function perpendicular(c: SpherePoint): SpherePoint {
  const axis: SpherePoint = Math.abs(c.y) < 0.99 ? { x: 0, y: 1, z: 0 } : { x: 1, y: 0, z: 0 };
  return normalize({
    x: axis.y * c.z - axis.z * c.y,
    y: axis.z * c.x - axis.x * c.z,
    z: axis.x * c.y - axis.y * c.x,
  });
}

export function layoutOnSphere(model: GlobeModelInput, options?: GlobeLayoutOptions): SpherePoint[] {
  const nodes = model.nodes;
  const total = nodes.length;
  if (total === 0) return [];

  const byKey = new Map<string, number[]>();
  nodes.forEach((node, index) => {
    const key = communityKey(node);
    const list = byKey.get(key);
    if (list) list.push(index); else byKey.set(key, [index]);
  });
  const keys = [...byKey.keys()].sort(compare);
  const previousCaps = options?.previousCaps;
  const nodeToCap = new Int32Array(total);
  const caps: Cap[] = keys.map((key, capIndex) => {
    const members = byKey.get(key) as number[];
    for (let k = 0; k < members.length; k++) nodeToCap[members[k]] = capIndex;
    const cosTheta = Math.max(-1, 1 - (2 * CAP_FILL * members.length) / total);
    const anchor = validUnitPoint(previousCaps?.get(key)) ?? hashAnchor(key);
    return { members, theta: Math.acos(cosTheta), center: { ...anchor }, anchor };
  });
  const edges = buildInterCommunityEdges(model.links, nodeToCap, caps.length);
  relax(caps, edges);

  const out: SpherePoint[] = new Array<SpherePoint>(total);
  for (const cap of caps) {
    const n = cap.members.length;
    // Hubs sit at the cap's centre, as the flat layout does; ids break ties.
    const ordered = [...cap.members].sort((a, b) => {
      const da = nodes[a].degree ?? nodes[a].val ?? 0, db = nodes[b].degree ?? nodes[b].val ?? 0;
      return db - da || compare(nodes[a].id, nodes[b].id) || a - b;
    });
    const c = cap.center;
    const u = perpendicular(c);
    const v: SpherePoint = { x: c.y * u.z - c.z * u.y, y: c.z * u.x - c.x * u.z, z: c.x * u.y - c.y * u.x };
    ordered.forEach((nodeIndex, k) => {
      const phi = n === 1 ? 0 : cap.theta * Math.sqrt(k / (n - 1 + 0.5));
      const alpha = k * GOLDEN_ANGLE;
      const sp = Math.sin(phi), cp = Math.cos(phi);
      const ca = Math.cos(alpha), sa = Math.sin(alpha);
      out[nodeIndex] = normalize({
        x: c.x * cp + sp * (u.x * ca + v.x * sa),
        y: c.y * cp + sp * (u.y * ca + v.y * sa),
        z: c.z * cp + sp * (u.z * ca + v.z * sa),
      });
    });
  }
  return out;
}

/**
 * Orthographic projection: yaw about the vertical axis, then pitch about the
 * horizontal one. Screen +x is right and +y is down; positive depth faces the
 * viewer. Pass `out` to reuse one scratch array (and its objects) across frames.
 */
export function projectOrthographic(
  points: readonly SpherePoint[],
  view: GlobeView,
  out: ProjectedPoint[] = [],
): ProjectedPoint[] {
  const pitch = clampPitch(view.pitch);
  const cy_ = Math.cos(view.yaw), sy = Math.sin(view.yaw);
  const cp = Math.cos(pitch), sp = Math.sin(pitch);
  const scale = view.radius * view.zoom;
  for (let i = 0; i < points.length; i++) {
    const p = points[i];
    const x1 = p.x * cy_ + p.z * sy;
    const z1 = -p.x * sy + p.z * cy_;
    const y2 = p.y * cp - z1 * sp;
    const z2 = p.y * sp + z1 * cp;
    const slot = out[i];
    if (slot) {
      slot.x = view.cx + x1 * scale;
      slot.y = view.cy - y2 * scale;
      slot.depth = z2;
      slot.front = z2 > 0;
    } else {
      out[i] = { x: view.cx + x1 * scale, y: view.cy - y2 * scale, depth: z2, front: z2 > 0 };
    }
  }
  out.length = points.length;
  return out;
}

/** The yaw/pitch that bring `point` to the front-centre of the globe. */
export function rotationToFace(point: SpherePoint): { yaw: number; pitch: number } {
  const horizontal = Math.hypot(point.x, point.z);
  const yaw = horizontal < 1e-12 ? 0 : Math.atan2(-point.x, point.z);
  return { yaw, pitch: clampPitch(Math.atan2(point.y, horizontal)) };
}

/**
 * Drag rotation: the surface follows the pointer. Dragging right turns the
 * front face right (yaw grows), dragging down tips it down (pitch grows).
 * `radius` is the on-screen sphere radius, so one radius of drag is one radian.
 */
export function rotateByDrag(
  rotation: { yaw: number; pitch: number },
  dx: number,
  dy: number,
  radius: number,
): { yaw: number; pitch: number } {
  const per = radius > 0 ? 1 / radius : 0;
  return { yaw: rotation.yaw + dx * per, pitch: clampPitch(rotation.pitch + dy * per) };
}

/** Interpolate between two rotations, taking the short way round in yaw. */
export function lerpRotation(
  from: { yaw: number; pitch: number },
  to: { yaw: number; pitch: number },
  t: number,
): { yaw: number; pitch: number } {
  const turn = Math.PI * 2;
  let delta = (to.yaw - from.yaw) % turn;
  if (delta > Math.PI) delta -= turn;
  else if (delta < -Math.PI) delta += turn;
  return { yaw: from.yaw + delta * t, pitch: from.pitch + (to.pitch - from.pitch) * t };
}
