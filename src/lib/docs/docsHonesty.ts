// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Honesty copy for the docs Map panel — vault caps, search limits, broken links.
 */

import type { BrokenLink, DocsSearchHit, DocsStatus } from "./client";
import { DOCS_SEARCH_DEFAULT_LIMIT } from "./docGraphPayload";

export function docsStatusHonesty(status: DocsStatus | null | undefined): string | null {
  if (!status) return null;
  const parts: string[] = [];
  if (status.truncated) {
    parts.push(
      `Vault capped: indexed ${status.noteCount} notes (a resource limit was reached). This is not the whole docs set.`,
    );
  }
  if (status.skippedOversized > 0) {
    parts.push(`${status.skippedOversized} oversized note(s) skipped`);
  }
  if (status.skippedUnreadable > 0) {
    parts.push(`${status.skippedUnreadable} unreadable note(s) skipped`);
  }
  return parts.length > 0 ? parts.join(" · ") : null;
}

export function docsSearchHonesty(
  hits: DocsSearchHit[],
  limit: number = DOCS_SEARCH_DEFAULT_LIMIT,
): string | null {
  if (hits.length === 0) return null;
  if (hits.length >= limit) {
    return `Showing ${hits.length} hits (limit ${limit}). More matches may exist.`;
  }
  return null;
}

/**
 * Which body the broken-links section shows. A read that failed must never
 * share an arm with a read that found nothing: `"empty"` is only reachable
 * when the check ran and came back with zero links.
 */
export function brokenLinksSection(input: {
  loading: boolean;
  error: string | null;
  links: readonly BrokenLink[];
}): "loading" | "error" | "empty" | "list" {
  if (input.loading) return "loading";
  if (input.error) return "error";
  return input.links.length === 0 ? "empty" : "list";
}

/**
 * What the search box says about the query as typed. "No hits" is a claim
 * about a search that ran; typing alone has not run one, and editing a query
 * after a search has not either — those read "press Enter" instead. While a
 * search error is showing the box says nothing more: the error is the answer,
 * and "no hits" beside it would claim a result the failed search never gave.
 */
export function docsSearchPrompt(
  query: string,
  searchedQuery: string | null,
  hitCount: number,
  searching: boolean,
  failed = false,
): "none" | "press-enter" | null {
  const q = query.trim();
  if (searching || failed || q === "") return null;
  if (q !== searchedQuery) return "press-enter";
  return hitCount === 0 ? "none" : null;
}

/**
 * The hits on screen answer an earlier query than the one in the box. They
 * stay (editing is not searching, and a failed search keeps the earlier hits),
 * so they must say which query they answer rather than pass as this one's.
 */
export function docsHitsStale(
  query: string,
  searchedQuery: string | null,
  hitCount: number,
): boolean {
  return hitCount > 0 && searchedQuery !== null && searchedQuery !== query.trim();
}

export function brokenLinksHonesty(
  links: BrokenLink[],
  displayCap: number,
): { shown: BrokenLink[]; honesty: string | null } {
  if (links.length <= displayCap) {
    return { shown: links, honesty: null };
  }
  return {
    shown: links.slice(0, displayCap),
    honesty: `Showing ${displayCap} of ${links.length} broken links.`,
  };
}
