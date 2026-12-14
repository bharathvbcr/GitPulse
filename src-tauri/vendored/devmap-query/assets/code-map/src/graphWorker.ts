/**
 * Streaming incremental code-graph layout in an inline Blob Web Worker, with
 * a deterministic chunked fallback when Worker/Blob is unavailable.
 *
 * Pure, framework-free and zero-dependency: bundled inline into the standalone
 * `file://` HTML page and type-checked by GitPulse's `tsc`. Never uses
 * external URLs or network APIs.
 */

import {
  CODE_GRAPH_LAYOUT_HEIGHT,
  CODE_GRAPH_LAYOUT_WIDTH,
  MAX_STREAMING_LINKS,
  MAX_STREAMING_NODES,
  normalizeCounts,
  type CodeGraphModel,
  type GraphCommunity,
  type LaidOutNode,
} from "./graphPayload";
import { asRecord } from "./record";
import type {
  CodeGraphBuffers,
  CodeGraphStreamPhase,
  CodeGraphStreamProgress,
  GraphVizCounts,
  GraphVizLink,
  GraphVizNode,
} from "./types";

export interface CodeGraphStreamOptions {
  width?: number;
  height?: number;
  /** Number of degree-ranked anchor nodes emitted in the first coarse frame. */
  coarseCount?: number;
  /** Number of remaining nodes streamed per batch after the coarse frame. */
  streamBatchSize?: number;
  /** Max milliseconds per main-thread slice when chunking input or running fallback. */
  chunkBudgetMs?: number;
  /** Force the deterministic chunked main-thread fallback (used for testing). */
  forceFallback?: boolean;
  /** Called for each progressive snapshot (coarse -> streaming -> refining -> converged). */
  onSnapshot: (model: CodeGraphModel) => void;
  /** Optional error callback. */
  onError?: (error: Error) => void;
}

export interface CodeGraphStreamHandle {
  cancel(): void;
  /** Compute unit-sphere coordinates off the main thread and emit updated sphere buffers. */
  requestSphere(): void;
}

interface WorkerInitMessage {
  type: "init";
  width: number;
  height: number;
  level: string | null;
  generationId: string | null;
  counts: GraphVizCounts | null;
  communities: Record<string, unknown> | null;
  coverageValid: boolean;
  hasCoverage: boolean;
  projectionOmitted: number;
  totalNodeRows: number;
  totalLinkRows: number;
  invalidPayload: boolean;
  coarseCount: number;
  streamBatchSize: number;
  maxNodes: number;
  maxLinks: number;
}

interface WorkerFrameMessage {
  type: "frame";
  phase: CodeGraphStreamPhase;
  converged: boolean;
  /** When true, clears accumulated preview nodes/links before appending this batch. */
  resetAccumulator?: boolean;
  nodesLoaded: number;
  nodesTotal: number;
  linksLoaded: number;
  linksTotal: number;
  pass: number;
  totalPasses: number;
  nodeBatch?: LaidOutNode[];
  linkBatch?: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }>;
  communities?: GraphCommunity[];
  counts: GraphVizCounts | null;
  level: string | null;
  generationId: string | null;
  warnings: string[];
  x?: Float32Array;
  y?: Float32Array;
  radius?: Float32Array;
  communityId?: Uint32Array;
  degree?: Uint32Array;
  sourceIndex?: Uint32Array;
  targetIndex?: Uint32Array;
}

interface WorkerSphereMessage {
  type: "sphere";
  sphereX: Float32Array;
  sphereY: Float32Array;
  sphereZ: Float32Array;
}

interface WorkerReadyMessage {
  type: "ready";
}

interface WorkerErrorMessage {
  type: "error";
  message: string;
}

type WorkerOutMessage =
  | WorkerReadyMessage
  | WorkerFrameMessage
  | WorkerSphereMessage
  | WorkerErrorMessage;

/**
 * Self-contained worker entry point.
 *
 * IMPORTANT: Must contain ZERO references to outer module scope (imports,
 * helper functions, or constants) so `codeGraphWorkerEntry.toString()` works
 * identically after `bun build --target=browser --format=iife --minify`.
 */
