import { describe, expect, it } from "bun:test";
import {
  DEFAULT_CODE_GRAPH_THEME,
  GLOBE_LABEL_MIN_DEPTH,
  LABEL_GRID_CELL_PX,
  SpatialLabelGrid,
  paintCodeGraph,
  placeCodeGraphLabels,
  type CodeGraphGlobeFrame,
  type CodeGraphPaintRequest,
  type ScreenLabelRect,
} from "../src/codeGraphRenderer";
import { buildCodeGraphModel, nodeCommunity, type CodeGraphModel } from "../src/graphPayload";
import { layoutOnSphere, projectOrthographic, rotationToFace } from "../src/globeLayout";
import { wallClockBudget } from "./support";

interface DatasetSpec {
  name: string;
  shownNodes: number;
  rawNodes: number;
  communities: number;
  hubCallers: number[];
}

/**
 * Deterministic datasets matching the 5 benchmark scales from the specification:
 * DevCouncil files (2.8k), GitPulse files (4.3k), DevCouncil 5k symbols,
 * DevCouncil full symbols (48.9k raw / 5k shown), and GitPulse full symbols (112k raw / 5k shown).
 */
const BENCHMARK_DATASETS: readonly DatasetSpec[] = [
  {
    name: "DevCouncil files (2.8k)",
    shownNodes: 2_789,
    rawNodes: 2_789,
    communities: 26,
    hubCallers: [52, 46, 42, 38, 36, 34, 32, 30, 28, 26],
  },
  {
    name: "GitPulse files (4.3k)",
    shownNodes: 4_289,
    rawNodes: 4_289,
    communities: 34,
    hubCallers: [72, 64, 58, 52, 48, 44, 42, 38, 36, 34],
  },
  {
    name: "DevCouncil 5k symbols",
    shownNodes: 5_000,
    rawNodes: 5_000,
    communities: 42,
    hubCallers: [78, 70, 64, 58, 54, 50, 46, 42, 38, 36],
  },
  {
    name: "DevCouncil 48.9k symbols (5k shown)",
    shownNodes: 5_000,
    rawNodes: 48_934,
    communities: 48,
    hubCallers: [84, 76, 68, 62, 56, 52, 48, 44, 40, 38],
  },
  {
    name: "GitPulse 112k symbols (5k shown)",
    shownNodes: 5_000,
    rawNodes: 112_364,
    communities: 52,
    hubCallers: [88, 80, 72, 66, 60, 56, 52, 48, 44, 40],
  },
];

function buildBenchmarkModel(spec: DatasetSpec): { model: CodeGraphModel; hubIds: string[] } {
  const nodes: Array<{
    id: string;
    name: string;
    path: string;
    kind: string;
    community: string;
    degree: number;
  }> = [];
  const links: Array<{ source: string; target: string; kind: string }> = [];
  const hubIds: string[] = [];

  for (let h = 0; h < spec.hubCallers.length; h++) {
    const id = `hub_${h}`;
    hubIds.push(id);
    const comm = `area_${h % spec.communities}`;
    nodes.push({
      id,
      name: `coreHub_${h}`,
      path: `src/${comm}/hub_${h}.ts`,
      kind: "function",
      community: comm,
      degree: spec.hubCallers[h] + 12,
    });
  }

  let cursor = nodes.length;
  for (let h = 0; h < spec.hubCallers.length; h++) {
    const count = spec.hubCallers[h];
    const comm = `area_${h % spec.communities}`;
    for (let c = 0; c < count && cursor < spec.shownNodes; c++, cursor++) {
      const id = `n_${cursor}`;
      // Most callers live in the same community as the hub, producing dense local clusters.
      const callerComm = c % 5 === 0 ? `area_${(h + 1 + (c % 4)) % spec.communities}` : comm;
      nodes.push({
        id,
        name: `callerFn_${cursor}`,
        path: `src/${callerComm}/mod_${c % 12}.ts`,
        kind: "function",
        community: callerComm,
        degree: 2 + (c % 8),
      });
      links.push({ source: id, target: `hub_${h}`, kind: "call" });
    }
  }

  for (; cursor < spec.shownNodes; cursor++) {
    const comm = `area_${cursor % spec.communities}`;
    nodes.push({
      id: `n_${cursor}`,
      name: `sym_${cursor}`,
      path: `src/${comm}/f_${cursor % 20}.ts`,
      kind: "function",
      community: comm,
      degree: 1 + (cursor % 5),
    });
  }

  const model = buildCodeGraphModel({
    nodes,
    links,
    counts: {
      nodes_shown: spec.shownNodes,
      nodes_total: spec.rawNodes,
      nodes_truncated: spec.rawNodes > spec.shownNodes,
    },
  });
  return { model, hubIds };
}

