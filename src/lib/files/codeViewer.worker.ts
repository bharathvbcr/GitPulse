import { CodeViewerWorkerEngine } from "./codeViewerEngine";
import type { SearchResult } from "../text/lineSearch";

export type CodeViewerWorkerRequest =
  | { type: "index"; id: number; docId: number; text: string }
  | {
      type: "search";
      id: number;
      docId: number;
      query: string;
      caseSensitive: boolean;
      regex: boolean;
      maxMatches?: number;
      maxMillis?: number;
    }
  | { type: "clear"; id: number };

export type CodeViewerWorkerResponse =
  | { type: "indexed"; id: number; docId: number; lineCount: number; offsets: Uint32Array }
  | { type: "searchResult"; id: number; docId: number; result: SearchResult }
  | { type: "ok"; id: number }
  | { type: "error"; id: number; message: string };

const engine = new CodeViewerWorkerEngine();

interface WorkerScope {
  onmessage: ((event: MessageEvent<CodeViewerWorkerRequest>) => void) | null;
  postMessage(message: CodeViewerWorkerResponse, transfer?: Transferable[]): void;
}

const workerScope = self as unknown as WorkerScope;

workerScope.onmessage = (event: MessageEvent<CodeViewerWorkerRequest>) => {
  const req = event.data;
  try {
    switch (req.type) {
      case "index": {
        const indexed = engine.indexDocument(req.docId, req.text);
        // Transfer a detached copy so the worker retains its own offsets buffer
        // for subsequent `search` requests without re-indexing.
        const transferable = indexed.offsets.slice();
        workerScope.postMessage(
          {
            type: "indexed",
            id: req.id,
            docId: indexed.docId,
            lineCount: indexed.lineCount,
            offsets: transferable,
          },
          [transferable.buffer],
        );
        return;
      }
      case "search": {
        const result = engine.search(req.docId, req.query, {
          caseSensitive: req.caseSensitive,
          regex: req.regex,
          maxMatches: req.maxMatches,
          maxMillis: req.maxMillis,
        });
        workerScope.postMessage({
          type: "searchResult",
          id: req.id,
          docId: req.docId,
          result,
        });
        return;
      }
      case "clear": {
        engine.clear();
        workerScope.postMessage({ type: "ok", id: req.id });
        return;
      }
    }
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    workerScope.postMessage({ type: "error", id: req.id, message });
  }
};
