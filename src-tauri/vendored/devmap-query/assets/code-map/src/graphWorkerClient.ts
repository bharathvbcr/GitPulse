/**
 * Async inline Blob Web Worker controller for DevMap code graphs.
 *
 * Pure TypeScript with zero external dependencies and zero DOM assumptions so
 * both DevCouncil's standalone HTML page (`mapView.ts`) and GitPulse's vendored
 * Svelte canvas (`CodeGraphCanvas.svelte`) share the exact same controller.
 *
 * Constructs an inline `Blob` worker from `graphWorkerBootstrap.toString()` and
 * revokes the object URL immediately after startup. Falls back deterministically
 * to chunked in-process execution when `Worker` or `URL.createObjectURL` is
 * unavailable or blocked by CSP.
 */

import type { SpherePoint } from "./globeLayout";
import {
  CODE_GRAPH_LAYOUT_HEIGHT,
  CODE_GRAPH_LAYOUT_WIDTH,
  type CodeGraphModel,
  type GraphCommunity,
  type LaidOutNode,
} from "./graphPayload";
import {
  createInProcessGraphWorker,
  graphWorkerBootstrap,
  SUPERNODE_ID_PREFIX,
  type WorkerLoadOptions,
  type WorkerRequest,
  type WorkerResponse,
  type WorkerSearchFilters,
  type WorkerSearchMatch,
  type WorkerTraceConnection,
  type WorkerTraceDirection,
  type WorkerViewTransfer,
} from "./graphWorkerCore";

export { SUPERNODE_ID_PREFIX };
export type {
  WorkerLoadOptions,
  WorkerSearchFilters,
  WorkerSearchMatch,
  WorkerTraceConnection,
  WorkerTraceDirection,
};

export interface WorkerViewSnapshot {
  model: CodeGraphModel;
  unitPoints: SpherePoint[];
  expandedCommunities: ReadonlySet<string>;
  totalIndexedNodes: number;
  totalIndexedLinks: number;
  hierarchical: boolean;
}

export interface WorkerSearchResult {
  total: number;
  matches: WorkerSearchMatch[];
}

export interface WorkerTraceResult {
  ids: string[];
  truncated: boolean;
  visitedEdges: number;
  connections: WorkerTraceConnection[];
}

export interface GraphWorkerController {
  readonly mode: "worker" | "fallback";
  load(payload: unknown, options?: WorkerLoadOptions): Promise<WorkerViewSnapshot>;
  loadRawJson(json: string | ArrayBuffer, options?: WorkerLoadOptions): Promise<WorkerViewSnapshot>;
  toggleCommunity(community: string, includeSphere?: boolean): Promise<WorkerViewSnapshot>;
  setCommunityExpanded(community: string, expanded: boolean, includeSphere?: boolean): Promise<WorkerViewSnapshot>;
  expandForNode(
    nodeId: string,
    includeSphere?: boolean,
  ): Promise<{ snapshot: WorkerViewSnapshot; found: boolean; community: string | null }>;
  setSphereEnabled(enabled: boolean): Promise<WorkerViewSnapshot>;
  search(filters: WorkerSearchFilters): Promise<WorkerSearchResult>;
  trace(nodeId: string, direction: WorkerTraceDirection, depth: number): Promise<WorkerTraceResult>;
  destroy(): void;
}

export interface GraphWorkerControllerOptions {
  /** Force the deterministic in-process fallback (useful for tests). */
  forceFallback?: boolean;
}

/** Check whether a node id belongs to a collapsed community supernode. */
export function isSupernodeId(id: string): boolean {
  return id.startsWith(SUPERNODE_ID_PREFIX);
}

/** Extract the community name from a supernode id, or null if not a supernode. */
export function supernodeCommunityName(id: string): string | null {
  return id.startsWith(SUPERNODE_ID_PREFIX) ? id.slice(SUPERNODE_ID_PREFIX.length) : null;
}

