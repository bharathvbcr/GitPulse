import { describe, expect, it } from "bun:test";
import { wallClockBudget } from "./support";
import { buildCodeGraphModel, type CodeGraphModel, type LaidOutNode } from "../src/graphPayload";
import { layoutOnSphere, projectOrthographic, type ProjectedPoint } from "../src/globeLayout";
import {
  DEFAULT_CODE_GRAPH_THEME,
  hitTestCodeGraph,
  paintCodeGraph,
  type CodeGraphGlobeFrame,
  type CodeGraphHit,
} from "../src/codeGraphRenderer";
import type { GraphVizLink, GraphVizNode } from "../src/types";

function globeRadiusRef(node: LaidOutNode, point: ProjectedPoint): number {
  return node.radius * (point.front ? 0.7 + 0.3 * point.depth : 0.6);
}

function dist2(ax: number, ay: number, bx: number, by: number): number {
  const dx = ax - bx;
  const dy = ay - by;
  return dx * dx + dy * dy;
}

function distToSegment(px: number, py: number, ax: number, ay: number, bx: number, by: number): number {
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

/** Exact linear reference matching the pre-index hitTestCodeGraph semantics. */
function hitTestLinearReference(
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
  if (globe) { panX = 0; panY = 0; scale = 1; }
  if (!Number.isFinite(scale) || scale <= 0) return null;
  const x = (cssX - panX) / scale;
  const y = (cssY - panY) / scale;

  let nearest: LaidOutNode | null = null;
  let nearestDistance = Infinity;
  for (let i = model.nodes.length - 1; i >= 0; i--) {
    const node = model.nodes[i];
    if (visibleIds && !visibleIds.has(node.id)) continue;
    if (proj && !proj[i].front) continue;
    const px = proj ? proj[i].x : node.x;
    const py = proj ? proj[i].y : node.y;
    const radius = proj ? globeRadiusRef(node, proj[i]) : node.radius;
    const r = Math.max(radius, 5 / scale) + 2 / scale;
    const distance = dist2(x, y, px, py);
    if (distance <= r * r && distance < nearestDistance) {
      nearest = node;
      nearestDistance = distance;
    }
  }
  if (nearest) return { kind: "node", id: nearest.id, node: nearest };

  const linkTol = 4 / scale;
  for (let i = 0; i < model.links.length; i++) {
    const link = model.links[i];
    const a = model.nodes[link.sourceIndex];
    const b = model.nodes[link.targetIndex];
    if (!a || !b) continue;
    if (visibleIds && (!visibleIds.has(a.id) || !visibleIds.has(b.id))) continue;
    if (proj && !(proj[link.sourceIndex].front && proj[link.targetIndex].front)) continue;
    const ax = proj ? proj[link.sourceIndex].x : a.x;
    const ay = proj ? proj[link.sourceIndex].y : a.y;
    const bx = proj ? proj[link.targetIndex].x : b.x;
    const by = proj ? proj[link.targetIndex].y : b.y;
    if (distToSegment(x, y, ax, ay, bx, by) <= linkTol) {
      return { kind: "link", id: `${link.source}→${link.target}`, linkIndex: i };
    }
  }
  return null;
}

function makeSyntheticGraph(nodeCount: number, communityCount: number, linkMultiplier = 2): CodeGraphModel {
  const nodes: GraphVizNode[] = [];
  for (let i = 0; i < nodeCount; i++) {
    const c = i % communityCount;
    nodes.push({
      id: `pkg${c}/file_${i}.ts`,
      name: `file_${i}.ts`,
      path: `pkg${c}/file_${i}.ts`,
      community: `pkg${c}`,
      language: "typescript",
      degree: 1 + ((i * 7) % 12),
    });
  }
  const links: GraphVizLink[] = [];
  const totalLinks = nodeCount * linkMultiplier;
  for (let i = 0; i < totalLinks; i++) {
    const src = i % nodeCount;
    // Mix of intra-community and cross-community links.
    const dst = i % 3 === 0
      ? (src + communityCount) % nodeCount
      : (src + 1 + ((i * 13) % Math.max(1, nodeCount - 1))) % nodeCount;
    if (src === dst) continue;
    links.push({
      source: nodes[src].id,
      target: nodes[dst].id,
      kind: "calls",
    });
  }
  return buildCodeGraphModel({ nodes, links }, 1200, 800);
}

interface RecordedPath {
  kind: "line" | "bezier";
  from: [number, number];
  to: [number, number];
  cp1?: [number, number];
  cp2?: [number, number];
  lineWidth: number;
}

function makeMockCanvasContext(): { ctx: CanvasRenderingContext2D; paths: RecordedPath[] } {
  const paths: RecordedPath[] = [];
  let currentX = 0;
  let currentY = 0;
  let inPath = false;
  const ctx = {
    globalAlpha: 1,
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    font: "",
    textAlign: "left",
    textBaseline: "alphabetic",
    save() {},
    restore() {},
    clearRect() {},
    fillRect() {},
    translate() {},
    scale() {},
    beginPath() {
      inPath = true;
    },
    arc() {
      inPath = false;
    },
    moveTo(x: number, y: number) {
      currentX = x;
      currentY = y;
    },
    lineTo(x: number, y: number) {
      if (inPath) {
        paths.push({
          kind: "line",
          from: [currentX, currentY],
          to: [x, y],
          lineWidth: ctx.lineWidth,
        });
      }
      currentX = x;
      currentY = y;
    },
    bezierCurveTo(cp1x: number, cp1y: number, cp2x: number, cp2y: number, x: number, y: number) {
      if (inPath) {
        paths.push({
          kind: "bezier",
          from: [currentX, currentY],
          cp1: [cp1x, cp1y],
          cp2: [cp2x, cp2y],
          to: [x, y],
          lineWidth: ctx.lineWidth,
        });
      }
      currentX = x;
      currentY = y;
    },
    fill() {},
    stroke() {
      inPath = false;
    },
    fillText() {},
  };
  return { ctx: ctx as unknown as CanvasRenderingContext2D, paths };
}

describe("hitTestCodeGraph spatial grid parity", () => {
  it("matches linear reference across flat nodes, links, misses, and zoom scales", () => {
    const model = makeSyntheticGraph(240, 8, 2);
    const probes: Array<[number, number]> = [];
    // Probe node centers, slight offsets, link midpoints, and empty-space points.
    for (let i = 0; i < model.nodes.length; i += 5) {
      const n = model.nodes[i];
      probes.push([n.x, n.y], [n.x + n.radius * 0.8, n.y - 1.5], [n.x + 19, n.y + 13]);
    }
    for (let i = 0; i < model.links.length; i += 7) {
      const l = model.links[i];
      const a = model.nodes[l.sourceIndex];
      const b = model.nodes[l.targetIndex];
      probes.push([(a.x + b.x) / 2, (a.y + b.y) / 2], [a.x * 0.7 + b.x * 0.3 + 1.5, a.y * 0.7 + b.y * 0.3 - 1.5]);
    }
    probes.push([-500, -500], [5000, 5000]);

    const views = [
      { panX: 0, panY: 0, scale: 0.02 }, // very small scale -> linear fallback
      { panX: 40, panY: -25, scale: 0.35 },
      { panX: 0, panY: 0, scale: 1 },
      { panX: -120, panY: 85, scale: 2.5 },
      { panX: 15, panY: 10, scale: 6 },
    ];

    for (const view of views) {
      for (const [cx, cy] of probes) {
        const cssX = cx * view.scale + view.panX;
        const cssY = cy * view.scale + view.panY;
        const actual = hitTestCodeGraph(model, cssX, cssY, view.panX, view.panY, view.scale);
        const expected = hitTestLinearReference(model, cssX, cssY, view.panX, view.panY, view.scale);
        expect(actual).toEqual(expected);
      }
    }
  });

  it("preserves exact reverse draw-order tie-breaking for overlapping and equidistant nodes", () => {
    const model: CodeGraphModel = {
      nodes: [
        { id: "n0", name: "n0", label: "n0", x: 100, y: 100, radius: 6, colorIndex: 0, community: "a" },
        { id: "n1", name: "n1", label: "n1", x: 100, y: 100, radius: 6, colorIndex: 0, community: "a" },
        { id: "n2", name: "n2", label: "n2", x: 200, y: 100, radius: 6, colorIndex: 1, community: "b" },
        { id: "n3", name: "n3", label: "n3", x: 208, y: 100, radius: 6, colorIndex: 1, community: "b" },
      ],
      links: [],
      communities: [],
      counts: null,
      level: null,
      generationId: null,
      warnings: [],
    };

    // Exact same position: higher draw index (n1) must win.
    const samePos = hitTestCodeGraph(model, 100, 100, 0, 0, 1);
    expect(samePos).toEqual(hitTestLinearReference(model, 100, 100, 0, 0, 1));
    expect(samePos?.id).toBe("n1");

    // Equidistant midpoint (204, 100): higher draw index (n3) must win.
    const midpoint = hitTestCodeGraph(model, 204, 100, 0, 0, 1);
    expect(midpoint).toEqual(hitTestLinearReference(model, 204, 100, 0, 0, 1));
    expect(midpoint?.id).toBe("n3");

    // Slightly closer to n2: smaller distance wins even though n3 has higher draw index.
    const closerToN2 = hitTestCodeGraph(model, 203.5, 100, 0, 0, 1);
    expect(closerToN2).toEqual(hitTestLinearReference(model, 203.5, 100, 0, 0, 1));
    expect(closerToN2?.id).toBe("n2");
  });

  it("respects visibleIds for both nodes and links", () => {
    const model: CodeGraphModel = {
      nodes: [
        { id: "a", name: "a", label: "a", x: 100, y: 100, radius: 6, colorIndex: 0, community: "c0" },
        { id: "b", name: "b", label: "b", x: 100, y: 100, radius: 6, colorIndex: 0, community: "c0" },
        { id: "c", name: "c", label: "c", x: 300, y: 100, radius: 6, colorIndex: 1, community: "c1" },
      ],
      links: [
        { source: "b", target: "c", sourceIndex: 1, targetIndex: 2, kind: "calls" },
        { source: "a", target: "c", sourceIndex: 0, targetIndex: 2, kind: "calls" },
      ],
      communities: [],
      counts: null,
      level: null,
      generationId: null,
      warnings: [],
    };

    const visibleOnlyAC = new Set(["a", "c"]);
    // Hiding b exposes a at (100, 100).
    const nodeHit = hitTestCodeGraph(model, 100, 100, 0, 0, 1, visibleOnlyAC);
    expect(nodeHit).toEqual(hitTestLinearReference(model, 100, 100, 0, 0, 1, visibleOnlyAC));
    expect(nodeHit?.id).toBe("a");

    // Hiding b skips link 0 (b->c) and hits link 1 (a->c) at midpoint (200, 100).
    const linkHit = hitTestCodeGraph(model, 200, 100, 0, 0, 1, visibleOnlyAC);
    expect(linkHit).toEqual(hitTestLinearReference(model, 200, 100, 0, 0, 1, visibleOnlyAC));
    expect(linkHit).toEqual({ kind: "link", id: "a→c", linkIndex: 1 });
  });

  it("filters back-hemisphere nodes and links in globe mode", () => {
    const model = makeSyntheticGraph(120, 6, 2);
    const sphere = layoutOnSphere(model);
    const projection = projectOrthographic(sphere, { yaw: 0.7, pitch: -0.3, zoom: 1, cx: 400, cy: 300, radius: 220 });
    const globe: CodeGraphGlobeFrame = { projection, cx: 400, cy: 300, radius: 220 };

    // Verify back-hemisphere nodes are never returned and all probes match linear reference.
    for (let i = 0; i < model.nodes.length; i++) {
      const p = projection[i];
      const actual = hitTestCodeGraph(model, p.x, p.y, 0, 0, 1, null, globe);
      const expected = hitTestLinearReference(model, p.x, p.y, 0, 0, 1, null, globe);
      expect(actual).toEqual(expected);
      if (actual?.kind === "node") {
        const hitIndex = model.nodes.indexOf(actual.node!);
        expect(projection[hitIndex].front).toBe(true);
      }
      if (actual?.kind === "link") {
        const link = model.links[actual.linkIndex!];
        expect(projection[link.sourceIndex].front).toBe(true);
        expect(projection[link.targetIndex].front).toBe(true);
      }
    }
  });

  it("handles empty models, invalid scales, and oversized links safely", () => {
    const empty = buildCodeGraphModel({ nodes: [], links: [] }, 800, 600);
    expect(hitTestCodeGraph(empty, 100, 100, 0, 0, 1)).toBeNull();

    const model: CodeGraphModel = {
      nodes: [
        { id: "farA", name: "farA", label: "farA", x: 0, y: 0, radius: 5, colorIndex: 0, community: "a" },
        { id: "farB", name: "farB", label: "farB", x: 20_000, y: 0, radius: 5, colorIndex: 1, community: "b" },
      ],
      links: [{ source: "farA", target: "farB", sourceIndex: 0, targetIndex: 1, kind: "calls" }],
      communities: [],
      counts: null,
      level: null,
      generationId: null,
      warnings: [],
    };
    expect(hitTestCodeGraph(model, 0, 0, 0, 0, 0)).toBeNull();
    expect(hitTestCodeGraph(model, 0, 0, 0, 0, -1)).toBeNull();
    expect(hitTestCodeGraph(model, 0, 0, 0, 0, Number.NaN)).toBeNull();

    // Link spanning > 512 cells lands in largeLinks and is still hit at its midpoint.
    const midHit = hitTestCodeGraph(model, 10_000, 1, 0, 0, 1);
    expect(midHit).toEqual(hitTestLinearReference(model, 10_000, 1, 0, 0, 1));
    expect(midHit).toEqual({ kind: "link", id: "farA→farB", linkIndex: 0 });
  });
});

describe("hitTestCodeGraph 5,000-node benchmark", () => {
  it("beats linear hitTestCodeGraph within wallClockBudget on a 5,000-node graph", () => {
    const model = makeSyntheticGraph(5_000, 24, 2);
    // Warm the lazy WeakMap spatial index once (mirrors first hover after layout).
    hitTestCodeGraph(model, -999, -999, 0, 0, 1);

    const queryCount = 200;
    const queries: Array<[number, number]> = [];
    for (let i = 0; i < queryCount; i++) {
      // Spread across the viewport: mix of misses, link-adjacent, and node hits.
      const x = ((i * 97) % 1180) + 10;
      const y = ((i * 53) % 780) + 10;
      queries.push([x, y]);
    }

    // Verify exact parity on every benchmark query first.
    for (const [x, y] of queries) {
      expect(hitTestCodeGraph(model, x, y, 0, 0, 1)).toEqual(hitTestLinearReference(model, x, y, 0, 0, 1));
    }

    const linearStart = performance.now();
    for (const [x, y] of queries) {
      hitTestLinearReference(model, x, y, 0, 0, 1);
    }
    const linearMs = performance.now() - linearStart;

    const indexedStart = performance.now();
    for (const [x, y] of queries) {
      hitTestCodeGraph(model, x, y, 0, 0, 1);
    }
    const indexedMs = performance.now() - indexedStart;

    expect(indexedMs).toBeLessThan(linearMs);
    expect(indexedMs).toBeLessThan(wallClockBudget(50));
  });
});

describe("paintCodeGraph bundled overview edges", () => {
  it("bundles passive cross-community links through centroids while keeping intra-community and active links straight", () => {
    const model: CodeGraphModel = {
      nodes: [
        { id: "a1", name: "a1", label: "a1", x: 80, y: 120, radius: 5, colorIndex: 0, community: "alpha" },
        { id: "a2", name: "a2", label: "a2", x: 140, y: 160, radius: 5, colorIndex: 0, community: "alpha" },
        { id: "b1", name: "b1", label: "b1", x: 520, y: 280, radius: 5, colorIndex: 1, community: "beta" },
        { id: "b2", name: "b2", label: "b2", x: 580, y: 340, radius: 5, colorIndex: 1, community: "beta" },
      ],
      links: [
        // 0: cross-community (alpha -> beta)
        { source: "a1", target: "b1", sourceIndex: 0, targetIndex: 2, kind: "calls" },
        // 1: intra-community (alpha -> alpha)
        { source: "a1", target: "a2", sourceIndex: 0, targetIndex: 1, kind: "calls" },
        // 2: cross-community (a2 -> b2)
        { source: "a2", target: "b2", sourceIndex: 1, targetIndex: 3, kind: "calls" },
      ],
      communities: [
        { name: "alpha", label: "alpha", count: 2, shown: 2, colorIndex: 0, bounds: { x: 110, y: 140, radius: 60 } },
        { name: "beta", label: "beta", count: 2, shown: 2, colorIndex: 1, bounds: { x: 550, y: 310, radius: 60 } },
      ],
      counts: null,
      level: null,
      generationId: null,
      warnings: [],
    };

    // Passive overview: cross-community links use bezierCurveTo pulled toward centroids; intra-community stays straight.
    const overview = makeMockCanvasContext();
    paintCodeGraph(overview.ctx, {
      model,
      widthCss: 800,
      heightCss: 600,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: null,
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: false,
    });

    const beziers = overview.paths.filter((p) => p.kind === "bezier");
    const lines = overview.paths.filter((p) => p.kind === "line");
    expect(beziers).toHaveLength(2);
    expect(lines).toHaveLength(1);
    expect(lines[0].from).toEqual([80, 120]);
    expect(lines[0].to).toEqual([140, 160]);

    // Verify Holten control points for a1 (80,120) -> b1 (520,280) with centroids (110,140) and (550,310).
    const firstBezier = beziers[0];
    expect(firstBezier.from).toEqual([80, 120]);
    expect(firstBezier.to).toEqual([520, 280]);
    expect(firstBezier.cp1![0]).toBeCloseTo(0.75 * 110 + 0.25 * ((2 * 80 + 520) / 3), 6);
    expect(firstBezier.cp1![1]).toBeCloseTo(0.75 * 140 + 0.25 * ((2 * 120 + 280) / 3), 6);
    expect(firstBezier.cp2![0]).toBeCloseTo(0.75 * 550 + 0.25 * ((80 + 2 * 520) / 3), 6);
    expect(firstBezier.cp2![1]).toBeCloseTo(0.75 * 310 + 0.25 * ((120 + 2 * 280) / 3), 6);

    // Focused node (selectedId = "a1"): links touching a1 become straight (with arrowheads), while passive a2->b2 remains bundled.
    const focused = makeMockCanvasContext();
    paintCodeGraph(focused.ctx, {
      model,
      widthCss: 800,
      heightCss: 600,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: "a1",
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: false,
    });
    expect(focused.paths.filter((p) => p.kind === "bezier")).toHaveLength(1);
    // 2 active straight links + 2 arrowhead segments each = 6 straight lineTo commands.
    expect(focused.paths.filter((p) => p.kind === "line")).toHaveLength(6);

    // Traced edge (linkIndex 0): traced link becomes straight, other cross-community link remains bundled.
    const traced = makeMockCanvasContext();
    paintCodeGraph(traced.ctx, {
      model,
      widthCss: 800,
      heightCss: 600,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: null,
      hoveredId: null,
      traceEdges: new Set([0]),
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: false,
    });
    expect(traced.paths.filter((p) => p.kind === "bezier")).toHaveLength(1);
    // link 0 straight + 2 arrowhead segments + link 1 intra-community straight = 4 lines.
    expect(traced.paths.filter((p) => p.kind === "line")).toHaveLength(4);
  });

  it("bundles passive cross-community links through visible cap centers in globe mode", () => {
    const model: CodeGraphModel = {
      nodes: [
        { id: "a1", name: "a1", label: "a1", x: 0, y: 0, radius: 5, colorIndex: 0, community: "alpha" },
        { id: "a2", name: "a2", label: "a2", x: 0, y: 0, radius: 5, colorIndex: 0, community: "alpha" },
        { id: "b1", name: "b1", label: "b1", x: 0, y: 0, radius: 5, colorIndex: 1, community: "beta" },
        { id: "b2", name: "b2", label: "b2", x: 0, y: 0, radius: 5, colorIndex: 1, community: "beta" },
      ],
      links: [
        { source: "a1", target: "b1", sourceIndex: 0, targetIndex: 2, kind: "calls" },
        { source: "a1", target: "a2", sourceIndex: 0, targetIndex: 1, kind: "calls" },
      ],
      communities: [
        { name: "alpha", label: "alpha", count: 2, shown: 2, colorIndex: 0, bounds: null },
        { name: "beta", label: "beta", count: 2, shown: 2, colorIndex: 1, bounds: null },
      ],
      counts: null,
      level: null,
      generationId: null,
      warnings: [],
    };
    const projection: ProjectedPoint[] = [
      { x: 200, y: 200, depth: 0.9, front: true },
      { x: 240, y: 240, depth: 0.85, front: true },
      { x: 500, y: 300, depth: 0.9, front: true },
      { x: 540, y: 340, depth: 0.85, front: true },
    ];
    const globe: CodeGraphGlobeFrame = { projection, cx: 400, cy: 300, radius: 260 };

    const out = makeMockCanvasContext();
    paintCodeGraph(out.ctx, {
      model,
      widthCss: 800,
      heightCss: 600,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: null,
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: false,
      globe,
    });

    const beziers = out.paths.filter((p) => p.kind === "bezier");
    const lines = out.paths.filter((p) => p.kind === "line");
    expect(beziers).toHaveLength(1);
    expect(lines).toHaveLength(1);
    // Visible cap centers: alpha = (220, 220), beta = (520, 320).
    expect(beziers[0].cp1![0]).toBeCloseTo(0.75 * 220 + 0.25 * ((2 * 200 + 500) / 3), 6);
    expect(beziers[0].cp1![1]).toBeCloseTo(0.75 * 220 + 0.25 * ((2 * 200 + 300) / 3), 6);
    expect(beziers[0].cp2![0]).toBeCloseTo(0.75 * 520 + 0.25 * ((200 + 2 * 500) / 3), 6);
    expect(beziers[0].cp2![1]).toBeCloseTo(0.75 * 320 + 0.25 * ((200 + 2 * 300) / 3), 6);
  });
});

/** Records each stroke and fill with the style and the shapes it painted. */
function makePaintLog() {
  type Paint = { op: "stroke" | "fill"; alpha: number; style: string; segments: number; arcs: Array<[number, number]> };
  const log: Paint[] = [];
  let segments = 0;
  let arcs: Array<[number, number]> = [];
  const paint = (op: Paint["op"]) =>
    log.push({ op, alpha: ctx.globalAlpha, style: op === "fill" ? ctx.fillStyle : ctx.strokeStyle, segments, arcs: [...arcs] });
  const ctx = {
    globalAlpha: 1, fillStyle: "", strokeStyle: "", lineWidth: 1, font: "", textAlign: "", textBaseline: "",
    save() {}, restore() {}, clearRect() {}, fillRect() {}, translate() {}, scale() {}, fillText() {}, moveTo() {},
    beginPath() { segments = 0; arcs = []; },
    lineTo() { segments++; },
    bezierCurveTo() { segments++; },
    arc(x: number, y: number) { arcs.push([x, y]); },
    fill() { paint("fill"); },
    stroke() { paint("stroke"); },
  };
  return { ctx: ctx as unknown as CanvasRenderingContext2D, log };
}

describe("paintCodeGraph batching", () => {
  const node = (id: string, x: number, y: number): LaidOutNode =>
    ({ id, name: id, label: id, x, y, radius: 4, colorIndex: 0, community: "a" });
  /** `count` links from a to b, plus one too short to see (c to d). */
  const dense = (count: number): CodeGraphModel => ({
    nodes: [node("a", 100, 100), node("b", 300, 100), node("c", 200, 200), node("d", 201, 200)],
    links: [
      ...Array.from({ length: count }, () => ({ source: "a", target: "b", sourceIndex: 0, targetIndex: 1 })),
      { source: "c", target: "d", sourceIndex: 2, targetIndex: 3 },
    ],
    communities: [], counts: null, level: null, generationId: null, warnings: [],
  });
  const quietStrokes = (model: CodeGraphModel, extra: { scale?: number; selectedId?: string } = {}) => {
    const out = makePaintLog();
    paintCodeGraph(out.ctx, {
      model, widthCss: 800, heightCss: 600, panX: 0, panY: 0, scale: 1,
      theme: DEFAULT_CODE_GRAPH_THEME, ...extra,
    });
    return out.log;
  };
  const muted = (log: ReturnType<typeof quietStrokes>) =>
    log.filter((p) => p.op === "stroke" && p.style === DEFAULT_CODE_GRAPH_THEME.linkMuted && p.segments > 0);
  const total = (paints: Array<{ segments: number }>) => paints.reduce((n, p) => n + p.segments, 0);

  it("strokes quiet edges in chunks and skips the ones too short to see", () => {
    const paints = muted(quietStrokes(dense(9000)));
    expect(paints.map((p) => p.segments)).toEqual([4000, 4000, 1000]);
  });

  it("holds quiet edges to a budget, lower when zoomed out", () => {
    expect(total(muted(quietStrokes(dense(30_000))))).toBe(10_000);
    expect(total(muted(quietStrokes(dense(30_000), { scale: 0.4 })))).toBe(6_000);
  });

  it("never drops an active edge, however short or numerous", () => {
    const log = quietStrokes(dense(30_000), { selectedId: "a" });
    // One stroke: 30,000 edges, each with a two-segment arrowhead.
    expect(log.filter((p) => p.op === "stroke" && p.segments === 90_000)).toHaveLength(1);
    const short = quietStrokes(dense(1), { selectedId: "c" });
    expect(short.filter((p) => p.op === "stroke" && p.segments === 3 && p.alpha === 0.9)).toHaveLength(1);
  });

  it("fills alike nodes together and the selected node last", () => {
    const fills = quietStrokes(dense(1), { selectedId: "b" }).filter((p) => p.op === "fill" && p.arcs.length > 0);
    expect(fills.map((p) => p.arcs.length).reduce((n, k) => n + k, 0)).toBe(5);
    expect(fills.length).toBeLessThanOrEqual(4);
    expect(fills.at(-1)?.arcs).toEqual([[300, 100]]);
  });
});
