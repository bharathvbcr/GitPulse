/**
 * Typed IPC wrappers for streaming pull request diffs from the Rust
 * `PrDiffIndexCache` without 512 KB truncation.
 */

import { invoke } from "../ipc/invoke";
import type { PrDiffFileChunk, PrDiffManifest, PullRequestDiff } from "./types";

export const DEFAULT_PR_CHUNK_LINES = 400;

/** Fetches the complete file manifest for a pull request diff. */
export function fetchPrDiffManifest(
  repoPath: string,
  number: number,
  headOid: string,
): Promise<PrDiffManifest> {
  return invoke<PrDiffManifest>("cmd_github_pr_diff_manifest", {
    repoPath,
    number,
    headOid,
  });
}

/** Fetches one bounded (<256 KB) line slice for a single file in a PR diff. */
export function fetchPrDiffFileChunk(
  repoPath: string,
  number: number,
  headOid: string,
  filePath: string,
  startLine: number,
  maxLines: number = DEFAULT_PR_CHUNK_LINES,
): Promise<PrDiffFileChunk> {
  return invoke<PrDiffFileChunk>("cmd_github_pr_diff_file_chunk", {
    repoPath,
    number,
    headOid,
    filePath,
    startLine,
    maxLines,
  });
}

/**
 * Compatibility wrapper for callers that expect a single capped diff string
 * (or when a PR detail has not yet resolved a `head_oid`).
 */
export function fetchPrDiffLegacy(
  repoPath: string,
  number: number,
): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_github_pr_diff", {
    repoPath,
    number,
  });
}
