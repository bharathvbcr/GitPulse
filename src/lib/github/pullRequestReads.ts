// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The last pull-request list each repository's `cmd_github_context` returned,
 * whoever asked for it (Work's load, the Remote panel, the stack preview).
 *
 * Every chip, hover card and `#123` reference in the app reads pull requests
 * from here, so none of them costs a `gh` call of its own: a repository no
 * panel has read shows none. A read that failed, or whose pull-request listing
 * failed, does not replace the last good one; whatever shows it names the time
 * of the read.
 *
 * The list is open pull requests only, up to the backend's cap. A number that
 * is not in it may be merged, closed, past the cap, or an issue: absence is
 * never evidence that a pull request is closed.
 */
import { writable, type Readable } from "svelte/store";
import { identityKey, sameRepo, type PathIdentityOptions } from "../repos/paths";
import type { GitHubContext, PullRequestInfo } from "./types";

export interface PullRequestRead {
  readonly prs: readonly PullRequestInfo[];
  /** When the read returned (epoch ms). */
  readonly at: number;
  /** When it was asked for (epoch ms): what orders two reads that overlapped. */
  readonly startedAt: number;
  /** True when more open pull requests exist than the list holds. */
  readonly truncated: boolean;
  readonly host: string;
  readonly owner: string;
  readonly repo: string;
  /** The Git remote it was read from; empty when the read did not say. */
  readonly remote: string;
}

/** Repositories remembered at once; the oldest read is dropped past this. */
export const MAX_REMEMBERED_REPOSITORIES = 64;

const store = writable<ReadonlyMap<string, PullRequestRead>>(new Map());

export const pullRequestReads: Readable<ReadonlyMap<string, PullRequestRead>> = { subscribe: store.subscribe };

/** Per repository, when its pull requests were forgotten: a read asked for before then is not recorded. */
const forgotten = new Map<string, number>();

/**
 * Another remote was chosen: what was read, and any read still out, is about
 * another repository, where `#12` is another pull request. A linked worktree
 * shares the choice, so the caller names each checkout it knows of.
 */
export function forgetPullRequests(repoPath: string, at: number = Date.now()): void {
  forgotten.set(repoPath, at);
  store.update((current) => {
    if (!current.has(repoPath)) return current;
    const next = new Map(current);
    next.delete(repoPath);
    return next;
  });
}

/**
 * Records a read. `startedAt` is when it was asked for: a forced refresh can
 * overlap the read it replaces, and the older one landing last must not bring
 * back a pull request that was just merged.
 */
export function notePullRequests(
  repoPath: string,
  context: GitHubContext,
  at: number = Date.now(),
  startedAt: number = at,
): void {
  if (!repoPath || !context.available || context.error || context.prs_error) return;
  if (!Array.isArray(context.pull_requests)) return;
  if (startedAt < (forgotten.get(repoPath) ?? 0)) return;
  store.update((current) => {
    const held = current.get(repoPath);
    if (held && held.startedAt > startedAt) return current;
    const next = new Map(current);
    // Re-inserted so the map's order is oldest read first.
    next.delete(repoPath);
    next.set(repoPath, {
      prs: context.pull_requests,
      at,
      startedAt,
      truncated: context.prs_truncated === true,
      host: context.host,
      owner: context.owner,
      repo: context.repo,
      remote: context.remote_name ?? "",
    });
    while (next.size > MAX_REMEMBERED_REPOSITORIES) {
      const oldest = next.keys().next().value;
      if (oldest === undefined) break;
      next.delete(oldest);
    }
    return next;
  });
}

/** An open tab, as far as finding its repository's read needs one. */
export interface CheckoutTab {
  readonly path: string;
  /** Identity of the shared Git directory; null when it could not be read. */
  readonly family?: string | null;
}

/** True when both paths are checkouts of one repository, as far as the open tabs show. */
export function sameCheckoutFamily(
  a: string,
  b: string,
  tabs: readonly CheckoutTab[],
  options: PathIdentityOptions,
): boolean {
  if (sameRepo(a, b, options)) return true;
  const familyOf = (path: string) => tabs.find((tab) => sameRepo(tab.path, path, options))?.family ?? null;
  const family = familyOf(a);
  return family !== null && family === familyOf(b);
}

/**
 * The read asked for last that speaks for a checkout: its own, or that of another open
 * checkout of the same repository. Null when there is none. It never falls
 * back to whichever repository is on screen: `#12` there is another number.
 */
export function readForCheckout(
  reads: ReadonlyMap<string, PullRequestRead>,
  path: string | null | undefined,
  tabs: readonly CheckoutTab[],
  options: PathIdentityOptions,
): PullRequestRead | null {
  if (!path || !identityKey(path, options)) return null;
  let best: PullRequestRead | null = null;
  for (const [key, read] of reads) {
    if (key !== path && !sameCheckoutFamily(key, path, tabs, options)) continue;
    if (!best || read.startedAt > best.startedAt) best = read;
  }
  return best;
}

/** What a read says about a number. `unlisted` is not "closed": see the header. */
export type PullRequestLookup =
  | { readonly kind: "found"; readonly pr: PullRequestInfo; readonly read: PullRequestRead }
  | { readonly kind: "unlisted"; readonly read: PullRequestRead }
  | { readonly kind: "unread" };

export function lookupPullRequest(read: PullRequestRead | null | undefined, number: number): PullRequestLookup {
  if (!read) return { kind: "unread" };
  const pr = read.prs.find((candidate) => candidate.number === number);
  return pr ? { kind: "found", pr, read } : { kind: "unlisted", read };
}
