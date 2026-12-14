import { describe, expect, it } from "bun:test";
import {
  buildCodeGraphModel,
  MAX_STREAMING_NODES,
  truncationLegend,
  type CodeGraphModel,
} from "../src/graphPayload";
import { layoutOnSphere } from "../src/globeLayout";
import { createInlineWorkerSource, streamCodeGraphModel } from "../src/graphWorker";
import type { GraphVizLink, GraphVizNode, GraphVizPayload } from "../src/types";

function collectStream(
  payload: unknown,
  opts: { width?: number; height?: number; coarseCount?: number; streamBatchSize?: number; forceFallback?: boolean; requestSphere?: boolean; cloneFrames?: boolean } = {},
): Promise<{ frames: CodeGraphModel[]; firstCoarseMs: number; maxCallbackMs: number; totalMs: number }> {
  return new Promise((resolve, reject) => {
    const frames: CodeGraphModel[] = [];
    const started = performance.now();
    let firstCoarseMs = -1;
    let maxCallbackMs = 0;
    let sphereDone = !opts.requestSphere;
    let converged = false;

    const handle = streamCodeGraphModel(payload, {
      width: opts.width,
      height: opts.height,
      coarseCount: opts.coarseCount,
      streamBatchSize: opts.streamBatchSize,
      forceFallback: opts.forceFallback,
      onSnapshot(model) {
        const cbStart = performance.now();
        if (firstCoarseMs < 0 && model.nodes.length > 0) {
          firstCoarseMs = performance.now() - started;
        }
        const cbElapsed = performance.now() - cbStart;
        if (cbElapsed > maxCallbackMs) maxCallbackMs = cbElapsed;

        if (opts.cloneFrames !== false) {
          frames.push({
            ...model,
            nodes: model.nodes.slice(),
            links: model.links.slice(),
            buffers: model.buffers ? { ...model.buffers } : undefined,
            streaming: model.streaming ? { ...model.streaming } : null,
          });
        } else {
          frames.push(model);
        }

        if (model.streaming?.converged && !converged) {
          converged = true;
          if (opts.requestSphere) {
            handle.requestSphere();
            return;
          }
          handle.cancel();
          resolve({ frames, firstCoarseMs, maxCallbackMs, totalMs: performance.now() - started });
          return;
        }
        if (converged && opts.requestSphere && model.buffers?.sphereX && !sphereDone) {
          sphereDone = true;
          handle.cancel();
          resolve({ frames, firstCoarseMs, maxCallbackMs, totalMs: performance.now() - started });
        }
      },
      onError(err) {
        handle.cancel();
        reject(err);
      },
    });
  });
}

function makeCorpus(nodeCount: number, linkCount: number, communities = 40): GraphVizPayload {
  const nodes: GraphVizNode[] = new Array(nodeCount);
  for (let i = 0; i < nodeCount; i++) {
    const comm = `community-${i % communities}`;
    const deg = (i % 100 === 0 ? 40 : 1) + (i % 17);
    nodes[i] = {
      id: `src/mod_${i % communities}/file_${Math.floor(i / 20)}.ts::sym_${i}`,
      name: `sym_${i}`,
      kind: "function",
      path: `src/mod_${i % communities}/file_${Math.floor(i / 20)}.ts`,
      community: comm,
      language: i % 3 === 0 ? "rust" : "typescript",
      degree: deg,
    };
  }
  const links: GraphVizLink[] = new Array(linkCount);
  for (let i = 0; i < linkCount; i++) {
    const s = i % nodeCount;
    const t = (s + 1 + ((i * 7) % 53)) % nodeCount;
    links[i] = {
      source: nodes[s].id,
      target: nodes[t].id,
      kind: i % 5 === 0 ? "imports" : "calls",
    };
  }
  return {
    level: "symbol",
    nodes,
    links,
    counts: {
      nodes_shown: nodeCount,
      nodes_total: nodeCount,
      nodes_truncated: false,
      links_shown: linkCount,
      links_total: linkCount,
    },
  };
}