function codeGraphWorkerEntry(): void {
  const scope = self as unknown as {
    onmessage: ((ev: MessageEvent) => void) | null;
    postMessage: (msg: unknown, transfer?: Transferable[]) => void;
  };

  const DOC_EXTENT = 1000;
  const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));
  const REFINE_PASSES = 8;
  const REFINE_VISIT_BUDGET = 2_000_000;
  const CAP_FILL = 0.8;
  const MAX_RELAX_PASSES = 24;
  const RELAX_PAIR_BUDGET = 6_000_000;

  function isRec(v: unknown): v is Record<string, unknown> {
    return typeof v === "object" && v !== null && !Array.isArray(v);
  }
  function asFinite(n: unknown, fallback = 0): number {
    return typeof n === "number" && Number.isFinite(n) ? n : fallback;
  }
  function asCount(v: unknown): number {
    return Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.floor(asFinite(v))));
  }
  function textVal(v: unknown): string | undefined {
    return typeof v === "string" && v.length <= 16_384 ? v : undefined;
  }
  function cmpStr(a: string, b: string): number {
    return a < b ? -1 : a > b ? 1 : 0;
  }
  function nodeComm(n: { community?: string; area?: string }): string {
    return (n.community || n.area || "").trim() || "_";
  }
  function looksLikePath(prefix: string): boolean {
    return /[\\/]|\.[a-z0-9]+$/i.test(prefix);
  }
  function nodeFilePath(id: string): string | null {
    const sep = id.indexOf("::");
    if (sep <= 0) return null;
    const prefix = id.slice(0, sep);
    return looksLikePath(prefix) ? prefix : null;
  }
  function splitSegs(p: string): string[] {
    return p.replace(/\\/g, "/").split("/").filter((part) => part.length > 0 && part !== ".");
  }
  function isTestPath(p: string): boolean {
    const parts = p.replace(/\\/g, "/").split("/");
    const stem = (parts.pop() || "").replace(/\.[^.]+$/, "");
    return (
      parts.some((part) => /^(?:__)?(?:tests?|specs?)(?:__)?$/i.test(part)) ||
      /(?:^test[_.-]|[._-](?:tests?|specs?)$|(?:Tests?|Specs?)$)/.test(stem)
    );
  }
  function suffixOf(parts: readonly string[], depth: number): string {
    const w = Math.min(Math.max(depth, 1), parts.length);
    return parts.slice(parts.length - w).join("/");
  }
  function disambiguate(
    items: readonly string[],
    segmentsOf: (item: string) => readonly string[],
    nameOf: (item: string) => string,
  ): Map<string, string> {
    const labels = new Map<string, string>();
    const groups = new Map<string, string[]>();
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      const name = nameOf(item);
      let bucket = groups.get(name);
      if (!bucket) {
        bucket = [];
        groups.set(name, bucket);
      }
      bucket.push(item);
    }
    for (const [name, group] of groups) {
      if (group.length === 1) {
        labels.set(group[0], name);
        continue;
      }
      const claimed = new Set<string>();
      let pending = group.slice();
      for (let depth = 2; pending.length > 0; depth++) {
        const byLabel = new Map<string, string[]>();
        for (let i = 0; i < pending.length; i++) {
          const item = pending[i];
          const label = suffixOf(segmentsOf(item), depth);
          let bucket = byLabel.get(label);
          if (!bucket) {
            bucket = [];
            byLabel.set(label, bucket);
          }
          bucket.push(item);
        }
        const nextPending: string[] = [];
        for (const [label, members] of byLabel) {
          if (members.length === 1 && !claimed.has(label)) {
            labels.set(members[0], label);
            claimed.add(label);
          } else {
            for (let j = 0; j < members.length; j++) nextPending.push(members[j]);
          }
        }
        pending = nextPending;
        if (pending.length > 0 && pending.every((item) => segmentsOf(item).length <= depth)) {
          break;
        }
      }
    }
    return labels;
  }

  function assignLabels(nodes: LaidOutNode[]): void {
    const byKind = new Map<string, LaidOutNode[]>();
    for (let i = 0; i < nodes.length; i++) {
      const n = nodes[i];
      const k = n.kind ?? "";
      let bucket = byKind.get(k);
      if (!bucket) {
        bucket = [];
        byKind.set(k, bucket);
      }
      bucket.push(n);
    }
    for (const group of byKind.values()) {
      const byId = new Map<string, LaidOutNode>();
      const segs = new Map<string, string[]>();
      const ids: string[] = new Array(group.length);
      for (let i = 0; i < group.length; i++) {
        const n = group[i];
        ids[i] = n.id;
        byId.set(n.id, n);
        const rawPath = n.path?.trim() || n.area?.trim() || nodeFilePath(n.id) || n.id;
        const s = splitSegs(rawPath);
        const nm = n.name || n.id;
        if (s.length === 0 || s[s.length - 1] !== nm) s.push(nm);
        segs.set(n.id, s);
      }
      const labels = disambiguate(
        ids,
        (id) => segs.get(id) ?? [],
        (id) => byId.get(id)?.name || id,
      );
      for (let i = 0; i < group.length; i++) {
        const n = group[i];
        n.label = labels.get(n.id) ?? (n.name || n.id);
      }
    }
  }

  function commCaption(name: string, members: LaidOutNode[]): { label: string; directory: string } {
    if (name !== "_" && !/^community[-_]\d+$/.test(name)) return { label: name, directory: "" };
    const pathSet = new Set<string>();
    for (let i = 0; i < members.length; i++) {
      const p = (members[i].path || "").replace(/\\/g, "/");
      if (p) pathSet.add(p);
    }
    const paths = [...pathSet];
    const sourcePaths = paths.filter((p) => !isTestPath(p));
    const chosen = sourcePaths.length ? sourcePaths : paths;
    const dirs = new Map<string, number>();
    const whole = new Map<string, string>();
    for (let i = 0; i < chosen.length; i++) {
      const parts = chosen[i].split("/");
      parts.pop();
      const dir = parts.slice(-2).join("/");
      if (dir) {
        dirs.set(dir, (dirs.get(dir) ?? 0) + 1);
        if (!whole.has(dir)) whole.set(dir, parts.join("/"));
      }
    }
    let top = "";
    let topCount = -1;
    for (const [d, c] of dirs) {
      if (c > topCount || (c === topCount && d.localeCompare(top) < 0)) {
        top = d;
        topCount = c;
      }
    }
    if (top) return { label: top, directory: whole.get(top) ?? top };
    return { label: name === "_" ? "Ungrouped" : name.replace(/^community[-_]/, "Group "), directory: "" };
  }

  function disambiguateComms(
    communities: GraphCommunity[],
    directories: ReadonlyMap<string, string>,
    hubs: ReadonlyMap<string, string>,
  ): void {
    const counts = new Map<string, number>();
    for (let i = 0; i < communities.length; i++) {
      const g = communities[i];
      counts.set(g.label, (counts.get(g.label) ?? 0) + 1);
    }
    const colliding = communities.filter((g) => (counts.get(g.label) ?? 0) > 1 && g.label !== g.name);
    if (!colliding.length) return;
    const byName = new Map(colliding.map((g) => [g.name, g]));
    const widened = disambiguate(
      colliding.map((g) => g.name),
      (name) => splitSegs(directories.get(name) ?? ""),
      (name) => byName.get(name)?.label ?? name,
    );
    for (let i = 0; i < colliding.length; i++) {
      const g = colliding[i];
      const lbl = widened.get(g.name);
      if (lbl && directories.get(g.name)) g.label = lbl;
      else if (hubs.get(g.name)) g.label += ` · ${hubs.get(g.name)}`;
    }
  }

  // Worker session state
  let initCfg: WorkerInitMessage | null = null;
  let nodeIds = new Map<string, GraphVizNode | null>();
  let invalidNodes = 0;
  let scannedNodes = 0;
  let rawLinksBuffer: unknown[][] = [];
  let finalizedNodes: LaidOutNode[] = [];
  let finalizedCommunityNames: string[] = [];

  function resetState(): void {
    initCfg = null;
    nodeIds = new Map();
    invalidNodes = 0;
    scannedNodes = 0;
    rawLinksBuffer = [];
    finalizedNodes = [];
    finalizedCommunityNames = [];
  }

  function ingestNodeRows(rows: unknown[], maxScan: number): void {
    for (let i = 0; i < rows.length; i++) {
      if (scannedNodes >= maxScan) break;
      scannedNodes++;
      const row = isRec(rows[i]) ? (rows[i] as Record<string, unknown>) : null;
      const id = textVal(row?.id);
      if (!row || !id) {
        invalidNodes++;
        continue;
      }
      if (nodeIds.has(id)) {
        invalidNodes += nodeIds.get(id) === null ? 1 : 2;
        nodeIds.set(id, null);
        continue;
      }
      const flags = Array.isArray(row.flags)
        ? row.flags.slice(0, 50).flatMap((raw: unknown) => {
            const flag = isRec(raw) ? (raw as Record<string, unknown>) : null;
            const name = textVal(flag?.flag);
            return name ? [{ flag: name, confidence: textVal(flag?.confidence) }] : [];
          })
        : [];
      nodeIds.set(id, {
        id,
        name: textVal(row.name) || id,
        path: textVal(row.path),
        kind: textVal(row.kind),
        community: textVal(row.community),
        area: textVal(row.area),
        language: textVal(row.language),
        lang: textVal(row.lang),
        degree: Math.max(0, asFinite(row.degree, asFinite(row.val, 1))),
        val: asFinite(row.val),
        file_count: asCount(row.file_count),
        summary: textVal(row.summary),
        line: asCount(row.line),
        entry: row.entry === true,
        boundary_hub: row.boundary_hub === true,
        boundary_count: asCount(row.boundary_count),
        flags,
        documentation: row.documentation === true,
        x: typeof row.x === "number" && Number.isFinite(row.x) && Math.abs(row.x) <= 1e7 ? row.x : undefined,
        y: typeof row.y === "number" && Number.isFinite(row.y) && Math.abs(row.y) <= 1e7 ? row.y : undefined,
      });
    }
  }

  function buildCommunities(
    nodes: LaidOutNode[],
    xs: Float64Array,
    ys: Float64Array,
    radii: Float64Array,
    suppliedCoords: Uint8Array,
    communityCounts: Record<string, unknown> | null,
    shownLimit: number,
  ): { communities: GraphCommunity[]; communityIndex: Map<string, number> } {
    const grouped = new Map<string, number[]>();
    for (let i = 0; i < nodes.length; i++) {
      const name = nodeComm(nodes[i]);
      let list = grouped.get(name);
      if (!list) {
        list = [];
        grouped.set(name, list);
      }
      list.push(i);
    }
    const directories = new Map<string, string>();
    const hubs = new Map<string, string>();
    const communities: GraphCommunity[] = [];
    for (const [name, indices] of grouped) {
      let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
      let hasCoords = false;
      let shownInGroup = 0;
      const members: LaidOutNode[] = new Array(indices.length);
      let hubIdx = indices[0];
      for (let k = 0; k < indices.length; k++) {
        const idx = indices[k];
        const n = nodes[idx];
        members[k] = n;
        if (idx < shownLimit) shownInGroup++;
        if (suppliedCoords[idx]) hasCoords = true;
        const nx = xs[idx], ny = ys[idx], nr = radii[idx];
        if (nx - nr < minX) minX = nx - nr;
        if (nx + nr > maxX) maxX = nx + nr;
        if (ny - nr < minY) minY = ny - nr;
        if (ny + nr > maxY) maxY = ny + nr;
        const dBest = nodes[hubIdx].degree ?? 0;
        const dCur = n.degree ?? 0;
        if (dCur > dBest || (dCur === dBest && n.id < nodes[hubIdx].id)) hubIdx = idx;
      }
      const cx = (minX + maxX) / 2;
      const cy = (minY + maxY) / 2;
      let maxR = 0;
      for (let k = 0; k < indices.length; k++) {
        const idx = indices[k];
        const dist = Math.hypot(xs[idx] - cx, ys[idx] - cy) + radii[idx];
        if (dist > maxR) maxR = dist;
      }
      const caption = commCaption(name, members);
      directories.set(name, caption.directory);
      hubs.set(name, nodes[hubIdx].label || nodes[hubIdx].name || nodes[hubIdx].id);
      communities.push({
        name,
        label: caption.label,
        shown: shownInGroup,
        count: Math.max(indices.length, asCount(communityCounts?.[name])),
        colorIndex: nodes[indices[0]].colorIndex,
        bounds: hasCoords ? null : { x: cx, y: cy, radius: maxR },
      });
    }
    communities.sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
    disambiguateComms(communities, directories, hubs);
    const communityIndex = new Map<string, number>();
    for (let i = 0; i < communities.length; i++) communityIndex.set(communities[i].name, i);
    return { communities, communityIndex };
  }

  function runPipeline(): void {
    const cfg = initCfg;
    if (!cfg) return;
    const width = Math.max(160, asFinite(cfg.width, 800));
    const height = Math.max(160, asFinite(cfg.height, 560));
    const scaleDocExtent = cfg.level === "doc";
    const warnings: string[] = [];
    if (cfg.hasCoverage && !cfg.coverageValid) {
      warnings.push("Invalid subsystem coverage metadata; indexed-file coverage is unavailable.");
    }
    if (cfg.invalidPayload) {
      warnings.push("Invalid graph payload: nodes and links must be arrays.");
    }

    // Collect valid nodes and enforce deterministic canonical ordering: degree desc, id asc.
    const validRaw: GraphVizNode[] = [];
    for (const v of nodeIds.values()) {
      if (v !== null) validRaw.push(v);
    }
    validRaw.sort((a, b) => (b.degree ?? 0) - (a.degree ?? 0) || cmpStr(a.id, b.id));

    let cappedByMemory = false;
    if (validRaw.length > cfg.maxNodes) {
      validRaw.length = cfg.maxNodes;
      cappedByMemory = true;
    }
    if (invalidNodes) warnings.push(`${invalidNodes} invalid or ambiguous node rows omitted.`);
    if (scannedNodes < cfg.totalNodeRows || cappedByMemory) {
      warnings.push(
        `Capped graph at ${validRaw.length} of ${cfg.totalNodeRows} node rows to stay within memory limits.`,
      );
    }
    if (cfg.projectionOmitted) {
      warnings.push(`${cfg.projectionOmitted} invalid or unresolved graph records omitted by the index projection.`);
    }

    const N = validRaw.length;
    const indexById = new Map<string, number>();
    for (let i = 0; i < N; i++) indexById.set(validRaw[i].id, i);

    // Validate and deduplicate links using numeric index keys (zero JSON.stringify).
    const links: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
    const kindIds = new Map<string, number>();
    const seenByKind = new Map<number, Set<number>>();
    const nodeStride = Math.max(1, N);
    let invalidLinks = 0;
    let duplicateLinks = 0;
    let scannedLinks = 0;
    let linksCapped = false;
    for (let b = 0; b < rawLinksBuffer.length; b++) {
      const chunk = rawLinksBuffer[b];
      for (let i = 0; i < chunk.length; i++) {
        if (scannedLinks >= cfg.maxLinks) {
          linksCapped = true;
          break;
        }
        scannedLinks++;
        const row = isRec(chunk[i]) ? (chunk[i] as Record<string, unknown>) : null;
        const source = textVal(row?.source);
        const target = textVal(row?.target);
        if (!row || !source || !target || !nodeIds.get(source) || !nodeIds.get(target)) {
          invalidLinks++;
          continue;
        }
        const si = indexById.get(source);
        const ti = indexById.get(target);
        if (si === undefined || ti === undefined) continue;
        const kind = textVal(row.kind);
        const kindKey = kind ?? "";
        let kindId = kindIds.get(kindKey);
        if (kindId === undefined) {
          kindId = kindIds.size;
          kindIds.set(kindKey, kindId);
        }
        let seen = seenByKind.get(kindId);
        if (!seen) {
          seen = new Set<number>();
          seenByKind.set(kindId, seen);
        }
        const edgeKey = si * nodeStride + ti;
        if (seen.has(edgeKey)) {
          duplicateLinks++;
          continue;
        }
        seen.add(edgeKey);
        const confidence =
          typeof row.confidence === "number" &&
          Number.isFinite(row.confidence) &&
          row.confidence >= 0 &&
          row.confidence <= 1
            ? row.confidence
            : null;
        links.push({
          source,
          target,
          sourceIndex: si,
          targetIndex: ti,
          kind,
          confidence,
          resolution: textVal(row.resolution),
          label: textVal(row.label),
          evidence_count: Math.max(1, asCount(row.evidence_count)),
        });
      }
      if (linksCapped) break;
    }
    rawLinksBuffer = [];
    if (invalidLinks) warnings.push(`${invalidLinks} invalid links or links with ambiguous endpoints omitted.`);
    if (duplicateLinks) warnings.push(`${duplicateLinks} duplicate links merged.`);
    if (scannedLinks < cfg.totalLinkRows) {
      warnings.push(`Examined ${scannedLinks} of ${cfg.totalLinkRows} link rows; input exceeds the processing limit.`);
    }

    // Sort links deterministically by (sourceIndex, targetIndex, kind).
    links.sort(
      (a, b) => a.sourceIndex - b.sourceIndex || a.targetIndex - b.targetIndex || cmpStr(a.kind ?? "", b.kind ?? ""),
    );

    const nodesTotal = Math.max(cfg.totalNodeRows, cfg.counts?.nodes_total ?? 0);
    const linksTotal = Math.max(cfg.totalLinkRows, cfg.counts?.links_total ?? 0);
    const serverTruncated = Boolean(cfg.counts?.nodes_truncated);

    // Handle empty graph immediately.
    if (N === 0) {
      const emptyCounts: GraphVizCounts | null = cfg.counts
        ? {
            nodes_shown: 0,
            nodes_total: nodesTotal,
            nodes_truncated: serverTruncated || 0 < nodesTotal,
            links_shown: 0,
            links_total: linksTotal,
            max_nodes: cfg.counts.max_nodes,
          }
        : cfg.totalNodeRows > 0 || !cfg.invalidPayload
          ? {
              nodes_shown: 0,
              nodes_total: nodesTotal,
              nodes_truncated: 0 < nodesTotal,
              links_shown: 0,
              links_total: linksTotal,
            }
          : null;
      const msg: WorkerFrameMessage = {
        type: "frame",
        phase: "converged",
        converged: true,
        nodesLoaded: 0,
        nodesTotal,
        linksLoaded: 0,
        linksTotal,
        pass: REFINE_PASSES,
        totalPasses: REFINE_PASSES,
        nodeBatch: [],
        linkBatch: [],
        communities: [],
        counts: emptyCounts,
        level: cfg.level,
        generationId: cfg.generationId,
        warnings,
        x: new Float32Array(0),
        y: new Float32Array(0),
        radius: new Float32Array(0),
        communityId: new Uint32Array(0),
        degree: new Uint32Array(0),
        sourceIndex: new Uint32Array(0),
        targetIndex: new Uint32Array(0),
      };
      scope.postMessage(msg, [
        msg.x!.buffer,
        msg.y!.buffer,
        msg.radius!.buffer,
        msg.communityId!.buffer,
        msg.degree!.buffer,
        msg.sourceIndex!.buffer,
        msg.targetIndex!.buffer,
      ]);
      return;
    }

    // Community color assignment (sorted unique names).
    const commNameSet = new Set<string>();
    for (let i = 0; i < N; i++) commNameSet.add(nodeComm(validRaw[i]));
    const commNames = [...commNameSet].sort();
    const colorMap = new Map<string, number>();
    for (let i = 0; i < commNames.length; i++) colorMap.set(commNames[i], i);

    const xs = new Float64Array(N);
    const ys = new Float64Array(N);
    const radii = new Float64Array(N);
    const suppliedCoords = new Uint8Array(N);
    const degreeArr = new Uint32Array(N);
    const nodes: LaidOutNode[] = new Array(N);
    const byCommunity = new Map<string, number[]>();

    for (let i = 0; i < N; i++) {
      const raw = validRaw[i];
      const deg = Math.max(1, asFinite(raw.degree, asFinite(raw.val, 1)));
      const r = Math.min(9, 4 + Math.sqrt(deg));
      const comm = nodeComm(raw);
      radii[i] = r;
      degreeArr[i] = Math.max(0, Math.floor(asFinite(raw.degree, asFinite(raw.val, 1))));
      const laid: LaidOutNode = {
        ...raw,
        label: raw.name || raw.id,
        x: 0,
        y: 0,
        radius: r,
        colorIndex: colorMap.get(comm) ?? 0,
      };
      nodes[i] = laid;
      if (typeof raw.x === "number" && Number.isFinite(raw.x) && typeof raw.y === "number" && Number.isFinite(raw.y)) {
        suppliedCoords[i] = 1;
        xs[i] = scaleDocExtent ? 24 + (raw.x * (width - 48)) / DOC_EXTENT : raw.x;
        ys[i] = scaleDocExtent ? 24 + (raw.y * (height - 48)) / DOC_EXTENT : raw.y;
        laid.x = xs[i];
        laid.y = ys[i];
      } else {
        let members = byCommunity.get(comm);
        if (!members) {
          members = [];
          byCommunity.set(comm, members);
        }
        members.push(i);
      }
    }

    // Shelf-pack communities and place members on golden-angle disks.
    const groups = [...byCommunity].map(([name, members]) => ({
      name,
      members,
      radius: 24 * Math.sqrt(members.length) + 34,
      x: 0,
      y: 0,
    }));
    groups.sort((a, b) => b.members.length - a.members.length || a.name.localeCompare(b.name));
    let totalArea = 0;
    for (let i = 0; i < groups.length; i++) totalArea += (groups[i].radius * 2) ** 2;
    const shelfWidth = Math.max(groups[0]?.radius * 2 || 0, Math.sqrt((totalArea * width) / height));
    let gx = 0, gy = 0, rowH = 0, usedW = 0;
    for (let i = 0; i < groups.length; i++) {
      const g = groups[i];
      const size = g.radius * 2;
      if (gx > 0 && gx + size > shelfWidth) {
        gy += rowH;
        gx = 0;
        rowH = 0;
      }
      g.x = gx + g.radius;
      g.y = gy + g.radius;
      gx += size;
      if (size > rowH) rowH = size;
      if (gx > usedW) usedW = gx;
    }
    const usedH = gy + rowH;
    const fit = Math.min((width - 48) / Math.max(1, usedW), (height - 64) / Math.max(1, usedH));
    const offsetX = (width - usedW * fit) / 2;
    const offsetY = (height - usedH * fit) / 2;
    const rScale = Math.min(1.6, fit);

    for (let gIdx = 0; gIdx < groups.length; gIdx++) {
      const g = groups[gIdx];
      g.members.sort((a, b) => radii[b] - radii[a] || nodes[a].id.localeCompare(nodes[b].id));
      for (let k = 0; k < g.members.length; k++) {
        const idx = g.members[k];
        const angle = k * GOLDEN_ANGLE;
        const dist = 24 * Math.sqrt(k);
        const nx = offsetX + (g.x + Math.cos(angle) * dist) * fit;
        const ny = offsetY + (g.y + Math.sin(angle) * dist) * fit;
        xs[idx] = nx;
        ys[idx] = ny;
        radii[idx] *= rScale;
        nodes[idx].x = nx;
        nodes[idx].y = ny;
        nodes[idx].radius = radii[idx];
      }
    }

    // Disambiguate node labels once over the full model.
    assignLabels(nodes);

    // Build typed communityId array.
    const anchorCount = Math.min(N, Math.max(1, cfg.coarseCount));
    const { communities: initialCommunities, communityIndex } = buildCommunities(
      nodes,
      xs,
      ys,
      radii,
      suppliedCoords,
      cfg.communities,
      anchorCount,
    );
    const commIdArr = new Uint32Array(N);
    for (let i = 0; i < N; i++) {
      commIdArr[i] = communityIndex.get(nodeComm(nodes[i])) ?? 0;
    }

    finalizedNodes = nodes;
    finalizedCommunityNames = initialCommunities.map((c) => c.name);

    // ---- FRAME 1: Coarse overview (top-degree anchors + community bounds) ---
    const anchorLinks: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
    const remainingLinks: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
    for (let i = 0; i < links.length; i++) {
      const l = links[i];
      if (l.sourceIndex < anchorCount && l.targetIndex < anchorCount) anchorLinks.push(l);
      else remainingLinks.push(l);
    }

    const coarseX = new Float32Array(anchorCount);
    const coarseY = new Float32Array(anchorCount);
    const coarseR = new Float32Array(anchorCount);
    const coarseC = new Uint32Array(anchorCount);
    const coarseD = new Uint32Array(anchorCount);
    for (let i = 0; i < anchorCount; i++) {
      coarseX[i] = xs[i];
      coarseY[i] = ys[i];
      coarseR[i] = radii[i];
      coarseC[i] = commIdArr[i];
      coarseD[i] = degreeArr[i];
    }
    const coarseSrc = new Uint32Array(anchorLinks.length);
    const coarseTgt = new Uint32Array(anchorLinks.length);
    for (let i = 0; i < anchorLinks.length; i++) {
      coarseSrc[i] = anchorLinks[i].sourceIndex;
      coarseTgt[i] = anchorLinks[i].targetIndex;
    }

    const coarseFrame: WorkerFrameMessage = {
      type: "frame",
      phase: "coarse",
      converged: false,
      resetAccumulator: true,
      nodesLoaded: anchorCount,
      nodesTotal,
      linksLoaded: anchorLinks.length,
      linksTotal,
      pass: 0,
      totalPasses: REFINE_PASSES,
      nodeBatch: nodes.slice(0, anchorCount),
      linkBatch: anchorLinks,
      communities: initialCommunities,
      counts: {
        nodes_shown: anchorCount,
        nodes_total: nodesTotal,
        nodes_truncated: serverTruncated || anchorCount < nodesTotal,
        links_shown: anchorLinks.length,
        links_total: linksTotal,
        max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes,
      },
      level: cfg.level,
      generationId: cfg.generationId,
      warnings,
      x: coarseX,
      y: coarseY,
      radius: coarseR,
      communityId: coarseC,
      degree: coarseD,
      sourceIndex: coarseSrc,
      targetIndex: coarseTgt,
    };
    scope.postMessage(coarseFrame, [
      coarseX.buffer,
      coarseY.buffer,
      coarseR.buffer,
      coarseC.buffer,
      coarseD.buffer,
      coarseSrc.buffer,
      coarseTgt.buffer,
    ]);

    // ---- SUBSEQUENT FRAMES: Stream remaining node & link batches ------------
    const batchSize = Math.max(1000, cfg.streamBatchSize);
    let loadedNodes = anchorCount;
    let loadedLinks = anchorLinks.length;
    let linkOffset = 0;

    while (loadedNodes < N || linkOffset < remainingLinks.length) {
      const nextNodeEnd = Math.min(N, loadedNodes + batchSize);
      const nodeSlice = loadedNodes < N ? nodes.slice(loadedNodes, nextNodeEnd) : [];
      loadedNodes = nextNodeEnd;

      const linkBatchLimit = batchSize * 2;
      const nextLinkEnd = Math.min(remainingLinks.length, linkOffset + linkBatchLimit);
      const linkSlice = linkOffset < remainingLinks.length ? remainingLinks.slice(linkOffset, nextLinkEnd) : [];
      linkOffset = nextLinkEnd;
      loadedLinks += linkSlice.length;

      const streamMsg: WorkerFrameMessage = {
        type: "frame",
        phase: "streaming",
        converged: false,
        nodesLoaded: loadedNodes,
        nodesTotal,
        linksLoaded: loadedLinks,
        linksTotal,
        pass: 0,
        totalPasses: REFINE_PASSES,
        nodeBatch: nodeSlice,
        linkBatch: linkSlice,
        counts: {
          nodes_shown: loadedNodes,
          nodes_total: nodesTotal,
          nodes_truncated: serverTruncated || loadedNodes < nodesTotal,
          links_shown: loadedLinks,
          links_total: linksTotal,
          max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes,
        },
        level: cfg.level,
        generationId: cfg.generationId,
        warnings,
      };
      scope.postMessage(streamMsg);
    }

    // ---- REFINEMENT FRAMES: Incremental dependency slot swaps ---------------
    if (links.length > 0 && groups.length > 0) {
      const adj: number[][] = Array.from({ length: N }, () => []);
      for (let i = 0; i < links.length; i++) {
        const a = links[i].sourceIndex;
        const b = links[i].targetIndex;
        if (a === b) continue;
        adj[a].push(b);
        adj[b].push(a);
      }
      for (let i = 0; i < N; i++) {
        if (adj[i].length > 1) adj[i].sort((u, v) => nodes[u].id.localeCompare(nodes[v].id));
      }

      let visits = 0;
      let exhausted = false;
      for (let pass = 0; pass < REFINE_PASSES && !exhausted; pass++) {
        let swapped = false;
        for (let gIdx = 0; gIdx < groups.length && !exhausted; gIdx++) {
          const members = groups[gIdx].members;
          const mLen = members.length;
          if (mLen < 2) continue;
          for (let i = 0; i < mLen && !exhausted; i++) {
            const a = members[i];
            const from = adj[a];
            for (let trial = 0; trial < 3; trial++) {
              const b = members[(i + 1 + ((i * 31 + pass * 131 + trial * 47) % mLen)) % mLen];
              if (a === b) continue;
              const to = adj[b];
              visits += from.length + to.length;
              if (visits > REFINE_VISIT_BUDGET) {
                exhausted = true;
                break;
              }
              const ax = xs[a], ay = ys[a], bx = xs[b], by = ys[b];
              let delta = 0;
              for (let k = 0; k < from.length; k++) {
                const n = from[k];
                if (n === b) continue;
                const nx = xs[n], ny = ys[n];
                delta += (bx - nx) ** 2 + (by - ny) ** 2 - (ax - nx) ** 2 - (ay - ny) ** 2;
              }
              for (let k = 0; k < to.length; k++) {
                const n = to[k];
                if (n === a) continue;
                const nx = xs[n], ny = ys[n];
                delta += (ax - nx) ** 2 + (ay - ny) ** 2 - (bx - nx) ** 2 - (by - ny) ** 2;
              }
              if (delta < -1e-8) {
                xs[a] = bx;
                xs[b] = ax;
                ys[a] = by;
                ys[b] = ay;
                swapped = true;
              }
            }
          }
        }
        // Emit progressive coordinate updates every 2 passes while refining.
        if (swapped && (pass % 2 === 1) && pass + 1 < REFINE_PASSES && !exhausted) {
          const refX = new Float32Array(N);
          const refY = new Float32Array(N);
          for (let i = 0; i < N; i++) {
            refX[i] = xs[i];
            refY[i] = ys[i];
          }
          const refMsg: WorkerFrameMessage = {
            type: "frame",
            phase: "refining",
            converged: false,
            nodesLoaded: N,
            nodesTotal,
            linksLoaded: links.length,
            linksTotal,
            pass: pass + 1,
            totalPasses: REFINE_PASSES,
            counts: {
              nodes_shown: N,
              nodes_total: nodesTotal,
              nodes_truncated: serverTruncated || N < nodesTotal,
              links_shown: links.length,
              links_total: linksTotal,
              max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes,
            },
            level: cfg.level,
            generationId: cfg.generationId,
            warnings,
            x: refX,
            y: refY,
          };
          scope.postMessage(refMsg, [refX.buffer, refY.buffer]);
        }
        if (!swapped) break;
      }
    }

    // ---- FINAL CONVERGED FRAME ----------------------------------------------
    const finalX = new Float32Array(N);
    const finalY = new Float32Array(N);
    const finalR = new Float32Array(N);
    const finalC = new Uint32Array(N);
    const finalD = new Uint32Array(N);
    for (let i = 0; i < N; i++) {
      finalX[i] = xs[i];
      finalY[i] = ys[i];
      finalR[i] = radii[i];
      finalC[i] = commIdArr[i];
      finalD[i] = degreeArr[i];
    }
    const finalSrc = new Uint32Array(links.length);
    const finalTgt = new Uint32Array(links.length);
    for (let i = 0; i < links.length; i++) {
      finalSrc[i] = links[i].sourceIndex;
      finalTgt[i] = links[i].targetIndex;
    }

    const { communities: finalCommunities } = buildCommunities(
      nodes,
      xs,
      ys,
      radii,
      suppliedCoords,
      cfg.communities,
      N,
    );

    const finalMsg: WorkerFrameMessage = {
      type: "frame",
      phase: "converged",
      converged: true,
      nodesLoaded: N,
      nodesTotal,
      linksLoaded: links.length,
      linksTotal,
      pass: REFINE_PASSES,
      totalPasses: REFINE_PASSES,
      communities: finalCommunities,
      counts: {
        nodes_shown: N,
        nodes_total: nodesTotal,
        nodes_truncated: serverTruncated || N < nodesTotal,
        links_shown: links.length,
        links_total: linksTotal,
        max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes,
      },
      level: cfg.level,
      generationId: cfg.generationId,
      warnings,
      x: finalX,
      y: finalY,
      radius: finalR,
      communityId: finalC,
      degree: finalD,
      sourceIndex: finalSrc,
      targetIndex: finalTgt,
    };
    scope.postMessage(finalMsg, [
      finalX.buffer,
      finalY.buffer,
      finalR.buffer,
      finalC.buffer,
      finalD.buffer,
      finalSrc.buffer,
      finalTgt.buffer,
    ]);
  }

  function computeSphere(): void {
    const nodes = finalizedNodes;
    const total = nodes.length;
    const sx = new Float32Array(total);
    const sy = new Float32Array(total);
    const sz = new Float32Array(total);
    if (total === 0) {
      const msg: WorkerSphereMessage = { type: "sphere", sphereX: sx, sphereY: sy, sphereZ: sz };
      scope.postMessage(msg, [sx.buffer, sy.buffer, sz.buffer]);
      return;
    }

    const normalize = (px: number, py: number, pz: number): [number, number, number] => {
      const len = Math.hypot(px, py, pz);
      return len < 1e-12 ? [0, 0, 1] : [px / len, py / len, pz / len];
    };

    const byKey = new Map<string, number[]>();
    for (let i = 0; i < total; i++) {
      const k = nodeComm(nodes[i]);
      let list = byKey.get(k);
      if (!list) {
        list = [];
        byKey.set(k, list);
      }
      list.push(i);
    }
    const keys = [...byKey.keys()].sort(cmpStr);
    const count = keys.length;
    const rawPts: Array<{ x: number; y: number; z: number; lon: number }> = [];
    for (let i = 0; i < count; i++) {
      const z = 1 - (2 * (i + 0.5)) / count;
      const r = Math.sqrt(Math.max(0, 1 - z * z));
      const lon = i * GOLDEN_ANGLE;
      const px = r * Math.cos(lon);
      const pz = r * Math.sin(lon);
      rawPts.push({ x: px, y: z, z: pz, lon: Math.atan2(pz, px) });
    }
    const bands = Math.max(1, Math.round(Math.sqrt(count)));
    const centers: Array<[number, number, number]> = [];
    for (let b = 0; b < bands; b++) {
      const lo = Math.floor((b * count) / bands);
      const hi = Math.floor(((b + 1) * count) / bands);
      const band = rawPts.slice(lo, hi).sort((p, q) => p.lon - q.lon);
      if (b % 2 === 1) band.reverse();
      for (let i = 0; i < band.length; i++) centers.push([band[i].x, band[i].y, band[i].z]);
    }

    const caps = keys.map((key, i) => {
      const members = byKey.get(key) as number[];
      const cosTheta = Math.max(-1, 1 - (2 * CAP_FILL * members.length) / total);
      return { members, theta: Math.acos(cosTheta), center: centers[i] };
    });

    const nCaps = caps.length;
    if (nCaps >= 2) {
      const pairs = (nCaps * (nCaps - 1)) / 2;
      const passes = Math.min(MAX_RELAX_PASSES, Math.floor(RELAX_PAIR_BUDGET / pairs));
      const dx = new Float64Array(nCaps);
      const dy = new Float64Array(nCaps);
      const dz = new Float64Array(nCaps);
      for (let pass = 0; pass < passes; pass++) {
        dx.fill(0);
        dy.fill(0);
        dz.fill(0);
        let moved = false;
        for (let i = 0; i < nCaps; i++) {
          const a = caps[i].center;
          for (let j = i + 1; j < nCaps; j++) {
            const b = caps[j].center;
            const want = (caps[i].theta + caps[j].theta) * 0.85;
            if (want >= Math.PI) continue;
            const dot = Math.max(-1, Math.min(1, a[0] * b[0] + a[1] * b[1] + a[2] * b[2]));
            const gap = Math.acos(dot);
            if (gap >= want) continue;
            const tax = a[0] * dot - b[0], tay = a[1] * dot - b[1], taz = a[2] * dot - b[2];
            const tbx = b[0] * dot - a[0], tby = b[1] * dot - a[1], tbz = b[2] * dot - a[2];
            const la = Math.hypot(tax, tay, taz), lb = Math.hypot(tbx, tby, tbz);
            if (la < 1e-9 || lb < 1e-9) continue;
            const push = (want - gap) * 0.5;
            dx[i] += (tax / la) * push;
            dy[i] += (tay / la) * push;
            dz[i] += (taz / la) * push;
            dx[j] += (tbx / lb) * push;
            dy[j] += (tby / lb) * push;
            dz[j] += (tbz / lb) * push;
            moved = true;
          }
        }
        if (!moved) break;
        for (let i = 0; i < nCaps; i++) {
          const c = caps[i].center;
          caps[i].center = normalize(c[0] + dx[i], c[1] + dy[i], c[2] + dz[i]);
        }
      }
    }

    for (let cIdx = 0; cIdx < caps.length; cIdx++) {
      const cap = caps[cIdx];
      const mLen = cap.members.length;
      const ordered = cap.members.slice().sort((a, b) => {
        const da = nodes[a].degree ?? nodes[a].val ?? 0;
        const db = nodes[b].degree ?? nodes[b].val ?? 0;
        return db - da || cmpStr(nodes[a].id, nodes[b].id) || a - b;
      });
      const c = cap.center;
      const ax = Math.abs(c[0]), ay = Math.abs(c[1]), az = Math.abs(c[2]);
      const axis: [number, number, number] = ax <= ay && ax <= az ? [1, 0, 0] : ay <= az ? [0, 1, 0] : [0, 0, 1];
      const u = normalize(
        axis[1] * c[2] - axis[2] * c[1],
        axis[2] * c[0] - axis[0] * c[2],
        axis[0] * c[1] - axis[1] * c[0],
      );
      const v: [number, number, number] = [
        c[1] * u[2] - c[2] * u[1],
        c[2] * u[0] - c[0] * u[2],
        c[0] * u[1] - c[1] * u[0],
      ];
      for (let k = 0; k < mLen; k++) {
        const idx = ordered[k];
        const phi = mLen === 1 ? 0 : cap.theta * Math.sqrt(k / (mLen - 1 + 0.5));
        const alpha = k * GOLDEN_ANGLE;
        const sp = Math.sin(phi), cp = Math.cos(phi);
        const ca = Math.cos(alpha), sa = Math.sin(alpha);
        const pt = normalize(
          c[0] * cp + sp * (u[0] * ca + v[0] * sa),
          c[1] * cp + sp * (u[1] * ca + v[1] * sa),
          c[2] * cp + sp * (u[2] * ca + v[2] * sa),
        );
        sx[idx] = pt[0];
        sy[idx] = pt[1];
        sz[idx] = pt[2];
      }
    }
    void finalizedCommunityNames;
    const msg: WorkerSphereMessage = { type: "sphere", sphereX: sx, sphereY: sy, sphereZ: sz };
    scope.postMessage(msg, [sx.buffer, sy.buffer, sz.buffer]);
  }

  scope.onmessage = (ev: MessageEvent) => {
    try {
      const msg = ev.data as { type?: string; rows?: unknown[] };
      if (!msg || typeof msg.type !== "string") return;
      if (msg.type === "init") {
        resetState();
        initCfg = msg as unknown as WorkerInitMessage;
      } else if (msg.type === "nodes" && initCfg && Array.isArray(msg.rows)) {
        ingestNodeRows(msg.rows, initCfg.maxNodes);
      } else if (msg.type === "links" && initCfg && Array.isArray(msg.rows)) {
        rawLinksBuffer.push(msg.rows);
      } else if (msg.type === "end") {
        runPipeline();
      } else if (msg.type === "sphere") {
        computeSphere();
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      scope.postMessage({ type: "error", message } satisfies WorkerErrorMessage);
    }
  };

  scope.postMessage({ type: "ready" } satisfies WorkerReadyMessage);
}

