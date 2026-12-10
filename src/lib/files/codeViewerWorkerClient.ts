import { CodeViewerWorkerEngine } from "./codeViewerEngine";
import type { CodeViewerWorkerRequest, CodeViewerWorkerResponse } from "./codeViewer.worker";
import type { SearchOptions, SearchResult } from "../text/lineSearch";

interface PendingRequest {
  resolve: (value: CodeViewerWorkerResponse) => void;
  reject: (reason: Error) => void;
}

export interface CodeViewerWorkerClient {
  indexDocument(docId: number, text: string): Promise<Uint32Array | null>;
  search(docId: number, query: string, options: SearchOptions): Promise<SearchResult | null>;
  clear(): void;
  restart(): void;
  terminate(): void;
}

function spawnCodeViewerWorker(): Worker | null {
  if (typeof Worker === "undefined") return null;
  return new Worker(new URL("./codeViewer.worker.ts", import.meta.url), {
    type: "module",
  });
}

export function createCodeViewerWorkerClient(
  createWorker: () => Worker | null = spawnCodeViewerWorker,
): CodeViewerWorkerClient {
  let worker: Worker | null = null;
  let fallbackEngine: CodeViewerWorkerEngine | null = null;
  let nextId = 1;
  let indexGeneration = 0;
  let searchGeneration = 0;
  const pending = new Map<number, PendingRequest>();

  function failAll(message: string): void {
    const err = new Error(message);
    for (const req of pending.values()) {
      req.reject(err);
    }
    pending.clear();
  }

  function tearDownWorker(): void {
    if (worker) {
      worker.onmessage = null;
      worker.onerror = null;
      worker.onmessageerror = null;
      worker.terminate();
      worker = null;
    }
  }

  function ensureWorker(): Worker | null {
    if (worker) return worker;
    if (fallbackEngine) return null;
    const spawned = createWorker();
    if (!spawned) {
      fallbackEngine = new CodeViewerWorkerEngine();
      return null;
    }
    spawned.onmessage = (event: MessageEvent<CodeViewerWorkerResponse>) => {
      const msg = event.data;
      const entry = pending.get(msg.id);
      if (!entry) return;
      pending.delete(msg.id);
      if (msg.type === "error") {
        entry.reject(new Error(msg.message));
      } else {
        entry.resolve(msg);
      }
    };
    spawned.onerror = (event: ErrorEvent) => {
      const detail = event.message || "Code viewer worker crashed unexpectedly.";
      tearDownWorker();
      failAll(detail);
    };
    spawned.onmessageerror = () => {
      tearDownWorker();
      failAll("Code viewer worker failed to decode a message.");
    };
    worker = spawned;
    return worker;
  }

  function send(request: CodeViewerWorkerRequest): Promise<CodeViewerWorkerResponse> {
    const activeWorker = ensureWorker();
    if (!activeWorker) {
      const engine = fallbackEngine ?? (fallbackEngine = new CodeViewerWorkerEngine());
      return Promise.resolve().then((): CodeViewerWorkerResponse => {
        switch (request.type) {
          case "index": {
            const indexed = engine.indexDocument(request.docId, request.text);
            return {
              type: "indexed",
              id: request.id,
              docId: indexed.docId,
              lineCount: indexed.lineCount,
              offsets: indexed.offsets,
            };
          }
          case "search": {
            const result = engine.search(request.docId, request.query, {
              caseSensitive: request.caseSensitive,
              regex: request.regex,
              maxMatches: request.maxMatches,
              maxMillis: request.maxMillis,
            });
            return {
              type: "searchResult",
              id: request.id,
              docId: request.docId,
              result,
            };
          }
          case "clear":
            engine.clear();
            return { type: "ok", id: request.id };
        }
      });
    }

    return new Promise<CodeViewerWorkerResponse>((resolve, reject) => {
      pending.set(request.id, { resolve, reject });
      try {
        activeWorker.postMessage(request);
      } catch (err: unknown) {
        pending.delete(request.id);
        tearDownWorker();
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  return {
    async indexDocument(docId: number, text: string): Promise<Uint32Array | null> {
      const gen = ++indexGeneration;
      const id = nextId++;
      const res = await send({ type: "index", id, docId, text });
      if (gen !== indexGeneration || res.type !== "indexed") return null;
      return res.offsets;
    },

    async search(docId: number, query: string, options: SearchOptions): Promise<SearchResult | null> {
      const gen = ++searchGeneration;
      const id = nextId++;
      const res = await send({
        type: "search",
        id,
        docId,
        query,
        caseSensitive: !!options.caseSensitive,
        regex: !!options.regex,
        maxMatches: options.maxMatches,
        maxMillis: options.maxMillis,
      });
      if (gen !== searchGeneration || res.type !== "searchResult") return null;
      return res.result;
    },

    clear(): void {
      indexGeneration += 1;
      searchGeneration += 1;
      if (worker) {
        const id = nextId++;
        void send({ type: "clear", id }).catch(() => {});
      } else if (fallbackEngine) {
        fallbackEngine.clear();
      }
    },

    restart(): void {
      indexGeneration += 1;
      searchGeneration += 1;
      tearDownWorker();
      failAll("Code viewer worker restarted.");
      fallbackEngine?.clear();
    },

    terminate(): void {
      indexGeneration += 1;
      searchGeneration += 1;
      tearDownWorker();
      pending.clear();
      fallbackEngine?.clear();
      fallbackEngine = null;
    },
  };
}