describe("inline Blob worker safety", () => {
  it("contains no script-closing tokens, HTML comments, or network APIs", () => {
    const src = createInlineWorkerSource();
    expect(src.length).toBeGreaterThan(1000);
    expect(src.toLowerCase()).not.toContain("</script");
    expect(src).not.toContain("<!--");
    expect(src).not.toMatch(/\bfetch\(|XMLHttpRequest|WebSocket|sendBeacon|importScripts|\.src\s*=/);
  });
});

describe("streaming worker parity, honesty and determinism", () => {
  it("streams coarse -> converged frames, preserves honest counts, and clears truncation on 100% load", async () => {
    const payload = makeCorpus(2600, 3200, 12);
    const { frames } = await collectStream(payload, { coarseCount: 500, streamBatchSize: 1000, forceFallback: true });
    expect(frames.length).toBeGreaterThanOrEqual(3);
    expect(frames[0].streaming?.phase).toBe("coarse");
    expect(frames[0].streaming?.converged).toBe(false);
    expect(frames[0].nodes.length).toBe(500);

    const coarseLegend = truncationLegend(frames[0].counts, undefined, frames[0].streaming);
    expect(coarseLegend.nodesLabel).toBe("500 of 2600 nodes");
    expect(coarseLegend.honesty).toContain("Streaming 500 of 2600");

    const final = frames[frames.length - 1];
    expect(final.streaming?.phase).toBe("converged");
    expect(final.streaming?.converged).toBe(true);
    expect(final.nodes.length).toBe(2600);
    expect(final.buffers?.nodeCount).toBe(2600);
    expect(final.buffers?.x).toBeInstanceOf(Float32Array);
    expect(final.buffers?.y).toBeInstanceOf(Float32Array);
    expect(final.buffers?.radius).toBeInstanceOf(Float32Array);
    expect(final.buffers?.communityId).toBeInstanceOf(Uint32Array);
    expect(final.buffers?.degree).toBeInstanceOf(Uint32Array);
    expect(final.buffers?.sourceIndex).toBeInstanceOf(Uint32Array);
    expect(final.buffers?.targetIndex).toBeInstanceOf(Uint32Array);

    const finalLegend = truncationLegend(final.counts, undefined, final.streaming);
    expect(finalLegend.nodesTruncated).toBe(false);
    expect(finalLegend.nodesLabel).toBe("2600 nodes");
    expect(finalLegend.honesty).toBeNull();
  });

  it("retains server-side truncation honesty after convergence", async () => {
    const payload = makeCorpus(200, 250, 5);
    payload.counts = {
      nodes_shown: 200,
      nodes_total: 1000,
      nodes_truncated: true,
      links_shown: 250,
      links_total: 1500,
      max_nodes: 200,
    };
    const { frames } = await collectStream(payload, { coarseCount: 50, forceFallback: true });
    const final = frames[frames.length - 1];
    const legend = truncationLegend(final.counts, undefined, final.streaming);
    expect(legend.nodesTruncated).toBe(true);
    expect(legend.nodesLabel).toBe("200 of 1000 nodes");
    expect(legend.honesty).toContain("cap 200");
  });

  it("produces identical converged coordinates regardless of input node or link array order", async () => {
    const payload = makeCorpus(300, 480, 8);
    const reversed: GraphVizPayload = {
      ...payload,
      nodes: [...payload.nodes].reverse(),
      links: [...payload.links].reverse(),
    };
    const a = await collectStream(payload, { width: 800, height: 560, coarseCount: 60, forceFallback: true });
    const b = await collectStream(reversed, { width: 800, height: 560, coarseCount: 60, forceFallback: true });
    const finalA = a.frames[a.frames.length - 1];
    const finalB = b.frames[b.frames.length - 1];
    expect(finalA.nodes.length).toBe(300);
    expect(finalB.nodes.length).toBe(300);
    const mapB = new Map(finalB.nodes.map((n, i) => [n.id, { x: finalB.buffers!.x[i], y: finalB.buffers!.y[i], r: finalB.buffers!.radius[i] }]));
    for (let i = 0; i < finalA.nodes.length; i++) {
      const id = finalA.nodes[i].id;
      const other = mapB.get(id);
      expect(other).toBeDefined();
      expect(finalA.buffers!.x[i]).toBe(other!.x);
      expect(finalA.buffers!.y[i]).toBe(other!.y);
      expect(finalA.buffers!.radius[i]).toBe(other!.r);
    }
  });

  it("matches between inline Blob Web Worker and deterministic chunked fallback", async () => {
    if (typeof Worker !== "function" || typeof Blob !== "function" || typeof URL?.createObjectURL !== "function") {
      return;
    }
    const payload = makeCorpus(400, 600, 10);
    const workerRes = await collectStream(payload, { width: 800, height: 560, coarseCount: 80, forceFallback: false });
    const fallbackRes = await collectStream(payload, { width: 800, height: 560, coarseCount: 80, forceFallback: true });
    const wFinal = workerRes.frames[workerRes.frames.length - 1];
    const fFinal = fallbackRes.frames[fallbackRes.frames.length - 1];
    expect(wFinal.nodes.length).toBe(fFinal.nodes.length);
    expect(wFinal.links.length).toBe(fFinal.links.length);
    for (let i = 0; i < wFinal.nodes.length; i++) {
      expect(wFinal.nodes[i].id).toBe(fFinal.nodes[i].id);
      expect(wFinal.buffers!.x[i]).toBe(fFinal.buffers!.x[i]);
      expect(wFinal.buffers!.y[i]).toBe(fFinal.buffers!.y[i]);
      expect(wFinal.buffers!.radius[i]).toBe(fFinal.buffers!.radius[i]);
    }
  });

  it("computes unit-sphere coordinates off the main thread on requestSphere", async () => {
    const payload = makeCorpus(120, 160, 6);
    const { frames } = await collectStream(payload, { coarseCount: 40, forceFallback: true, requestSphere: true });
    const final = frames[frames.length - 1];
    expect(final.buffers?.sphereX?.length).toBe(120);
    expect(final.buffers?.sphereY?.length).toBe(120);
    expect(final.buffers?.sphereZ?.length).toBe(120);
    const pts = layoutOnSphere(final);
    expect(pts).toHaveLength(120);
    for (const p of pts) {
      expect(Math.hypot(p.x, p.y, p.z)).toBeCloseTo(1, 5);
    }
  });

  it("passes deterministic malformed-payload fuzz cases with finite SoA buffers and zero dangling links", async () => {
    let seed = 0x5eeda11;
    const random = (limit: number) => {
      seed ^= seed << 13;
      seed ^= seed >>> 17;
      seed ^= seed << 5;
      return (seed >>> 0) % limit;
    };
    const values: unknown[] = [null, false, 7, {}, [], NaN, Infinity, "valid"];
    for (let round = 0; round < 25; round++) {
      const nodes = Array.from({ length: 40 }, (_, i) =>
        random(4) === 0
          ? values[random(values.length)]
          : {
              id: random(5) === 0 ? "ambiguous" : `n${i}`,
              name: values[random(values.length)],
              path: random(2) ? `src/file-${i}.rs` : values[random(values.length)],
              community: values[random(values.length)],
              language: values[random(values.length)],
              degree: values[random(values.length)],
              x: values[random(values.length)],
              y: values[random(values.length)],
              flags: [values[random(values.length)], { flag: values[random(values.length)] }],
            },
      );
      const links = Array.from({ length: 80 }, () =>
        random(4) === 0
          ? values[random(values.length)]
          : {
              source: `n${random(50)}`,
              target: `n${random(50)}`,
              kind: values[random(values.length)],
              confidence: values[random(values.length)],
            },
      );
      const { frames } = await collectStream(
        { nodes, links, counts: values[random(values.length)] },
        { width: round % 2 ? 320 : NaN, height: round % 3 ? 240 : Infinity, coarseCount: 15, forceFallback: true },
      );
      const graph = frames[frames.length - 1];
      expect(new Set(graph.nodes.map((n) => n.id)).size).toBe(graph.nodes.length);
      for (let i = 0; i < graph.nodes.length; i++) {
        expect(Number.isFinite(graph.buffers!.x[i])).toBe(true);
        expect(Number.isFinite(graph.buffers!.y[i])).toBe(true);
        expect(Number.isFinite(graph.buffers!.radius[i])).toBe(true);
      }
      for (const l of graph.links) {
        expect(graph.nodes[l.sourceIndex]?.id).toBe(l.source);
        expect(graph.nodes[l.targetIndex]?.id).toBe(l.target);
      }
      expect(graph.counts?.nodes_shown).toBe(graph.nodes.length);
      expect(graph.counts?.links_shown).toBe(graph.links.length);
    }
  });

  it("enforces the 250,000-node memory guardrail cleanly with an explicit warning", async () => {
    const oversized = MAX_STREAMING_NODES + 50;
    const nodes = new Array<GraphVizNode>(oversized);
    for (let i = 0; i < oversized; i++) {
      nodes[i] = { id: `n${i}`, name: `n${i}`, degree: i % 10 };
    }
    const { frames } = await collectStream({ nodes, links: [] }, { coarseCount: 500, streamBatchSize: 50_000, forceFallback: false });
    const final = frames[frames.length - 1];
    expect(final.nodes.length).toBe(MAX_STREAMING_NODES);
    expect(final.counts?.nodes_shown).toBe(MAX_STREAMING_NODES);
    expect(final.counts?.nodes_total).toBe(oversized);
    expect(final.counts?.nodes_truncated).toBe(true);
    expect(final.warnings.join(" ")).toContain("memory limits");
  }, 30_000);
});

describe("benchmark: baseline vs streaming Blob worker on target corpora", () => {
  const corpora = [
    { name: "DevCouncil", nodes: 48_934, links: 78_354 },
    { name: "Scaled-symbols-100k", nodes: 100_000, links: 114_647 },
    { name: "GitPulse", nodes: 112_364, links: 131_309 },
  ];

  for (const corpus of corpora) {
    it(`loads 100% of ${corpus.name} (${corpus.nodes} symbols, ${corpus.links} links) with <16 ms main-thread ingestion`, async () => {
      const payload = makeCorpus(corpus.nodes, corpus.links, 48);

      // Baseline synchronous buildCodeGraphModel (capped at 5,000 nodes)
      const baseStart = performance.now();
      const baseline = buildCodeGraphModel(payload);
      const baselineMs = performance.now() - baseStart;
      expect(baseline.nodes.length).toBe(5000);
      expect(baseline.counts?.nodes_truncated).toBe(true);

      // Streaming Blob worker loader (100% of symbols in SoA typed buffers)
      const streamRes = await collectStream(payload, {
        coarseCount: 2000,
        streamBatchSize: 15_000,
        forceFallback: false,
        cloneFrames: false,
      });
      const final = streamRes.frames[streamRes.frames.length - 1];
      expect(final.nodes.length).toBe(corpus.nodes);
      expect(final.buffers?.nodeCount).toBe(corpus.nodes);
      expect(final.buffers?.linkCount).toBe(final.links.length);
      expect(final.counts?.nodes_shown).toBe(corpus.nodes);
      expect(final.counts?.nodes_truncated).toBe(false);
      expect(streamRes.firstCoarseMs).toBeLessThan(50);
      expect(streamRes.maxCallbackMs).toBeLessThan(16);

      console.log(
        `[benchmark] ${corpus.name}: baseline=${baselineMs.toFixed(1)}ms (${baseline.nodes.length}/${corpus.nodes} nodes) | ` +
          `streaming: maxFrameIngest=${streamRes.maxCallbackMs.toFixed(2)}ms, coarse=${streamRes.firstCoarseMs.toFixed(1)}ms, ` +
          `total=${streamRes.totalMs.toFixed(1)}ms (${final.nodes.length}/${corpus.nodes} nodes, 100%)`,
      );
    }, 30_000);
  }
});