/** Returns the self-contained inline worker source string (zero external requests). */
export function createInlineWorkerSource(): string {
  return `(${codeGraphWorkerEntry.toString()})();`;
}

/** Yield cleanly to the browser event loop without the 4ms nested setTimeout clamp. */
function createYielder(): { schedule: (fn: () => void) => void; close: () => void } {
  if (typeof MessageChannel === "function") {
    const channel = new MessageChannel();
    let pending: (() => void) | null = null;
    channel.port1.onmessage = () => {
      const fn = pending;
      pending = null;
      fn?.();
    };
    return {
      schedule(fn) {
        pending = fn;
        channel.port2.postMessage(null);
      },
      close() {
        pending = null;
        channel.port1.onmessage = null;
        channel.port1.close();
        channel.port2.close();
      },
    };
  }
  let timer: ReturnType<typeof setTimeout> | null = null;
  return {
    schedule(fn) {
      timer = setTimeout(() => {
        timer = null;
        fn();
      }, 0);
    },
    close() {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    },
  };
}

function nowMs(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function" ? performance.now() : Date.now();
}

function extractInitMetadata(payload: unknown, options: CodeGraphStreamOptions): {
  init: WorkerInitMessage;
  nodeRows: unknown[];
  linkRows: unknown[];
} {
  const data = asRecord(payload) ?? {};
  const nodeRows: unknown[] = Array.isArray(data.nodes) ? data.nodes : [];
  const linkRows: unknown[] = Array.isArray(data.links) ? data.links : [];
  const counts = normalizeCounts(data.counts);
  const coverage = asRecord(data.meta)?.coverage;
  const covRec = asRecord(coverage);
  const indexed = covRec?.indexed_total;
  const inSubs = covRec?.in_subsystems;
  const coverageValid =
    typeof indexed === "number" &&
    typeof inSubs === "number" &&
    Number.isSafeInteger(indexed) &&
    Number.isSafeInteger(inSubs) &&
    indexed >= 0 &&
    inSubs >= 0 &&
    inSubs <= indexed;
  const projection = asRecord(asRecord(data.meta)?.projection);
  const finiteInt = (v: unknown) =>
    typeof v === "number" && Number.isFinite(v) ? Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.floor(v))) : 0;
  const projectionOmitted = finiteInt(projection?.invalid_nodes) + finiteInt(projection?.invalid_edges);
  const level = typeof data.level === "string" && data.level.length <= 16_384 ? data.level : null;
  const gen =
    typeof data.generation_id === "number" && Number.isFinite(data.generation_id)
      ? String(data.generation_id)
      : typeof data.generation_id === "string" && data.generation_id.length <= 16_384
        ? data.generation_id
        : null;
  const communities = asRecord(data.communities);

  return {
    init: {
      type: "init",
      width: options.width ?? CODE_GRAPH_LAYOUT_WIDTH,
      height: options.height ?? CODE_GRAPH_LAYOUT_HEIGHT,
      level,
      generationId: gen,
      counts,
      communities,
      coverageValid,
      hasCoverage: coverage != null,
      projectionOmitted,
      totalNodeRows: nodeRows.length,
      totalLinkRows: linkRows.length,
      invalidPayload: payload != null && (!Array.isArray(data.nodes) || !Array.isArray(data.links)),
      coarseCount: options.coarseCount ?? 2000,
      streamBatchSize: options.streamBatchSize ?? 12_000,
      maxNodes: MAX_STREAMING_NODES,
      maxLinks: MAX_STREAMING_LINKS,
    },
    nodeRows,
    linkRows,
  };
}