/**
 * Reference baseline single-slot labeler mirroring the original codeGraphRenderer.ts
 * L189-L203 and L351-L369 behavior for direct apples-to-apples comparison.
 */
function runBaselineSingleSlotLabeler(
  model: CodeGraphModel,
  widthCss: number,
  heightCss: number,
  panX: number,
  panY: number,
  scale: number,
  selectedId: string,
): Set<string> {
  const top = -panY / scale;
  const bottom = (heightCss - panY) / scale;
  const left = -panX / scale;
  const right = (widthCss - panX) / scale;
  const outside = (minX: number, minY: number, maxX: number, maxY: number) =>
    maxX < left || minX > right || maxY < top || minY > bottom;

  const neighbors = new Set<string>([selectedId]);
  for (const link of model.links) {
    if (link.source === selectedId) neighbors.add(link.target);
    if (link.target === selectedId) neighbors.add(link.source);
  }

  const occupied: ScreenLabelRect[] = [];
  const placedTexts = new Set<string>();
  const label = (text: string, x: number, y: number, priority = false) => {
    const short = text.length > 32 ? text.slice(0, 29) + "…" : text;
    const w = (short.length * 6.7) / scale + 10 / scale;
    const h = 18 / scale;
    const box = { x: x - w / 2, y, w, h };
    if (
      !priority &&
      occupied.some(
        (b) => box.x < b.x + b.w && box.x + w > b.x && y < b.y + b.h && y + h > b.y,
      )
    ) {
      return;
    }
    occupied.push(box);
    placedTexts.add(short);
  };

  for (const group of model.communities) {
    if (!group.bounds || group.shown < 2) continue;
    const { x, y, radius } = group.bounds;
    const pad = 30 / scale;
    if (outside(x - radius - pad, y - radius - pad, x + radius + pad, y + radius + pad)) continue;
    if (radius * scale > 28 && occupied.length < 40 && y - radius >= top && y - radius <= bottom) {
      label(`${group.label} · ${group.shown}`, x, y - radius - 26 / scale);
    }
  }

  const candidates: Array<{ node: (typeof model.nodes)[number]; i: number }> = [];
  for (let i = 0; i < model.nodes.length; i++) {
    const n = model.nodes[i];
    const x = n.x * scale + panX;
    const y = n.y * scale + panY;
    if (
      x >= 0 &&
      x <= widthCss &&
      y >= 0 &&
      y <= heightCss &&
      (n.id === selectedId || neighbors.has(n.id))
    ) {
      candidates.push({ node: n, i });
    }
  }
  candidates.sort(
    (a, b) => Number(b.node.id === selectedId) - Number(a.node.id === selectedId) || b.node.radius - a.node.radius,
  );
  for (const { node } of candidates.slice(0, 80)) {
    label(node.label || node.name || node.id, node.x, node.y + node.radius + 5 / scale, node.id === selectedId);
  }
  return placedTexts;
}

function createFastBenchmarkContext() {
  let tx = 0;
  let ty = 0;
  let sx = 1;
  let sy = 1;
  const stack: Array<[number, number, number, number]> = [];
  let lastRect: ScreenLabelRect | null = null;
  const boxes: ScreenLabelRect[] = [];
  const texts = new Set<string>();

  const ctx = {
    fillStyle: "",
    strokeStyle: "",
    globalAlpha: 1,
    lineWidth: 1,
    font: "",
    textAlign: "start",
    textBaseline: "alphabetic",
    save() {
      stack.push([tx, ty, sx, sy]);
    },
    restore() {
      const prev = stack.pop();
      if (!prev) return;
      [tx, ty, sx, sy] = prev;
    },
    translate(x: number, y: number) {
      tx += x * sx;
      ty += y * sy;
    },
    scale(x: number, y: number) {
      sx *= x;
      sy *= y;
    },
    clearRect() {},
    fillRect(x: number, y: number, w: number, h: number) {
      lastRect = { x: x * sx + tx, y: y * sy + ty, w: w * sx, h: h * sy };
    },
    fillText(text: string) {
      if (lastRect) {
        boxes.push(lastRect);
        texts.add(text);
        lastRect = null;
      }
    },
    beginPath() {},
    moveTo() {},
    lineTo() {},
    bezierCurveTo() {},
    arc() {},
    fill() {},
    stroke() {},
  };

  return {
    ctx: ctx as unknown as CanvasRenderingContext2D,
    boxes,
    texts,
    reset() {
      boxes.length = 0;
      texts.clear();
      lastRect = null;
      tx = 0;
      ty = 0;
      sx = 1;
      sy = 1;
      stack.length = 0;
    },
  };
}

