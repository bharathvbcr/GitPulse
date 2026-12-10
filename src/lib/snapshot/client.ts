/**
 * The typed IPC seam for quarantined snapshot import (Labs feature
 * `snapshot_import`). Command names are spelled out literally at each call so
 * `check:ipc` can verify them against the Rust registry; the injected seam is
 * named `invokeFn` for the same reason.
 *
 * There is deliberately no MCP counterpart to accept: it is the desktop's call.
 */

import { invoke } from "../ipc/invoke";
import type {
  AcceptOutcome,
  ExportResult,
  QuarantineEntry,
  SnapshotReview,
} from "./types";

export type InvokeFn = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

export interface SnapshotClient {
  /** The native file panel; null when it was cancelled. */
  pickBundle(): Promise<string | null>;
  exportLane(repoPath: string, lane: string, base: string, outputPath: string): Promise<ExportResult>;
  importBundle(repoPath: string, bundlePath: string): Promise<SnapshotReview>;
  list(repoPath: string): Promise<QuarantineEntry[]>;
  review(repoPath: string, id: string): Promise<SnapshotReview>;
  accept(repoPath: string, id: string, branch: string): Promise<AcceptOutcome>;
  reject(repoPath: string, id: string): Promise<void>;
}

export function createSnapshotClient(invokeFn: InvokeFn = invoke as InvokeFn): SnapshotClient {
  return {
    pickBundle: () => invokeFn<string | null>("cmd_snapshot_pick_bundle"),
    exportLane: (repoPath, lane, base, outputPath) =>
      invokeFn<ExportResult>("cmd_snapshot_export", { repoPath, lane, base, outputPath }),
    importBundle: (repoPath, bundlePath) =>
      invokeFn<SnapshotReview>("cmd_snapshot_import", { repoPath, bundlePath }),
    list: (repoPath) => invokeFn<QuarantineEntry[]>("cmd_snapshot_list", { repoPath }),
    review: (repoPath, id) => invokeFn<SnapshotReview>("cmd_snapshot_review", { repoPath, id }),
    accept: (repoPath, id, branch) =>
      invokeFn<AcceptOutcome>("cmd_snapshot_accept", { repoPath, id, branch }),
    reject: (repoPath, id) => invokeFn<void>("cmd_snapshot_reject", { repoPath, id }),
  };
}

export const snapshotClient: SnapshotClient = createSnapshotClient();