function buildFastCoarsePreview(cfg: WorkerInitMessage, nodeRows: unknown[]): WorkerFrameMessage | null {
  const totalRows = Math.min(nodeRows.length, cfg.maxNodes);
  if (totalRows === 0) return null;
  const maxSample = Math.min(totalRows, Math.max(cfg.coarseCount * 2, 3000));
  const stride = Math.max(1, Math.floor(totalRows / maxSample));
  const seen = new Set<string>();
  const sampled: GraphVizNode[] = [];
  for (let i = 0; i < totalRows; i += stride) {
    const row = asRecord(nodeRows[i]);
    const id = typeof row?.id === "string" && row.id.length <= 16_384 ? row.id : undefined;
    if (!row || !id || seen.has(id)) continue;
    seen.add(id);
    const degRaw = typeof row.degree === "number" && Number.isFinite(row.degree) ? row.degree : typeof row.val === "number" && Number.isFinite(row.val) ? row.val : 1;
    sampled.push({
      id,
      name: typeof row.name === "string" && row.name.length <= 16_384 ? row.name : id,
      path: typeof row.path === "string" && row.path.length <= 16_384 ? row.path : undefined,
      kind: typeof row.kind === "string" && row.kind.length <= 16_384 ? row.kind : undefined,
      community: typeof row.community === "string" && row.community.length <= 16_384 ? row.community : undefined,
      area: typeof row.area === "string" && row.area.length <= 16_384 ? row.area : undefined,
      language: typeof row.language === "string" && row.language.length <= 16_384 ? row.language : undefined,
      lang: typeof row.lang === "string" && row.lang.length <= 16_384 ? row.lang : undefined,
      degree: Math.max(0, degRaw),
    });
  }
  if (sampled.length === 0) return null;
  sampled.sort((a, b) => (b.degree ?? 0) - (a.degree ?? 0) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const anchorCount = Math.min(sampled.length, Math.max(1, cfg.coarseCount));
  sampled.length = anchorCount;

  const width = Math.max(160, Number.isFinite(cfg.width) ? cfg.width : 800);
  const height = Math.max(160, Number.isFinite(cfg.height) ? cfg.height : 560);
  const commOf = (n: GraphVizNode) => (n.community || n.area || "").trim() || "_";
  const commNames = [...new Set(sampled.map(commOf))].sort();
  const colorMap = new Map(commNames.map((n, i) => [n, i]));

  const nodes: LaidOutNode[] = new Array(anchorCount);
  const byComm = new Map<string, number[]>();
  const xs = new Float32Array(anchorCount);
  const ys = new Float32Array(anchorCount);
  const rs = new Float32Array(anchorCount);
  const cs = new Uint32Array(anchorCount);
  const ds = new Uint32Array(anchorCount);

  for (let i = 0; i < anchorCount; i++) {
    const raw = sampled[i];
    const deg = Math.max(1, raw.degree ?? 1);
    const r = Math.min(9, 4 + Math.sqrt(deg));
    const comm = commOf(raw);
    rs[i] = r;
    ds[i] = Math.floor(deg);
    nodes[i] = { ...raw, label: raw.name || raw.id, x: 0, y: 0, radius: r, colorIndex: colorMap.get(comm) ?? 0 };
    let members = byComm.get(comm);
    if (!members) { members = []; byComm.set(comm, members); }
    members.push(i);
  }

  const groups = [...byComm].map(([name, members]) => ({ name, members, radius: 24 * Math.sqrt(members.length) + 34, x: 0, y: 0 }));
  groups.sort((a, b) => b.members.length - a.members.length || a.name.localeCompare(b.name));
  let area = 0;
  for (let i = 0; i < groups.length; i++) area += (groups[i].radius * 2) ** 2;
  const shelfW = Math.max(groups[0]?.radius * 2 || 0, Math.sqrt((area * width) / height));
  let gx = 0, gy = 0, rowH = 0, usedW = 0;
  for (let i = 0; i < groups.length; i++) {
    const g = groups[i];
    const size = g.radius * 2;
    if (gx > 0 && gx + size > shelfW) { gy += rowH; gx = 0; rowH = 0; }
    g.x = gx + g.radius; g.y = gy + g.radius;
    gx += size;
    if (size > rowH) rowH = size;
    if (gx > usedW) usedW = gx;
  }
  const usedH = gy + rowH;
  const fit = Math.min((width - 48) / Math.max(1, usedW), (height - 64) / Math.max(1, usedH));
  const offsetX = (width - usedW * fit) / 2;
  const offsetY = (height - usedH * fit) / 2;
  const rScale = Math.min(1.6, fit);
  const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

  const communities: GraphCommunity[] = new Array(groups.length);
  for (let gIdx = 0; gIdx < groups.length; gIdx++) {
    const g = groups[gIdx];
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (let k = 0; k < g.members.length; k++) {
      const idx = g.members[k];
      const angle = k * GOLDEN_ANGLE;
      const dist = 24 * Math.sqrt(k);
      const nx = offsetX + (g.x + Math.cos(angle) * dist) * fit;
      const ny = offsetY + (g.y + Math.sin(angle) * dist) * fit;
      const nr = rs[idx] * rScale;
      xs[idx] = nx; ys[idx] = ny; rs[idx] = nr; cs[idx] = gIdx;
      nodes[idx].x = nx; nodes[idx].y = ny; nodes[idx].radius = nr;
      if (nx - nr < minX) minX = nx - nr;
      if (nx + nr > maxX) maxX = nx + nr;
      if (ny - nr < minY) minY = ny - nr;
      if (ny + nr > maxY) maxY = ny + nr;
    }
    const cx = (minX + maxX) / 2, cy = (minY + maxY) / 2;
    let maxR = 0;
    for (let k = 0; k < g.members.length; k++) {
      const idx = g.members[k];
      const d = Math.hypot(xs[idx] - cx, ys[idx] - cy) + rs[idx];
      if (d > maxR) maxR = d;
    }
    communities[gIdx] = {
      name: g.name,
      label: g.name === "_" ? "Ungrouped" : g.name.replace(/^community[-_]/, "Group "),
      shown: g.members.length,
      count: g.members.length,
      colorIndex: colorMap.get(g.name) ?? 0,
      bounds: { x: cx, y: cy, radius: maxR },
    };
  }

  const nodesTotal = Math.max(cfg.totalNodeRows, cfg.counts?.nodes_total ?? 0);
  const linksTotal = Math.max(cfg.totalLinkRows, cfg.counts?.links_total ?? 0);
  return {
    type: "frame",
    phase: "coarse",
    converged: false,
    resetAccumulator: true,
    nodesLoaded: anchorCount,
    nodesTotal,
    linksLoaded: 0,
    linksTotal,
    pass: 0,
    totalPasses: 8,
    nodeBatch: nodes,
    linkBatch: [],
    communities,
    counts: {
      nodes_shown: anchorCount,
      nodes_total: nodesTotal,
      nodes_truncated: Boolean(cfg.counts?.nodes_truncated) || anchorCount < nodesTotal,
      links_shown: 0,
      links_total: linksTotal,
      max_nodes: cfg.counts?.max_nodes,
    },
    level: cfg.level,
    generationId: cfg.generationId,
    warnings: [],
    x: xs,
    y: ys,
    radius: rs,
    communityId: cs,
    degree: ds,
    sourceIndex: new Uint32Array(0),
    targetIndex: new Uint32Array(0),
  };
}

function canUseBlobWorker(): boolean {
  return (
    typeof Worker === "function" &&
    typeof Blob === "function" &&
    typeof URL === "function" &&
    typeof URL.createObjectURL === "function"
  );
}

/**
 * Stream a code-graph payload into progressive coarse-to-fine `CodeGraphModel`
 * snapshots backed by Structure-of-Arrays (SoA) typed arrays.
 *
 * Uses an inline Blob Web Worker when available, revoking the Blob URL right
 * after initialization. Falls back to a deterministic time-sliced main-thread
 * scheduler when Worker or Blob is unavailable.
 */
export function streamCodeGraphModel(
  payload: unknown,
  options: CodeGraphStreamOptions,
): CodeGraphStreamHandle {
  const { init, nodeRows, linkRows } = extractInitMetadata(payload, options);
  const chunkBudgetMs = Math.max(2, options.chunkBudgetMs ?? 6);
  let cancelled = false;
  let sphereRequested = false;

  // Shared accumulator on the main thread so each frame ingestion stays < 16 ms.
  const accNodes: LaidOutNode[] = [];
  const accLinks: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
  let accCommunities: GraphCommunity[] = [];
  let currentBuffers: CodeGraphBuffers = {
    nodeCount: 0,
    linkCount: 0,
    x: new Float32Array(0),
    y: new Float32Array(0),
    radius: new Float32Array(0),
    communityId: new Uint32Array(0),
    degree: new Uint32Array(0),
    sourceIndex: new Uint32Array(0),
    targetIndex: new Uint32Array(0),
  };
  let lastModel: CodeGraphModel | null = null;

  function applyFrameMessage(msg: WorkerFrameMessage): void {
    if (cancelled) return;
    if (msg.resetAccumulator) {
      accNodes.length = 0;
      accLinks.length = 0;
    }
    if (msg.nodeBatch && msg.nodeBatch.length > 0) {
      for (let i = 0; i < msg.nodeBatch.length; i++) accNodes.push(msg.nodeBatch[i]);
    }
    if (msg.linkBatch && msg.linkBatch.length > 0) {
      for (let i = 0; i < msg.linkBatch.length; i++) accLinks.push(msg.linkBatch[i]);
    }
    if (msg.communities) accCommunities = msg.communities;

    if (msg.x && msg.y) {
      currentBuffers = {
        nodeCount: msg.x.length,
        linkCount: msg.sourceIndex ? msg.sourceIndex.length : currentBuffers.linkCount,
        x: msg.x,
        y: msg.y,
        radius: msg.radius ?? currentBuffers.radius,
        communityId: msg.communityId ?? currentBuffers.communityId,
        degree: msg.degree ?? currentBuffers.degree,
        sourceIndex: msg.sourceIndex ?? currentBuffers.sourceIndex,
        targetIndex: msg.targetIndex ?? currentBuffers.targetIndex,
        sphereX: currentBuffers.sphereX,
        sphereY: currentBuffers.sphereY,
        sphereZ: currentBuffers.sphereZ,
      };
      if (msg.converged) {
        const len = Math.min(accNodes.length, msg.x.length);
        for (let i = 0; i < len; i++) {
          accNodes[i].x = msg.x[i];
          accNodes[i].y = msg.y[i];
          if (msg.radius) accNodes[i].radius = msg.radius[i];
        }
      }
    }

    const streaming: CodeGraphStreamProgress = {
      phase: msg.phase,
      converged: msg.converged,
      nodesLoaded: msg.nodesLoaded,
      nodesTotal: msg.nodesTotal,
      linksLoaded: msg.linksLoaded,
      linksTotal: msg.linksTotal,
      pass: msg.pass,
      totalPasses: msg.totalPasses,
    };

    const model: CodeGraphModel = {
      nodes: accNodes,
      links: accLinks,
      communities: accCommunities,
      counts: msg.counts,
      level: msg.level,
      generationId: msg.generationId,
      warnings: msg.warnings,
      buffers: currentBuffers,
      streaming,
    };
    lastModel = model;
    options.onSnapshot(model);
  }

  function applySphereMessage(msg: WorkerSphereMessage): void {
    if (cancelled || !lastModel) return;
    currentBuffers = {
      ...currentBuffers,
      sphereX: msg.sphereX,
      sphereY: msg.sphereY,
      sphereZ: msg.sphereZ,
    };
    const updated: CodeGraphModel = {
      ...lastModel,
      buffers: currentBuffers,
    };
    lastModel = updated;
    options.onSnapshot(updated);
  }

  // ---- PATH A: Inline Blob Web Worker --------------------------------------
  if (!options.forceFallback && canUseBlobWorker()) {
    let worker: Worker | null = null;
    let blobUrl: string | null = null;
    const yielder = createYielder();

    const revokeUrl = (): void => {
      if (blobUrl) {
        URL.revokeObjectURL(blobUrl);
        blobUrl = null;
      }
    };

    try {
      const blob = new Blob([createInlineWorkerSource()], { type: "application/javascript" });
      blobUrl = URL.createObjectURL(blob);
      worker = new Worker(blobUrl);
    } catch {
      revokeUrl();
      yielder.close();
      return runChunkedFallback(init, nodeRows, linkRows, chunkBudgetMs, applyFrameMessage, applySphereMessage, () => cancelled, () => {
        cancelled = true;
      });
    }

    let converged = false;
    worker.onmessage = (ev: MessageEvent<WorkerOutMessage>) => {
      if (cancelled) return;
      const msg = ev.data;
      if (!msg) return;
      if (msg.type === "ready") {
        revokeUrl();
        return;
      }
      if (msg.type === "error") {
        revokeUrl();
        options.onError?.(new Error(msg.message));
        return;
      }
      if (msg.type === "frame") {
        applyFrameMessage(msg);
        if (msg.converged) {
          converged = true;
          if (sphereRequested) {
            sphereRequested = false;
            worker?.postMessage({ type: "sphere" });
          }
        }
        return;
      }
      if (msg.type === "sphere") {
        applySphereMessage(msg);
      }
    };
    worker.onerror = (ev: ErrorEvent) => {
      revokeUrl();
      if (!cancelled) options.onError?.(new Error(ev.message || "Code graph worker failed"));
    };

    // Stream raw input rows to the worker in time-sliced chunks so structured
    // cloning never blocks the main thread for >16 ms.
    worker.postMessage(init);
    const NODE_SEND_CHUNK = 4_000;
    const LINK_SEND_CHUNK = 8_000;
    let nodeOffset = 0;
    let linkOffset = 0;

    const pumpInput = (): void => {
      if (cancelled || !worker) return;
      const sliceStart = nowMs();
      while (nodeOffset < nodeRows.length) {
        const end = Math.min(nodeRows.length, nodeOffset + NODE_SEND_CHUNK);
        worker.postMessage({ type: "nodes", rows: nodeRows.slice(nodeOffset, end) });
        nodeOffset = end;
        if (nowMs() - sliceStart >= chunkBudgetMs) {
          yielder.schedule(pumpInput);
          return;
        }
      }
      while (linkOffset < linkRows.length) {
        const end = Math.min(linkRows.length, linkOffset + LINK_SEND_CHUNK);
        worker.postMessage({ type: "links", rows: linkRows.slice(linkOffset, end) });
        linkOffset = end;
        if (nowMs() - sliceStart >= chunkBudgetMs) {
          yielder.schedule(pumpInput);
          return;
        }
      }
      worker.postMessage({ type: "end" });
    };

    // For large payloads, immediately emit a fast degree-ranked coarse anchor
    // frame within a single <16 ms tick so the user sees structure within 50 ms
    // while the worker ingests and refines 100% of nodes in the background.
    if (nodeRows.length > init.coarseCount) {
      yielder.schedule(() => {
        if (cancelled) return;
        const preview = buildFastCoarsePreview(init, nodeRows);
        if (preview) applyFrameMessage(preview);
        yielder.schedule(pumpInput);
      });
    } else {
      yielder.schedule(pumpInput);
    }

    return {
      cancel() {
        cancelled = true;
        revokeUrl();
        yielder.close();
        if (worker) {
          worker.terminate();
          worker = null;
        }
      },
      requestSphere() {
        if (cancelled || !worker) return;
        if (converged) worker.postMessage({ type: "sphere" });
        else sphereRequested = true;
      },
    };
  }

  // ---- PATH B: Deterministic Chunked Fallback ------------------------------
  return runChunkedFallback(
    init,
    nodeRows,
    linkRows,
    chunkBudgetMs,
    applyFrameMessage,
    applySphereMessage,
    () => cancelled,
    () => {
      cancelled = true;
    },
  );
}

/**
 * Deterministic time-sliced main-thread fallback when Worker/Blob is
 * unavailable. Executes the exact same validation, numeric link deduplication,
 * shelf/golden-angle layout, and incremental refinement passes in bounded
 * `< chunkBudgetMs` slices so main-thread work stays under 16 ms per frame.
 */
function runChunkedFallback(
  cfg: WorkerInitMessage,
  nodeRows: unknown[],
  linkRows: unknown[],
  chunkBudgetMs: number,
  emitFrame: (msg: WorkerFrameMessage) => void,
  emitSphere: (msg: WorkerSphereMessage) => void,
  isCancelled: () => boolean,
  markCancelled: () => void,
): CodeGraphStreamHandle {
  const yielder = createYielder();
  let sphereRequested = false;
  let converged = false;

  const DOC_EXTENT = 1000;
  const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));
  const REFINE_PASSES = 8;
  const REFINE_VISIT_BUDGET = 2_000_000;
  const CAP_FILL = 0.8;
  const MAX_RELAX_PASSES = 24;
  const RELAX_PAIR_BUDGET = 6_000_000;

  const isRec = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
  const asFinite = (n: unknown, fallback = 0): number => (typeof n === "number" && Number.isFinite(n) ? n : fallback);
  const asCount = (v: unknown): number => Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.floor(asFinite(v))));
  const textVal = (v: unknown): string | undefined => (typeof v === "string" && v.length <= 16_384 ? v : undefined);
  const cmpStr = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);
  const nodeComm = (n: { community?: string; area?: string }): string => (n.community || n.area || "").trim() || "_";
  const looksLikePath = (prefix: string): boolean => /[\\/]|\.[a-z0-9]+$/i.test(prefix);
  const nodeFilePath = (id: string): string | null => {
    const sep = id.indexOf("::");
    if (sep <= 0) return null;
    const prefix = id.slice(0, sep);
    return looksLikePath(prefix) ? prefix : null;
  };
  const splitSegs = (p: string): string[] => p.replace(/\\/g, "/").split("/").filter((part) => part.length > 0 && part !== ".");
  const isTestPath = (p: string): boolean => {
    const parts = p.replace(/\\/g, "/").split("/");
    const stem = (parts.pop() || "").replace(/\.[^.]+$/, "");
    return (
      parts.some((part) => /^(?:__)?(?:tests?|specs?)(?:__)?$/i.test(part)) ||
      /(?:^test[_.-]|[._-](?:tests?|specs?)$|(?:Tests?|Specs?)$)/.test(stem)
    );
  };
  const suffixOf = (parts: readonly string[], depth: number): string => {
    const w = Math.min(Math.max(depth, 1), parts.length);
    return parts.slice(parts.length - w).join("/");
  };
  const disambiguate = (
    items: readonly string[],
    segmentsOf: (item: string) => readonly string[],
    nameOf: (item: string) => string,
  ): Map<string, string> => {
    const labels = new Map<string, string>();
    const groups = new Map<string, string[]>();
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      const name = nameOf(item);
      let bucket = groups.get(name);
      if (!bucket) { bucket = []; groups.set(name, bucket); }
      bucket.push(item);
    }
    for (const [name, group] of groups) {
      if (group.length === 1) { labels.set(group[0], name); continue; }
      const claimed = new Set<string>();
      let pending = group.slice();
      for (let depth = 2; pending.length > 0; depth++) {
        const byLabel = new Map<string, string[]>();
        for (let i = 0; i < pending.length; i++) {
          const item = pending[i];
          const label = suffixOf(segmentsOf(item), depth);
          let bucket = byLabel.get(label);
          if (!bucket) { bucket = []; byLabel.set(label, bucket); }
          bucket.push(item);
        }
        const nextPending: string[] = [];
        for (const [label, members] of byLabel) {
          if (members.length === 1 && !claimed.has(label)) {
            labels.set(members[0], label);
            claimed.add(label);
          } else {
            for (let j = 0; j < members.length; j++) nextPending.push(members[j]);
          }
        }
        pending = nextPending;
        if (pending.length > 0 && pending.every((item) => segmentsOf(item).length <= depth)) break;
      }
    }
    return labels;
  };

  // Pipeline state variables for time-sliced execution
  const width = Math.max(160, asFinite(cfg.width, 800));
  const height = Math.max(160, asFinite(cfg.height, 560));
  const scaleDocExtent = cfg.level === "doc";
  const warnings: string[] = [];
  if (cfg.hasCoverage && !cfg.coverageValid) {
    warnings.push("Invalid subsystem coverage metadata; indexed-file coverage is unavailable.");
  }
  if (cfg.invalidPayload) {
    warnings.push("Invalid graph payload: nodes and links must be arrays.");
  }

  const nodeIds = new Map<string, GraphVizNode | null>();
  let nodeCursor = 0;
  let invalidNodes = 0;
  const maxNodeScan = Math.min(nodeRows.length, cfg.maxNodes);

  let validRaw: GraphVizNode[] = [];
  let indexById = new Map<string, number>();
  let cappedByMemory = false;

  const links: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
  const kindIds = new Map<string, number>();
  const seenByKind = new Map<number, Set<number>>();
  let linkCursor = 0;
  let invalidLinks = 0;
  let duplicateLinks = 0;
  const maxLinkScan = Math.min(linkRows.length, cfg.maxLinks);

  let nodes: LaidOutNode[] = [];
  let xs = new Float64Array(0);
  let ys = new Float64Array(0);
  let radii = new Float64Array(0);
  let suppliedCoords = new Uint8Array(0);
  let degreeArr = new Uint32Array(0);
  let commIdArr = new Uint32Array(0);
  let groups: Array<{ name: string; members: number[]; radius: number; x: number; y: number }> = [];
  let anchorCount = 0;
  let remainingLinks: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
  let loadedNodes = 0;
  let loadedLinks = 0;
  let remLinkOffset = 0;

  let adj: number[][] = [];
  let adjBuilt = false;
  let refPass = 0;
  let refGroup = 0;
  let refMember = 0;
  let refVisits = 0;
  let refSwappedInPass = false;

  const nodesTotal = Math.max(cfg.totalNodeRows, cfg.counts?.nodes_total ?? 0);
  const linksTotal = Math.max(cfg.totalLinkRows, cfg.counts?.links_total ?? 0);
  const serverTruncated = Boolean(cfg.counts?.nodes_truncated);

  function buildComms(shownLimit: number): { communities: GraphCommunity[]; communityIndex: Map<string, number> } {
    const grouped = new Map<string, number[]>();
    for (let i = 0; i < nodes.length; i++) {
      const name = nodeComm(nodes[i]);
      let list = grouped.get(name);
      if (!list) { list = []; grouped.set(name, list); }
      list.push(i);
    }
    const directories = new Map<string, string>();
    const hubs = new Map<string, string>();
    const communities: GraphCommunity[] = [];
    for (const [name, indices] of grouped) {
      let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
      let hasCoords = false;
      let shownInGroup = 0;
      const members: LaidOutNode[] = new Array(indices.length);
      let hubIdx = indices[0];
      for (let k = 0; k < indices.length; k++) {
        const idx = indices[k];
        const n = nodes[idx];
        members[k] = n;
        if (idx < shownLimit) shownInGroup++;
        if (suppliedCoords[idx]) hasCoords = true;
        const nx = xs[idx], ny = ys[idx], nr = radii[idx];
        if (nx - nr < minX) minX = nx - nr;
        if (nx + nr > maxX) maxX = nx + nr;
        if (ny - nr < minY) minY = ny - nr;
        if (ny + nr > maxY) maxY = ny + nr;
        const dBest = nodes[hubIdx].degree ?? 0;
        const dCur = n.degree ?? 0;
        if (dCur > dBest || (dCur === dBest && n.id < nodes[hubIdx].id)) hubIdx = idx;
      }
      const cx = (minX + maxX) / 2;
      const cy = (minY + maxY) / 2;
      let maxR = 0;
      for (let k = 0; k < indices.length; k++) {
        const idx = indices[k];
        const dist = Math.hypot(xs[idx] - cx, ys[idx] - cy) + radii[idx];
        if (dist > maxR) maxR = dist;
      }
      let caption: { label: string; directory: string };
      if (name !== "_" && !/^community[-_]\d+$/.test(name)) {
        caption = { label: name, directory: "" };
      } else {
        const pathSet = new Set<string>();
        for (let i = 0; i < members.length; i++) {
          const p = (members[i].path || "").replace(/\\/g, "/");
          if (p) pathSet.add(p);
        }
        const paths = [...pathSet];
        const srcPaths = paths.filter((p) => !isTestPath(p));
        const chosen = srcPaths.length ? srcPaths : paths;
        const dirs = new Map<string, number>();
        const whole = new Map<string, string>();
        for (let i = 0; i < chosen.length; i++) {
          const parts = chosen[i].split("/");
          parts.pop();
          const dir = parts.slice(-2).join("/");
          if (dir) {
            dirs.set(dir, (dirs.get(dir) ?? 0) + 1);
            if (!whole.has(dir)) whole.set(dir, parts.join("/"));
          }
        }
        let top = "";
        let topCount = -1;
        for (const [d, c] of dirs) {
          if (c > topCount || (c === topCount && d.localeCompare(top) < 0)) { top = d; topCount = c; }
        }
        caption = top
          ? { label: top, directory: whole.get(top) ?? top }
          : { label: name === "_" ? "Ungrouped" : name.replace(/^community[-_]/, "Group "), directory: "" };
      }
      directories.set(name, caption.directory);
      hubs.set(name, nodes[hubIdx].label || nodes[hubIdx].name || nodes[hubIdx].id);
      communities.push({
        name,
        label: caption.label,
        shown: shownInGroup,
        count: Math.max(indices.length, asCount(cfg.communities?.[name])),
        colorIndex: nodes[indices[0]].colorIndex,
        bounds: hasCoords ? null : { x: cx, y: cy, radius: maxR },
      });
    }
    communities.sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
    const counts = new Map<string, number>();
    for (let i = 0; i < communities.length; i++) counts.set(communities[i].label, (counts.get(communities[i].label) ?? 0) + 1);
    const colliding = communities.filter((g) => (counts.get(g.label) ?? 0) > 1 && g.label !== g.name);
    if (colliding.length) {
      const byName = new Map(colliding.map((g) => [g.name, g]));
      const widened = disambiguate(
        colliding.map((g) => g.name),
        (name) => splitSegs(directories.get(name) ?? ""),
        (name) => byName.get(name)?.label ?? name,
      );
      for (let i = 0; i < colliding.length; i++) {
        const g = colliding[i];
        const lbl = widened.get(g.name);
        if (lbl && directories.get(g.name)) g.label = lbl;
        else if (hubs.get(g.name)) g.label += ` · ${hubs.get(g.name)}`;
      }
    }
    const communityIndex = new Map<string, number>();
    for (let i = 0; i < communities.length; i++) communityIndex.set(communities[i].name, i);
    return { communities, communityIndex };
  }

  function computeSphereFallback(): void {
    const total = nodes.length;
    const sx = new Float32Array(total);
    const sy = new Float32Array(total);
    const sz = new Float32Array(total);
    if (total === 0) { emitSphere({ type: "sphere", sphereX: sx, sphereY: sy, sphereZ: sz }); return; }
    const normalize = (px: number, py: number, pz: number): [number, number, number] => {
      const len = Math.hypot(px, py, pz);
      return len < 1e-12 ? [0, 0, 1] : [px / len, py / len, pz / len];
    };
    const byKey = new Map<string, number[]>();
    for (let i = 0; i < total; i++) {
      const k = nodeComm(nodes[i]);
      let list = byKey.get(k);
      if (!list) { list = []; byKey.set(k, list); }
      list.push(i);
    }
    const keys = [...byKey.keys()].sort(cmpStr);
    const count = keys.length;
    const rawPts: Array<{ x: number; y: number; z: number; lon: number }> = [];
    for (let i = 0; i < count; i++) {
      const z = 1 - (2 * (i + 0.5)) / count;
      const r = Math.sqrt(Math.max(0, 1 - z * z));
      const lon = i * GOLDEN_ANGLE;
      const px = r * Math.cos(lon), pz = r * Math.sin(lon);
      rawPts.push({ x: px, y: z, z: pz, lon: Math.atan2(pz, px) });
    }
    const bands = Math.max(1, Math.round(Math.sqrt(count)));
    const centers: Array<[number, number, number]> = [];
    for (let b = 0; b < bands; b++) {
      const lo = Math.floor((b * count) / bands);
      const hi = Math.floor(((b + 1) * count) / bands);
      const band = rawPts.slice(lo, hi).sort((p, q) => p.lon - q.lon);
      if (b % 2 === 1) band.reverse();
      for (let i = 0; i < band.length; i++) centers.push([band[i].x, band[i].y, band[i].z]);
    }
    const caps = keys.map((key, i) => {
      const members = byKey.get(key) as number[];
      const cosTheta = Math.max(-1, 1 - (2 * CAP_FILL * members.length) / total);
      return { members, theta: Math.acos(cosTheta), center: centers[i] };
    });
    const nCaps = caps.length;
    if (nCaps >= 2) {
      const pairs = (nCaps * (nCaps - 1)) / 2;
      const passes = Math.min(MAX_RELAX_PASSES, Math.floor(RELAX_PAIR_BUDGET / pairs));
      const dx = new Float64Array(nCaps), dy = new Float64Array(nCaps), dz = new Float64Array(nCaps);
      for (let pass = 0; pass < passes; pass++) {
        dx.fill(0); dy.fill(0); dz.fill(0);
        let moved = false;
        for (let i = 0; i < nCaps; i++) {
          const a = caps[i].center;
          for (let j = i + 1; j < nCaps; j++) {
            const b = caps[j].center;
            const want = (caps[i].theta + caps[j].theta) * 0.85;
            if (want >= Math.PI) continue;
            const dot = Math.max(-1, Math.min(1, a[0] * b[0] + a[1] * b[1] + a[2] * b[2]));
            const gap = Math.acos(dot);
            if (gap >= want) continue;
            const tax = a[0] * dot - b[0], tay = a[1] * dot - b[1], taz = a[2] * dot - b[2];
            const tbx = b[0] * dot - a[0], tby = b[1] * dot - a[1], tbz = b[2] * dot - a[2];
            const la = Math.hypot(tax, tay, taz), lb = Math.hypot(tbx, tby, tbz);
            if (la < 1e-9 || lb < 1e-9) continue;
            const push = (want - gap) * 0.5;
            dx[i] += (tax / la) * push; dy[i] += (tay / la) * push; dz[i] += (taz / la) * push;
            dx[j] += (tbx / lb) * push; dy[j] += (tby / lb) * push; dz[j] += (tbz / lb) * push;
            moved = true;
          }
        }
        if (!moved) break;
        for (let i = 0; i < nCaps; i++) {
          const c = caps[i].center;
          caps[i].center = normalize(c[0] + dx[i], c[1] + dy[i], c[2] + dz[i]);
        }
      }
    }
    for (let cIdx = 0; cIdx < caps.length; cIdx++) {
      const cap = caps[cIdx];
      const mLen = cap.members.length;
      const ordered = cap.members.slice().sort((a, b) => {
        const da = nodes[a].degree ?? nodes[a].val ?? 0, db = nodes[b].degree ?? nodes[b].val ?? 0;
        return db - da || cmpStr(nodes[a].id, nodes[b].id) || a - b;
      });
      const c = cap.center;
      const ax = Math.abs(c[0]), ay = Math.abs(c[1]), az = Math.abs(c[2]);
      const axis: [number, number, number] = ax <= ay && ax <= az ? [1, 0, 0] : ay <= az ? [0, 1, 0] : [0, 0, 1];
      const u = normalize(
        axis[1] * c[2] - axis[2] * c[1],
        axis[2] * c[0] - axis[0] * c[2],
        axis[0] * c[1] - axis[1] * c[0],
      );
      const v: [number, number, number] = [
        c[1] * u[2] - c[2] * u[1],
        c[2] * u[0] - c[0] * u[2],
        c[0] * u[1] - c[1] * u[0],
      ];
      for (let k = 0; k < mLen; k++) {
        const idx = ordered[k];
        const phi = mLen === 1 ? 0 : cap.theta * Math.sqrt(k / (mLen - 1 + 0.5));
        const alpha = k * GOLDEN_ANGLE;
        const sp = Math.sin(phi), cp = Math.cos(phi);
        const ca = Math.cos(alpha), sa = Math.sin(alpha);
        const pt = normalize(
          c[0] * cp + sp * (u[0] * ca + v[0] * sa),
          c[1] * cp + sp * (u[1] * ca + v[1] * sa),
          c[2] * cp + sp * (u[2] * ca + v[2] * sa),
        );
        sx[idx] = pt[0]; sy[idx] = pt[1]; sz[idx] = pt[2];
      }
    }
    emitSphere({ type: "sphere", sphereX: sx, sphereY: sy, sphereZ: sz });
  }

  let stage: "nodes" | "sortNodes" | "links" | "layout" | "labels" | "emitCoarse" | "stream" | "refine" | "final" | "done" = "nodes";

  const step = (): void => {
    if (isCancelled()) { yielder.close(); return; }
    const sliceStart = nowMs();

    if (stage === "nodes") {
      while (nodeCursor < maxNodeScan) {
        const row = isRec(nodeRows[nodeCursor]) ? (nodeRows[nodeCursor] as Record<string, unknown>) : null;
        nodeCursor++;
        const id = textVal(row?.id);
        if (!row || !id) { invalidNodes++; continue; }
        if (nodeIds.has(id)) {
          invalidNodes += nodeIds.get(id) === null ? 1 : 2;
          nodeIds.set(id, null);
          continue;
        }
        const flags = Array.isArray(row.flags)
          ? row.flags.slice(0, 50).flatMap((raw: unknown) => {
              const flag = isRec(raw) ? (raw as Record<string, unknown>) : null;
              const name = textVal(flag?.flag);
              return name ? [{ flag: name, confidence: textVal(flag?.confidence) }] : [];
            })
          : [];
        nodeIds.set(id, {
          id,
          name: textVal(row.name) || id,
          path: textVal(row.path),
          kind: textVal(row.kind),
          community: textVal(row.community),
          area: textVal(row.area),
          language: textVal(row.language),
          lang: textVal(row.lang),
          degree: Math.max(0, asFinite(row.degree, asFinite(row.val, 1))),
          val: asFinite(row.val),
          file_count: asCount(row.file_count),
          summary: textVal(row.summary),
          line: asCount(row.line),
          entry: row.entry === true,
          boundary_hub: row.boundary_hub === true,
          boundary_count: asCount(row.boundary_count),
          flags,
          documentation: row.documentation === true,
          x: typeof row.x === "number" && Number.isFinite(row.x) && Math.abs(row.x) <= 1e7 ? row.x : undefined,
          y: typeof row.y === "number" && Number.isFinite(row.y) && Math.abs(row.y) <= 1e7 ? row.y : undefined,
        });
        if ((nodeCursor & 1023) === 0 && nowMs() - sliceStart >= chunkBudgetMs) {
          yielder.schedule(step);
          return;
        }
      }
      stage = "sortNodes";
      yielder.schedule(step);
      return;
    }

    if (stage === "sortNodes") {
      for (const v of nodeIds.values()) if (v !== null) validRaw.push(v);
      validRaw.sort((a, b) => (b.degree ?? 0) - (a.degree ?? 0) || cmpStr(a.id, b.id));
      if (validRaw.length > cfg.maxNodes) {
        validRaw.length = cfg.maxNodes;
        cappedByMemory = true;
      }
      if (invalidNodes) warnings.push(`${invalidNodes} invalid or ambiguous node rows omitted.`);
      if (maxNodeScan < cfg.totalNodeRows || cappedByMemory) {
        warnings.push(`Capped graph at ${validRaw.length} of ${cfg.totalNodeRows} node rows to stay within memory limits.`);
      }
      if (cfg.projectionOmitted) {
        warnings.push(`${cfg.projectionOmitted} invalid or unresolved graph records omitted by the index projection.`);
      }
      indexById = new Map();
      for (let i = 0; i < validRaw.length; i++) indexById.set(validRaw[i].id, i);
      stage = "links";
      yielder.schedule(step);
      return;
    }

    if (stage === "links") {
      const nodeStride = Math.max(1, validRaw.length);
      while (linkCursor < maxLinkScan) {
        const row = isRec(linkRows[linkCursor]) ? (linkRows[linkCursor] as Record<string, unknown>) : null;
        linkCursor++;
        const source = textVal(row?.source);
        const target = textVal(row?.target);
        if (!row || !source || !target || !nodeIds.get(source) || !nodeIds.get(target)) {
          invalidLinks++;
          continue;
        }
        const si = indexById.get(source);
        const ti = indexById.get(target);
        if (si === undefined || ti === undefined) continue;
        const kind = textVal(row.kind);
        const kindKey = kind ?? "";
        let kindId = kindIds.get(kindKey);
        if (kindId === undefined) { kindId = kindIds.size; kindIds.set(kindKey, kindId); }
        let seen = seenByKind.get(kindId);
        if (!seen) { seen = new Set<number>(); seenByKind.set(kindId, seen); }
        const edgeKey = si * nodeStride + ti;
        if (seen.has(edgeKey)) { duplicateLinks++; continue; }
        seen.add(edgeKey);
        const confidence =
          typeof row.confidence === "number" && Number.isFinite(row.confidence) && row.confidence >= 0 && row.confidence <= 1
            ? row.confidence
            : null;
        links.push({
          source, target, sourceIndex: si, targetIndex: ti, kind, confidence,
          resolution: textVal(row.resolution), label: textVal(row.label),
          evidence_count: Math.max(1, asCount(row.evidence_count)),
        });
        if ((linkCursor & 1023) === 0 && nowMs() - sliceStart >= chunkBudgetMs) {
          yielder.schedule(step);
          return;
        }
      }
      if (invalidLinks) warnings.push(`${invalidLinks} invalid links or links with ambiguous endpoints omitted.`);
      if (duplicateLinks) warnings.push(`${duplicateLinks} duplicate links merged.`);
      if (maxLinkScan < cfg.totalLinkRows) {
        warnings.push(`Examined ${maxLinkScan} of ${cfg.totalLinkRows} link rows; input exceeds the processing limit.`);
      }
      links.sort(
        (a, b) => a.sourceIndex - b.sourceIndex || a.targetIndex - b.targetIndex || cmpStr(a.kind ?? "", b.kind ?? ""),
      );
      stage = "layout";
      yielder.schedule(step);
      return;
    }

    if (stage === "layout") {
      const N = validRaw.length;
      if (N === 0) {
        const emptyCounts: GraphVizCounts | null = cfg.counts
          ? { nodes_shown: 0, nodes_total: nodesTotal, nodes_truncated: serverTruncated || 0 < nodesTotal, links_shown: 0, links_total: linksTotal, max_nodes: cfg.counts.max_nodes }
          : cfg.totalNodeRows > 0 || !cfg.invalidPayload
            ? { nodes_shown: 0, nodes_total: nodesTotal, nodes_truncated: 0 < nodesTotal, links_shown: 0, links_total: linksTotal }
            : null;
        emitFrame({
          type: "frame", phase: "converged", converged: true, nodesLoaded: 0, nodesTotal, linksLoaded: 0, linksTotal,
          pass: REFINE_PASSES, totalPasses: REFINE_PASSES, nodeBatch: [], linkBatch: [], communities: [],
          counts: emptyCounts, level: cfg.level, generationId: cfg.generationId, warnings,
          x: new Float32Array(0), y: new Float32Array(0), radius: new Float32Array(0),
          communityId: new Uint32Array(0), degree: new Uint32Array(0),
          sourceIndex: new Uint32Array(0), targetIndex: new Uint32Array(0),
        });
        converged = true;
        stage = "done";
        yielder.close();
        return;
      }

      const commNameSet = new Set<string>();
      for (let i = 0; i < N; i++) commNameSet.add(nodeComm(validRaw[i]));
      const commNames = [...commNameSet].sort();
      const colorMap = new Map<string, number>();
      for (let i = 0; i < commNames.length; i++) colorMap.set(commNames[i], i);

      xs = new Float64Array(N);
      ys = new Float64Array(N);
      radii = new Float64Array(N);
      suppliedCoords = new Uint8Array(N);
      degreeArr = new Uint32Array(N);
      nodes = new Array(N);
      const byCommunity = new Map<string, number[]>();

      for (let i = 0; i < N; i++) {
        const raw = validRaw[i];
        const deg = Math.max(1, asFinite(raw.degree, asFinite(raw.val, 1)));
        const r = Math.min(9, 4 + Math.sqrt(deg));
        const comm = nodeComm(raw);
        radii[i] = r;
        degreeArr[i] = Math.max(0, Math.floor(asFinite(raw.degree, asFinite(raw.val, 1))));
        const laid: LaidOutNode = { ...raw, label: raw.name || raw.id, x: 0, y: 0, radius: r, colorIndex: colorMap.get(comm) ?? 0 };
        nodes[i] = laid;
        if (typeof raw.x === "number" && Number.isFinite(raw.x) && typeof raw.y === "number" && Number.isFinite(raw.y)) {
          suppliedCoords[i] = 1;
          xs[i] = scaleDocExtent ? 24 + (raw.x * (width - 48)) / DOC_EXTENT : raw.x;
          ys[i] = scaleDocExtent ? 24 + (raw.y * (height - 48)) / DOC_EXTENT : raw.y;
          laid.x = xs[i];
          laid.y = ys[i];
        } else {
          let members = byCommunity.get(comm);
          if (!members) { members = []; byCommunity.set(comm, members); }
          members.push(i);
        }
      }

      groups = [...byCommunity].map(([name, members]) => ({ name, members, radius: 24 * Math.sqrt(members.length) + 34, x: 0, y: 0 }));
      groups.sort((a, b) => b.members.length - a.members.length || a.name.localeCompare(b.name));
      let totalArea = 0;
      for (let i = 0; i < groups.length; i++) totalArea += (groups[i].radius * 2) ** 2;
      const shelfWidth = Math.max(groups[0]?.radius * 2 || 0, Math.sqrt((totalArea * width) / height));
      let gx = 0, gy = 0, rowH = 0, usedW = 0;
      for (let i = 0; i < groups.length; i++) {
        const g = groups[i];
        const size = g.radius * 2;
        if (gx > 0 && gx + size > shelfWidth) { gy += rowH; gx = 0; rowH = 0; }
        g.x = gx + g.radius; g.y = gy + g.radius;
        gx += size;
        if (size > rowH) rowH = size;
        if (gx > usedW) usedW = gx;
      }
      const usedH = gy + rowH;
      const fit = Math.min((width - 48) / Math.max(1, usedW), (height - 64) / Math.max(1, usedH));
      const offsetX = (width - usedW * fit) / 2;
      const offsetY = (height - usedH * fit) / 2;
      const rScale = Math.min(1.6, fit);
      for (let gIdx = 0; gIdx < groups.length; gIdx++) {
        const g = groups[gIdx];
        g.members.sort((a, b) => radii[b] - radii[a] || nodes[a].id.localeCompare(nodes[b].id));
        for (let k = 0; k < g.members.length; k++) {
          const idx = g.members[k];
          const angle = k * GOLDEN_ANGLE;
          const dist = 24 * Math.sqrt(k);
          const nx = offsetX + (g.x + Math.cos(angle) * dist) * fit;
          const ny = offsetY + (g.y + Math.sin(angle) * dist) * fit;
          xs[idx] = nx; ys[idx] = ny; radii[idx] *= rScale;
          nodes[idx].x = nx; nodes[idx].y = ny; nodes[idx].radius = radii[idx];
        }
      }
      stage = "labels";
      yielder.schedule(step);
      return;
    }

    if (stage === "labels") {
      const byKind = new Map<string, LaidOutNode[]>();
      for (let i = 0; i < nodes.length; i++) {
        const k = nodes[i].kind ?? "";
        let bucket = byKind.get(k);
        if (!bucket) { bucket = []; byKind.set(k, bucket); }
        bucket.push(nodes[i]);
      }
      for (const group of byKind.values()) {
        const byId = new Map<string, LaidOutNode>();
        const segs = new Map<string, string[]>();
        const ids: string[] = new Array(group.length);
        for (let i = 0; i < group.length; i++) {
          const n = group[i];
          ids[i] = n.id;
          byId.set(n.id, n);
          const rawPath = n.path?.trim() || n.area?.trim() || nodeFilePath(n.id) || n.id;
          const s = splitSegs(rawPath);
          const nm = n.name || n.id;
          if (s.length === 0 || s[s.length - 1] !== nm) s.push(nm);
          segs.set(n.id, s);
        }
        const labels = disambiguate(ids, (id) => segs.get(id) ?? [], (id) => byId.get(id)?.name || id);
        for (let i = 0; i < group.length; i++) group[i].label = labels.get(group[i].id) ?? (group[i].name || group[i].id);
      }
      stage = "emitCoarse";
      yielder.schedule(step);
      return;
    }

    if (stage === "emitCoarse") {
      const N = nodes.length;
      anchorCount = Math.min(N, Math.max(1, cfg.coarseCount));
      const { communities, communityIndex } = buildComms(anchorCount);
      commIdArr = new Uint32Array(N);
      for (let i = 0; i < N; i++) commIdArr[i] = communityIndex.get(nodeComm(nodes[i])) ?? 0;

      const anchorLinks: Array<GraphVizLink & { sourceIndex: number; targetIndex: number }> = [];
      remainingLinks = [];
      for (let i = 0; i < links.length; i++) {
        const l = links[i];
        if (l.sourceIndex < anchorCount && l.targetIndex < anchorCount) anchorLinks.push(l);
        else remainingLinks.push(l);
      }
      const cx = new Float32Array(anchorCount), cy = new Float32Array(anchorCount), cr = new Float32Array(anchorCount);
      const cc = new Uint32Array(anchorCount), cd = new Uint32Array(anchorCount);
      for (let i = 0; i < anchorCount; i++) {
        cx[i] = xs[i]; cy[i] = ys[i]; cr[i] = radii[i]; cc[i] = commIdArr[i]; cd[i] = degreeArr[i];
      }
      const cSrc = new Uint32Array(anchorLinks.length), cTgt = new Uint32Array(anchorLinks.length);
      for (let i = 0; i < anchorLinks.length; i++) { cSrc[i] = anchorLinks[i].sourceIndex; cTgt[i] = anchorLinks[i].targetIndex; }
      loadedNodes = anchorCount;
      loadedLinks = anchorLinks.length;
      emitFrame({
        type: "frame", phase: "coarse", converged: false, resetAccumulator: true, nodesLoaded: anchorCount, nodesTotal,
        linksLoaded: anchorLinks.length, linksTotal, pass: 0, totalPasses: REFINE_PASSES,
        nodeBatch: nodes.slice(0, anchorCount), linkBatch: anchorLinks, communities,
        counts: { nodes_shown: anchorCount, nodes_total: nodesTotal, nodes_truncated: serverTruncated || anchorCount < nodesTotal, links_shown: anchorLinks.length, links_total: linksTotal, max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes },
        level: cfg.level, generationId: cfg.generationId, warnings,
        x: cx, y: cy, radius: cr, communityId: cc, degree: cd, sourceIndex: cSrc, targetIndex: cTgt,
      });
      stage = loadedNodes < N || remLinkOffset < remainingLinks.length ? "stream" : "refine";
      yielder.schedule(step);
      return;
    }

    if (stage === "stream") {
      const N = nodes.length;
      const batchSize = Math.max(1000, cfg.streamBatchSize);
      const nextNodeEnd = Math.min(N, loadedNodes + batchSize);
      const nodeSlice = loadedNodes < N ? nodes.slice(loadedNodes, nextNodeEnd) : [];
      loadedNodes = nextNodeEnd;
      const nextLinkEnd = Math.min(remainingLinks.length, remLinkOffset + batchSize * 2);
      const linkSlice = remLinkOffset < remainingLinks.length ? remainingLinks.slice(remLinkOffset, nextLinkEnd) : [];
      remLinkOffset = nextLinkEnd;
      loadedLinks += linkSlice.length;
      emitFrame({
        type: "frame", phase: "streaming", converged: false, nodesLoaded: loadedNodes, nodesTotal,
        linksLoaded: loadedLinks, linksTotal, pass: 0, totalPasses: REFINE_PASSES,
        nodeBatch: nodeSlice, linkBatch: linkSlice,
        counts: { nodes_shown: loadedNodes, nodes_total: nodesTotal, nodes_truncated: serverTruncated || loadedNodes < nodesTotal, links_shown: loadedLinks, links_total: linksTotal, max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes },
        level: cfg.level, generationId: cfg.generationId, warnings,
      });
      if (loadedNodes >= N && remLinkOffset >= remainingLinks.length) stage = "refine";
      yielder.schedule(step);
      return;
    }

    if (stage === "refine") {
      const N = nodes.length;
      if (links.length === 0 || groups.length === 0) {
        stage = "final";
        yielder.schedule(step);
        return;
      }
      if (!adjBuilt) {
        adj = Array.from({ length: N }, () => []);
        for (let i = 0; i < links.length; i++) {
          const a = links[i].sourceIndex, b = links[i].targetIndex;
          if (a === b) continue;
          adj[a].push(b); adj[b].push(a);
        }
        for (let i = 0; i < N; i++) if (adj[i].length > 1) adj[i].sort((u, v) => nodes[u].id.localeCompare(nodes[v].id));
        adjBuilt = true;
        yielder.schedule(step);
        return;
      }
      let exhausted = false;
      while (refPass < REFINE_PASSES && !exhausted) {
        while (refGroup < groups.length && !exhausted) {
          const members = groups[refGroup].members;
          const mLen = members.length;
          if (mLen >= 2) {
            while (refMember < mLen && !exhausted) {
              const a = members[refMember];
              const from = adj[a];
              for (let trial = 0; trial < 3; trial++) {
                const b = members[(refMember + 1 + ((refMember * 31 + refPass * 131 + trial * 47) % mLen)) % mLen];
                if (a === b) continue;
                const to = adj[b];
                refVisits += from.length + to.length;
                if (refVisits > REFINE_VISIT_BUDGET) { exhausted = true; break; }
                const ax = xs[a], ay = ys[a], bx = xs[b], by = ys[b];
                let delta = 0;
                for (let k = 0; k < from.length; k++) {
                  const n = from[k];
                  if (n === b) continue;
                  const nx = xs[n], ny = ys[n];
                  delta += (bx - nx) ** 2 + (by - ny) ** 2 - (ax - nx) ** 2 - (ay - ny) ** 2;
                }
                for (let k = 0; k < to.length; k++) {
                  const n = to[k];
                  if (n === a) continue;
                  const nx = xs[n], ny = ys[n];
                  delta += (ax - nx) ** 2 + (ay - ny) ** 2 - (bx - nx) ** 2 - (by - ny) ** 2;
                }
                if (delta < -1e-8) { xs[a] = bx; xs[b] = ax; ys[a] = by; ys[b] = ay; refSwappedInPass = true; }
              }
              refMember++;
              if ((refMember & 255) === 0 && nowMs() - sliceStart >= chunkBudgetMs) {
                yielder.schedule(step);
                return;
              }
            }
          }
          refMember = 0;
          refGroup++;
        }
        refGroup = 0;
        const swapped = refSwappedInPass;
        refSwappedInPass = false;
        refPass++;
        if (swapped && refPass % 2 === 0 && refPass < REFINE_PASSES && !exhausted) {
          const rx = new Float32Array(N), ry = new Float32Array(N);
          for (let i = 0; i < N; i++) { rx[i] = xs[i]; ry[i] = ys[i]; }
          emitFrame({
            type: "frame", phase: "refining", converged: false, nodesLoaded: N, nodesTotal,
            linksLoaded: links.length, linksTotal, pass: refPass, totalPasses: REFINE_PASSES,
            counts: { nodes_shown: N, nodes_total: nodesTotal, nodes_truncated: serverTruncated || N < nodesTotal, links_shown: links.length, links_total: linksTotal, max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes },
            level: cfg.level, generationId: cfg.generationId, warnings, x: rx, y: ry,
          });
          yielder.schedule(step);
          return;
        }
        if (!swapped) break;
      }
      stage = "final";
      yielder.schedule(step);
      return;
    }

    if (stage === "final") {
      const N = nodes.length;
      const fx = new Float32Array(N), fy = new Float32Array(N), fr = new Float32Array(N);
      const fc = new Uint32Array(N), fd = new Uint32Array(N);
      for (let i = 0; i < N; i++) { fx[i] = xs[i]; fy[i] = ys[i]; fr[i] = radii[i]; fc[i] = commIdArr[i]; fd[i] = degreeArr[i]; }
      const fSrc = new Uint32Array(links.length), fTgt = new Uint32Array(links.length);
      for (let i = 0; i < links.length; i++) { fSrc[i] = links[i].sourceIndex; fTgt[i] = links[i].targetIndex; }
      const { communities } = buildComms(N);
      emitFrame({
        type: "frame", phase: "converged", converged: true, nodesLoaded: N, nodesTotal,
        linksLoaded: links.length, linksTotal, pass: REFINE_PASSES, totalPasses: REFINE_PASSES,
        communities,
        counts: { nodes_shown: N, nodes_total: nodesTotal, nodes_truncated: serverTruncated || N < nodesTotal, links_shown: links.length, links_total: linksTotal, max_nodes: cappedByMemory ? cfg.maxNodes : cfg.counts?.max_nodes },
        level: cfg.level, generationId: cfg.generationId, warnings,
        x: fx, y: fy, radius: fr, communityId: fc, degree: fd, sourceIndex: fSrc, targetIndex: fTgt,
      });
      converged = true;
      stage = "done";
      if (sphereRequested) {
        sphereRequested = false;
        yielder.schedule(() => {
          if (!isCancelled()) computeSphereFallback();
          yielder.close();
        });
      } else {
        yielder.close();
      }
    }
  };

  yielder.schedule(step);

  return {
    cancel() {
      markCancelled();
      yielder.close();
    },
    requestSphere() {
      if (isCancelled()) return;
      if (converged) computeSphereFallback();
      else sphereRequested = true;
    },
  };
}
