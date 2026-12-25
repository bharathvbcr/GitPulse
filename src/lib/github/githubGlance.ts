// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the last `cmd_github_context` said about one repository's open pull
 * requests and issues, for the Dashboard's cards.
 *
 * Overview's load already asks for the whole context and joined only the pull
 * requests to its rows; the issues in the same answer were dropped. This keeps
 * both, so the cards cost no `gh` call of their own.
 *
 * Unlike `pullRequestReads`, a failure is recorded too: a card has room to say
 * "couldn't read", and must not show an empty list for it. The last good list
 * stays beside the failure, with the time it was read.
 */
import { writable, type Readable } from "svelte/store";
import type { IssueInfo } from "../ops/model";
import type { GitHubContext, PullRequestInfo } from "./types";

/** One listing: the last good answer, and why the latest one failed if it did. */
export interface GlanceList<T> {
  /** Null until a read has answered. Never an empty list for a failed read. */
  readonly items: readonly T[] | null;
  /** The host cut the listing, so `items.length` is a lower bound. */
  readonly truncated: boolean;
  /** When `items` was read (epoch ms); null with `items`. */
  readonly at: number | null;
  /** Why the latest read failed; null when it answered. */
  readonly error: string | null;
}

export interface GitHubGlance {
  readonly pullRequests: GlanceList<PullRequestInfo>;
  readonly issues: GlanceList<IssueInfo>;
  /** The repository has no GitHub remote: an ordinary state, not a failure. */
  readonly noRemote: boolean;
  /** The signed-in login, or null when it is not known. Kept only across a read that failed whole, as the lists are: a new list may be another account's. */
  readonly viewer: string | null;
}

/** `load_github_context`'s answer for a repository with no GitHub remote (src-tauri/src/github/mod.rs). */
const NO_REMOTE_ERROR = "No GitHub remote configured";

/** Repositories remembered at once; the oldest is dropped past this. */
export const MAX_GLANCED_REPOSITORIES = 64;

const UNREAD = { items: null, truncated: false, at: null, error: null } as const;

const store = writable<ReadonlyMap<string, GitHubGlance>>(new Map());

export const githubGlances: Readable<ReadonlyMap<string, GitHubGlance>> = { subscribe: store.subscribe };

export type GitHubReadOutcome =
  | { ok: true; context: GitHubContext }
  | { ok: false; error: string };

function nextList<T>(
  previous: GlanceList<T>,
  error: string | null,
  items: unknown,
  truncated: boolean,
  at: number,
): GlanceList<T> {
  if (error) return { ...previous, error };
  if (!Array.isArray(items)) return { ...previous, error: "The answer from GitHub had no list." };
  return { items: items as T[], truncated, at, error: null };
}

/** Records one read, good or failed. */
export function noteGitHubGlance(repoPath: string, outcome: GitHubReadOutcome, at: number = Date.now()): void {
  if (!repoPath) return;
  store.update((current) => {
    const previous = current.get(repoPath) ?? { pullRequests: UNREAD, issues: UNREAD, noRemote: false, viewer: null };
    const context = outcome.ok ? outcome.context : null;
    const noRemote = context !== null && context.error === NO_REMOTE_ERROR;
    let entry: GitHubGlance;
    if (noRemote) {
      entry = { pullRequests: UNREAD, issues: UNREAD, noRemote: true, viewer: null };
    } else {
      const whole = outcome.ok
        ? outcome.context.error || (outcome.context.available ? null : "GitHub isn't available here.")
        : outcome.error || "The read failed.";
      entry = {
        pullRequests: nextList(
          previous.pullRequests,
          whole ?? context?.prs_error ?? null,
          context?.pull_requests,
          context?.prs_truncated === true,
          at,
        ),
        issues: nextList(
          previous.issues,
          whole ?? context?.issues_error ?? null,
          context?.issues,
          context?.issues_truncated === true,
          at,
        ),
        noRemote: false,
        viewer: whole ? previous.viewer : context?.viewer_login || null,
      };
    }
    const next = new Map(current);
    // Re-inserted so the map's order is oldest read first.
    next.delete(repoPath);
    next.set(repoPath, entry);
    while (next.size > MAX_GLANCED_REPOSITORIES) {
      const oldest = next.keys().next().value;
      if (oldest === undefined) break;
      next.delete(oldest);
    }
    return next;
  });
}