/** Reconstruct a `CodeGraphModel` and optional sphere points from transferred typed arrays. */
export function reconstructModelFromTransfer(view: WorkerViewTransfer): WorkerViewSnapshot {
  const { coords, nodeMeta, supernodeBounds, linkEndpoints, sphereCoords } = view;
  const nodeCount = view.nodes.length;
  const nodes: LaidOutNode[] = new Array(nodeCount);

  for (let i = 0; i < nodeCount; i++) {
    const row = view.nodes[i];
    nodes[i] = {
      ...row,
      x: coords[i * 3],
      y: coords[i * 3 + 1],
      radius: coords[i * 3 + 2],
      colorIndex: nodeMeta[i * 2],
    };
  }

  const linkCount = view.links.length;
  const links: CodeGraphModel["links"] = new Array(linkCount);
  for (let i = 0; i < linkCount; i++) {
    const s = linkEndpoints[i * 3];
    const t = linkEndpoints[i * 3 + 1];
    const evidence = linkEndpoints[i * 3 + 2];
    const meta = view.links[i];
    links[i] = {
      source: nodes[s]?.id ?? "",
      target: nodes[t]?.id ?? "",
      sourceIndex: s,
      targetIndex: t,
      kind: meta.kind,
      confidence: meta.confidence,
      resolution: meta.resolution,
      label: meta.label,
      evidence_count: evidence,
    };
  }

  const communities: GraphCommunity[] = view.communities.map((c, ci) => ({
    name: c.name,
    label: c.label,
    count: c.count,
    shown: c.shown,
    colorIndex: c.colorIndex,
    bounds: c.hasBounds
      ? {
          x: supernodeBounds[ci * 3],
          y: supernodeBounds[ci * 3 + 1],
          radius: supernodeBounds[ci * 3 + 2],
        }
      : null,
  }));

  const unitPoints: SpherePoint[] = [];
  if (sphereCoords && sphereCoords.length >= nodeCount * 3) {
    for (let i = 0; i < nodeCount; i++) {
      unitPoints.push({
        x: sphereCoords[i * 3],
        y: sphereCoords[i * 3 + 1],
        z: sphereCoords[i * 3 + 2],
      });
    }
  }

  return {
    model: {
      nodes,
      links,
      communities,
      counts: view.counts,
      level: view.level,
      generationId: view.generationId,
      warnings: view.warnings,
    },
    unitPoints,
    expandedCommunities: new Set(view.expandedCommunities),
    totalIndexedNodes: view.totalIndexedNodes,
    totalIndexedLinks: view.totalIndexedLinks,
    hierarchical: view.hierarchical,
  };
}

interface WorkerTransport {
  onmessage: ((event: { data: WorkerResponse }) => void) | null;
  onerror?: ((event: unknown) => void) | null;
  postMessage(request: WorkerRequest, transfer?: Transferable[]): void;
  terminate(): void;
}

function tryCreateBlobWorker(): { transport: WorkerTransport; revokeUrl: () => void } | null {
  if (
    typeof Worker === "undefined" ||
    typeof Blob === "undefined" ||
    typeof URL === "undefined" ||
    typeof URL.createObjectURL !== "function"
  ) {
    return null;
  }
  let url: string | null = null;
  const revokeUrl = () => {
    if (url && typeof URL.revokeObjectURL === "function") {
      const target = url;
      url = null;
      try {
        URL.revokeObjectURL(target);
      } catch {
        // Ignore revoke failures on restricted runtimes.
      }
    }
  };
  try {
    const source = `(${graphWorkerBootstrap.toString()})(self);`;
    const blob = new Blob([source], { type: "application/javascript" });
    url = URL.createObjectURL(blob);
    const worker = new Worker(url);
    return { transport: worker as unknown as WorkerTransport, revokeUrl };
  } catch {
    revokeUrl();
    return null;
  }
}