function countOverlaps(boxes: readonly ScreenLabelRect[]): number {
  let overlaps = 0;
  for (let i = 0; i < boxes.length; i++) {
    const a = boxes[i];
    for (let j = i + 1; j < boxes.length; j++) {
      const b = boxes[j];
      if (
        a.x < b.x + b.w - 1e-6 &&
        a.x + a.w > b.x + 1e-6 &&
        a.y < b.y + b.h - 1e-6 &&
        a.y + a.h > b.y + 1e-6
      ) {
        overlaps++;
      }
    }
  }
  return overlaps;
}

describe("callout halo benchmark vs baseline single-slot labeler", () => {
  const widthCss = 1280;
  const heightCss = 800;
  const scale = 1.5;

  it("beats baseline caller_label_coverage_pct across all 5 scales, exceeds 40% on DevCouncil 5k symbols, with 0 overlaps and < 1.5 ms frame labeler time", () => {
    const stub = createFastBenchmarkContext();
    const summary: Array<{
      dataset: string;
      baselinePct: number;
      haloPct: number;
      overlaps: number;
      avgMs: number;
    }> = [];

    for (const spec of BENCHMARK_DATASETS) {
      const { model, hubIds } = buildBenchmarkModel(spec);
      const nodeById = new Map(model.nodes.map((n) => [n.id, n]));
      const callersByHub = new Map<string, string[]>();
      for (const id of hubIds) callersByHub.set(id, []);
      for (const link of model.links) {
        const list = callersByHub.get(link.target);
        if (list) list.push(link.source);
      }

      let totalVisibleCallers = 0;
      let baselineLabeled = 0;
      let haloLabeled = 0;
      let totalOverlaps = 0;

      const nodeIdxById = new Map(model.nodes.map((n, i) => [n.id, i]));
      // Warm up JIT on labeler before timing.
      const firstHub = nodeById.get(hubIds[0])!;
      const firstHubIdx = nodeIdxById.get(firstHub.id)!;
      const firstNeighbors = new Set<string>([firstHub.id, ...(callersByHub.get(firstHub.id) ?? [])]);
      const warmReq: CodeGraphPaintRequest = {
        model,
        widthCss,
        heightCss,
        panX: widthCss / 2 - firstHub.x * scale,
        panY: heightCss / 2 - firstHub.y * scale,
        scale,
        selectedId: firstHub.id,
        hoveredId: null,
        theme: DEFAULT_CODE_GRAPH_THEME,
        showLabels: true,
      };
      for (let w = 0; w < 3; w++) {
        placeCodeGraphLabels(warmReq, new SpatialLabelGrid(LABEL_GRID_CELL_PX), firstHubIdx, -1, firstNeighbors, firstHub.id);
      }

      let labelerElapsedMs = 0;
      for (const hubId of hubIds) {
        const hub = nodeById.get(hubId)!;
        const hubIdx = nodeIdxById.get(hubId)!;
        const panX = widthCss / 2 - hub.x * scale;
        const panY = heightCss / 2 - hub.y * scale;
        const hubNeighbors = new Set<string>([hubId, ...(callersByHub.get(hubId) ?? [])]);

        const visibleCallers = (callersByHub.get(hubId) ?? []).filter((cid) => {
          const n = nodeById.get(cid);
          if (!n) return false;
          const sx = n.x * scale + panX;
          const sy = n.y * scale + panY;
          return sx >= 0 && sx <= widthCss && sy >= 0 && sy <= heightCss;
        });
        totalVisibleCallers += visibleCallers.length;

        const baseTexts = runBaselineSingleSlotLabeler(model, widthCss, heightCss, panX, panY, scale, hubId);
        for (const cid of visibleCallers) {
          const n = nodeById.get(cid)!;
          const txt = n.label || n.name || n.id;
          const short = txt.length > 32 ? txt.slice(0, 29) + "…" : txt;
          if (baseTexts.has(short)) baselineLabeled++;
        }

        const req: CodeGraphPaintRequest = {
          model,
          widthCss,
          heightCss,
          panX,
          panY,
          scale,
          selectedId: hubId,
          hoveredId: null,
          theme: DEFAULT_CODE_GRAPH_THEME,
          showLabels: true,
        };

        // Measure pure labeler + leader-line placement time directly.
        const t0 = performance.now();
        placeCodeGraphLabels(req, new SpatialLabelGrid(LABEL_GRID_CELL_PX), hubIdx, -1, hubNeighbors, hubId);
        labelerElapsedMs += performance.now() - t0;

        // Also run full paintCodeGraph to verify end-to-end coverage and zero overlaps.
        stub.reset();
        paintCodeGraph(stub.ctx, req);

        totalOverlaps += countOverlaps(stub.boxes);
        for (const cid of visibleCallers) {
          const n = nodeById.get(cid)!;
          const txt = n.label || n.name || n.id;
          const short = txt.length > 32 ? txt.slice(0, 29) + "…" : txt;
          if (stub.texts.has(short)) haloLabeled++;
        }
      }

      const baselinePct = (baselineLabeled / Math.max(1, totalVisibleCallers)) * 100;
      const haloPct = (haloLabeled / Math.max(1, totalVisibleCallers)) * 100;
      const avgMs = labelerElapsedMs / hubIds.length;
      summary.push({ dataset: spec.name, baselinePct, haloPct, overlaps: totalOverlaps, avgMs });

      expect(totalOverlaps).toBe(0);
      expect(haloPct).toBeGreaterThan(baselinePct);
      if (spec.name === "DevCouncil 5k symbols") {
        expect(haloPct).toBeGreaterThan(40);
      }
      expect(avgMs).toBeLessThan(wallClockBudget(1.5));
    }

    // Verify globe mode frame budget and zero overlaps on 5,000 shown nodes.
    const { model: globeModel, hubIds: globeHubs } = buildBenchmarkModel(BENCHMARK_DATASETS[2]);
    const sphere = layoutOnSphere(globeModel);
    const hubIndex = globeModel.nodes.findIndex((n) => n.id === globeHubs[0]);
    const rot = rotationToFace(sphere[hubIndex]);
    const projection = projectOrthographic(sphere, {
      yaw: rot.yaw,
      pitch: rot.pitch,
      cx: widthCss / 2,
      cy: heightCss / 2,
      radius: 300,
      zoom: 1.5,
    });
    const globe: CodeGraphGlobeFrame = {
      projection,
      cx: widthCss / 2,
      cy: heightCss / 2,
      radius: 300 * 1.5,
    };

    const globeNeighbors = new Set<string>([globeHubs[0]]);
    for (const link of globeModel.links) {
      if (link.source === globeHubs[0]) globeNeighbors.add(link.target);
      if (link.target === globeHubs[0]) globeNeighbors.add(link.source);
    }
    const globeReq: CodeGraphPaintRequest = {
      model: globeModel,
      widthCss,
      heightCss,
      panX: 0,
      panY: 0,
      scale: 1,
      selectedId: globeHubs[0],
      hoveredId: null,
      theme: DEFAULT_CODE_GRAPH_THEME,
      showLabels: true,
      globe,
    };

    for (let w = 0; w < 2; w++) {
      placeCodeGraphLabels(globeReq, new SpatialLabelGrid(LABEL_GRID_CELL_PX), hubIndex, -1, globeNeighbors, globeHubs[0]);
    }
    const g0 = performance.now();
    placeCodeGraphLabels(globeReq, new SpatialLabelGrid(LABEL_GRID_CELL_PX), hubIndex, -1, globeNeighbors, globeHubs[0]);
    const globeLabelerMs = performance.now() - g0;

    stub.reset();
    paintCodeGraph(stub.ctx, globeReq);

    expect(countOverlaps(stub.boxes)).toBe(0);
    expect(globeLabelerMs).toBeLessThan(wallClockBudget(1.5));
    // Sanity check that back-hemisphere nodes were excluded.
    for (let i = 0; i < globeModel.nodes.length; i++) {
      if (projection[i].depth <= GLOBE_LABEL_MIN_DEPTH) {
        const txt = globeModel.nodes[i].label || globeModel.nodes[i].name || globeModel.nodes[i].id;
        expect(stub.texts.has(txt)).toBe(false);
      }
    }

    expect(summary.length).toBe(5);
    expect(nodeCommunity(globeModel.nodes[0]).length).toBeGreaterThan(0);
  });
});
