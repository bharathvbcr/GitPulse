/**
 * Dedicated Web Worker owning repository file path arrays, query filtering,
 * extension counting, tree building, pre-sorted flattening, and path search.
 */

import {
  FileTreeWorkerEngine,
  type PathSearchRequest,
  type TreeLocateRequest,
  type TreeLookupRequest,
  type TreeQueryRequest,
  type TreeSingleMatchRequest,
  type TreeWindowRequest,
} from "./fileTreeEngine";

export type TreeWorkerRequest =
  | { id: number; type: "loadStart"; repoPath: string }
  | { id: number; type: "loadBatch"; repoPath: string; paths: string[]; done: boolean }
  | { id: number; type: "setPaths"; repoPath: string; paths: string[] }
  | { id: number; type: "invalidate"; repoPath?: string }
  | { id: number; type: "retainOnly"; openRepos: string[] }
  | { id: number; type: "disposeView"; viewId: string }
  | { id: number; type: "queryTree"; payload: TreeQueryRequest }
  | { id: number; type: "getWindow"; payload: TreeWindowRequest }
  | { id: number; type: "getAllVisibleDirPaths"; viewId: string }
  | { id: number; type: "locatePath"; payload: TreeLocateRequest }
  | { id: number; type: "getRowAt"; viewId: string; index: number }
  | { id: number; type: "findExactFile"; payload: TreeLookupRequest }
  | { id: number; type: "findExactDir"; payload: TreeLookupRequest }
  | { id: number; type: "findSoleMatch"; payload: TreeSingleMatchRequest }
  | { id: number; type: "listPathsInDir"; repoPath: string; parentDir: string; statusPaths: string[] }
  | { id: number; type: "listPathsUnder"; repoPath: string; targetPath: string }
  | { id: number; type: "searchPaths"; payload: PathSearchRequest }
  | { id: number; type: "getRepoPaths"; repoPath: string };

export type TreeWorkerResponse =
  | { id: number; ok: true; result: unknown }
  | { id: number; ok: false; error: string };

const engine = new FileTreeWorkerEngine();

self.onmessage = (event: MessageEvent<TreeWorkerRequest>) => {
  const msg = event.data;
  try {
    let result: unknown;
    switch (msg.type) {
      case "loadStart":
        engine.loadStart(msg.repoPath);
        result = null;
        break;
      case "loadBatch":
        result = engine.loadBatch(msg.repoPath, msg.paths, msg.done);
        break;
      case "setPaths":
        result = engine.setPaths(msg.repoPath, msg.paths);
        break;
      case "invalidate":
        engine.invalidate(msg.repoPath);
        result = null;
        break;
      case "retainOnly":
        engine.retainOnly(msg.openRepos);
        result = null;
        break;
      case "disposeView":
        engine.disposeView(msg.viewId);
        result = null;
        break;
      case "queryTree":
        result = engine.queryTree(msg.payload);
        break;
      case "getWindow":
        result = engine.getWindow(msg.payload);
        break;
      case "getAllVisibleDirPaths":
        result = engine.getAllVisibleDirPaths(msg.viewId);
        break;
      case "locatePath":
        result = engine.locatePath(msg.payload);
        break;
      case "getRowAt":
        result = engine.getRowAt(msg.viewId, msg.index);
        break;
      case "findExactFile":
        result = engine.findExactFile(msg.payload);
        break;
      case "findExactDir":
        result = engine.findExactDir(msg.payload);
        break;
      case "findSoleMatch":
        result = engine.findSoleMatch(msg.payload);
        break;
      case "listPathsInDir":
        result = engine.listPathsInDir(msg.repoPath, msg.parentDir, msg.statusPaths);
        break;
      case "listPathsUnder":
        result = engine.listPathsUnder(msg.repoPath, msg.targetPath);
        break;
      case "searchPaths":
        result = engine.searchPaths(msg.payload);
        break;
      case "getRepoPaths":
        result = engine.getRepoPaths(msg.repoPath);
        break;
    }
    const response: TreeWorkerResponse = { id: msg.id, ok: true, result };
    self.postMessage(response);
  } catch (err: unknown) {
    const response: TreeWorkerResponse = {
      id: msg.id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
    self.postMessage(response);
  }
};