export function createGraphWorkerController(options?: GraphWorkerControllerOptions): GraphWorkerController {
  const created = options?.forceFallback ? null : tryCreateBlobWorker();
  const mode: "worker" | "fallback" = created ? "worker" : "fallback";
  const transport: WorkerTransport = created ? created.transport : createInProcessGraphWorker();
  const revokeUrl = created ? created.revokeUrl : () => {};

  let nextId = 1;
  let destroyed = false;
  const pending = new Map<
    number,
    { resolve: (res: WorkerResponse) => void; reject: (err: Error) => void }
  >();

  transport.onmessage = (event: { data: WorkerResponse }) => {
    // Worker has booted and processed a message; safe to revoke the Blob URL now.
    revokeUrl();
    const msg = event.data;
    const entry = pending.get(msg.id);
    if (!entry) return;
    pending.delete(msg.id);
    if (!msg.ok) {
      entry.reject(new Error(msg.error));
    } else {
      entry.resolve(msg);
    }
  };

  transport.onerror = (event: unknown) => {
    revokeUrl();
    const message =
      typeof event === "object" && event !== null && "message" in event && typeof (event as { message: unknown }).message === "string"
        ? (event as { message: string }).message
        : "Graph worker error";
    for (const entry of pending.values()) {
      entry.reject(new Error(message));
    }
    pending.clear();
  };

  type WorkerRequestPayload = WorkerRequest extends infer U ? (U extends WorkerRequest ? Omit<U, "id"> : never) : never;

  function send<T extends WorkerResponse>(
    request: WorkerRequestPayload,
    transfer?: Transferable[],
  ): Promise<T> {
    if (destroyed) return Promise.reject(new Error("Graph worker controller destroyed"));
    const id = nextId++;
    return new Promise<T>((resolve, reject) => {
      pending.set(id, {
        resolve: (res) => resolve(res as T),
        reject,
      });
      if (transfer && transfer.length > 0) {
        transport.postMessage({ ...request, id } as WorkerRequest, transfer);
      } else {
        transport.postMessage({ ...request, id } as WorkerRequest);
      }
    });
  }

  const yieldToMain = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

  async function loadLargeObjectChunked(
    payload: Record<string, unknown>,
    resolvedOptions: WorkerLoadOptions,
  ): Promise<WorkerViewSnapshot> {
    const nodes = Array.isArray(payload.nodes) ? payload.nodes : [];
    const links = Array.isArray(payload.links) ? payload.links : [];
    const validShape = Array.isArray(payload.nodes) && Array.isArray(payload.links);
    await send<Extract<WorkerResponse, { type: "ack" }>>({
      type: "loadBegin",
      meta: {
        level: payload.level,
        counts: payload.counts,
        communities: payload.communities,
        generation_id: payload.generation_id,
        meta: payload.meta,
        nodeCount: nodes.length,
        linkCount: links.length,
        validShape,
        isNullPayload: false,
      },
      options: resolvedOptions,
    });
    const NODE_CHUNK = 300;
    for (let i = 0; i < nodes.length; i += NODE_CHUNK) {
      await yieldToMain();
      if (destroyed) throw new Error("Graph worker controller destroyed");
      await send<Extract<WorkerResponse, { type: "ack" }>>({
        type: "loadNodesChunk",
        nodes: nodes.slice(i, i + NODE_CHUNK),
      });
    }
    const LINK_CHUNK = 400;
    for (let i = 0; i < links.length; i += LINK_CHUNK) {
      await yieldToMain();
      if (destroyed) throw new Error("Graph worker controller destroyed");
      await send<Extract<WorkerResponse, { type: "ack" }>>({
        type: "loadLinksChunk",
        links: links.slice(i, i + LINK_CHUNK),
      });
    }
    await yieldToMain();
    const res = await send<Extract<WorkerResponse, { type: "view" }>>({ type: "loadCommit" });
    return reconstructModelFromTransfer(res.view);
  }

  return {
    mode,

    async load(payload: unknown, loadOptions?: WorkerLoadOptions): Promise<WorkerViewSnapshot> {
      const resolvedOptions: WorkerLoadOptions = {
        width: loadOptions?.width ?? CODE_GRAPH_LAYOUT_WIDTH,
        height: loadOptions?.height ?? CODE_GRAPH_LAYOUT_HEIGHT,
        collapseThreshold: loadOptions?.collapseThreshold,
        includeSphere: loadOptions?.includeSphere,
      };
      if (typeof payload === "string" || payload instanceof ArrayBuffer) {
        return this.loadRawJson(payload, resolvedOptions);
      }
      if (
        mode === "worker" &&
        payload !== null &&
        typeof payload === "object" &&
        !Array.isArray(payload)
      ) {
        const rec = payload as Record<string, unknown>;
        const nLen = Array.isArray(rec.nodes) ? rec.nodes.length : 0;
        const lLen = Array.isArray(rec.links) ? rec.links.length : 0;
        if (nLen + lLen > 2000) {
          return loadLargeObjectChunked(rec, resolvedOptions);
        }
      }
      const res = await send<Extract<WorkerResponse, { type: "view" }>>({
        type: "load",
        payload,
        options: resolvedOptions,
      });
      return reconstructModelFromTransfer(res.view);
    },

    async loadRawJson(
      json: string | ArrayBuffer,
      loadOptions?: WorkerLoadOptions,
    ): Promise<WorkerViewSnapshot> {
      const resolvedOptions: WorkerLoadOptions = {
        width: loadOptions?.width ?? CODE_GRAPH_LAYOUT_WIDTH,
        height: loadOptions?.height ?? CODE_GRAPH_LAYOUT_HEIGHT,
        collapseThreshold: loadOptions?.collapseThreshold,
        includeSphere: loadOptions?.includeSphere,
      };
      const transfer = json instanceof ArrayBuffer ? [json] : undefined;
      const res = await send<Extract<WorkerResponse, { type: "view" }>>(
        {
          type: "loadRawJson",
          json,
          options: resolvedOptions,
        },
        transfer,
      );
      return reconstructModelFromTransfer(res.view);
    },

    async toggleCommunity(community: string, includeSphere = false): Promise<WorkerViewSnapshot> {
      const res = await send<Extract<WorkerResponse, { type: "view" }>>({
        type: "toggleCommunity",
        community,
        includeSphere,
      });
      return reconstructModelFromTransfer(res.view);
    },

    async setCommunityExpanded(
      community: string,
      expanded: boolean,
      includeSphere = false,
    ): Promise<WorkerViewSnapshot> {
      const res = await send<Extract<WorkerResponse, { type: "view" }>>({
        type: "setCommunityExpanded",
        community,
        expanded,
        includeSphere,
      });
      return reconstructModelFromTransfer(res.view);
    },

    async expandForNode(
      nodeId: string,
      includeSphere = false,
    ): Promise<{ snapshot: WorkerViewSnapshot; found: boolean; community: string | null }> {
      const res = await send<Extract<WorkerResponse, { type: "expandForNode" }>>({
        type: "expandForNode",
        nodeId,
        includeSphere,
      });
      return {
        snapshot: reconstructModelFromTransfer(res.view),
        found: res.found,
        community: res.community,
      };
    },

    async setSphereEnabled(enabled: boolean): Promise<WorkerViewSnapshot> {
      const res = await send<Extract<WorkerResponse, { type: "view" }>>({
        type: "setSphereEnabled",
        enabled,
      });
      return reconstructModelFromTransfer(res.view);
    },

    async search(filters: WorkerSearchFilters): Promise<WorkerSearchResult> {
      const res = await send<Extract<WorkerResponse, { type: "search" }>>({
        type: "search",
        filters,
      });
      return { total: res.total, matches: res.matches };
    },

    async trace(
      nodeId: string,
      direction: WorkerTraceDirection,
      depth: number,
    ): Promise<WorkerTraceResult> {
      const res = await send<Extract<WorkerResponse, { type: "trace" }>>({
        type: "trace",
        nodeId,
        direction,
        depth,
      });
      return {
        ids: res.ids,
        truncated: res.truncated,
        visitedEdges: res.visitedEdges,
        connections: res.connections,
      };
    },

    destroy(): void {
      if (destroyed) return;
      destroyed = true;
      revokeUrl();
      for (const entry of pending.values()) {
        entry.reject(new Error("Graph worker controller destroyed"));
      }
      pending.clear();
      transport.terminate();
    },
  };
}
