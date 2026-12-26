// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Finding pull-request references in prose: `#12`, `owner/repo#12` and a
 * `https://github.com/owner/repo/pull/12` address.
 *
 * GitHub numbers issues and pull requests from one sequence, so a bare `#12`
 * is a pull request only when the repository's last read lists it as one. An
 * unlisted number stays plain text. A full address says "pull" itself, so it
 * needs only to name this repository.
 */

import type { PullRequestRead } from "./pullRequestReads";

export interface KnownPullRequests {
  /** The checkout the text speaks about; carried to the hover card and the click. */
  readonly repoPath: string;
  readonly host: string;
  readonly owner: string;
  readonly repo: string;
  /** Number to its address on GitHub. */
  readonly urls: ReadonlyMap<number, string>;
}

export interface PullRequestRef {
  readonly start: number;
  readonly end: number;
  readonly number: number;
  readonly url: string;
}

/** Text scanned per call; the rest is left as it is. */
export const MAX_REF_SCAN_LENGTH = 64 * 1024;
/** References decorated per text. */
export const MAX_REFS = 200;

export function knownPullRequests(repoPath: string, read: PullRequestRead | null | undefined): KnownPullRequests | null {
  if (!repoPath || !read || !read.owner || !read.repo) return null;
  return {
    repoPath,
    host: read.host || "github.com",
    owner: read.owner,
    repo: read.repo,
    urls: new Map(read.prs.map((pr) => [pr.number, pr.url])),
  };
}

/** Changes only when what would be decorated does, not on every refresh of ages and checks. */
export function knownSignature(known: KnownPullRequests | null): string {
  if (!known) return "";
  const numbers = [...known.urls.keys()].sort((a, b) => a - b).join(",");
  return `${known.repoPath}|${known.host}/${known.owner}/${known.repo}|${numbers}`;
}

/** The pull request an address names, when it is one of this repository's. */
export function pullRequestFromUrl(raw: string, known: KnownPullRequests): number | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.username || url.password) return null;
  if (url.host.toLowerCase() !== known.host.toLowerCase()) return null;
  const [owner, repo, kind, number, ...rest] = url.pathname.split("/").slice(1);
  // Its files, a commit or one comment is a place of its own, which only GitHub opens.
  if (rest.some(Boolean) || url.hash) return null;
  if (kind !== "pull" || !sameSlug(`${owner}/${repo}`, known)) return null;
  return parsePullRequestNumber(number);
}

/** A whole positive number of at most nine digits, or null. */
export function parsePullRequestNumber(raw: string | null | undefined): number | null {
  return raw && /^[1-9]\d{0,8}$/.test(raw) ? Number(raw) : null;
}

function sameSlug(slug: string, known: KnownPullRequests): boolean {
  return slug.toLowerCase() === `${known.owner}/${known.repo}`.toLowerCase();
}

// One pass, addresses first, so the `#fragment` of an address is never read as a number.
const REFERENCE =
  /(https:\/\/[^\s<>"'`()[\]{}]+)|(?<![\w/&#.-])(?:([A-Za-z0-9][A-Za-z0-9-]*\/[A-Za-z0-9._-]+))?#([1-9]\d{0,8})(?![\w-])/g;

export function findPullRequestRefs(text: string, known: KnownPullRequests | null): PullRequestRef[] {
  if (!known || !text) return [];
  const scanned = text.length > MAX_REF_SCAN_LENGTH ? text.slice(0, MAX_REF_SCAN_LENGTH) : text;
  const refs: PullRequestRef[] = [];
  for (const match of scanned.matchAll(REFERENCE)) {
    if (refs.length >= MAX_REFS) break;
    const [whole, address, slug, digits] = match;
    // One that reaches the cut may go on past it: `#12` of `#1234`.
    if (scanned !== text && match.index + whole.length === scanned.length) break;
    if (address) {
      // Sentence punctuation after an address is the sentence's.
      const trimmed = address.replace(/[.,;:!?]+$/, "");
      const number = pullRequestFromUrl(trimmed, known);
      if (number === null) continue;
      // Built from the read and the number: what somebody typed never becomes a link's target.
      const url = `https://${known.host}/${known.owner}/${known.repo}/pull/${number}`;
      refs.push({ start: match.index, end: match.index + trimmed.length, number, url });
      continue;
    }
    if (slug && !sameSlug(slug, known)) continue;
    const number = Number(digits);
    const url = known.urls.get(number);
    if (!url) continue;
    refs.push({ start: match.index, end: match.index + whole.length, number, url });
  }
  return refs;
}

export type RefSegment =
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "ref"; readonly text: string; readonly number: number; readonly url: string };

/** The text cut at its references, in order; joining the segments gives the text back. */
export function segmentPullRequestRefs(text: string, known: KnownPullRequests | null): RefSegment[] {
  const segments: RefSegment[] = [];
  let at = 0;
  for (const ref of findPullRequestRefs(text, known)) {
    if (ref.start > at) segments.push({ kind: "text", text: text.slice(at, ref.start) });
    segments.push({ kind: "ref", text: text.slice(ref.start, ref.end), number: ref.number, url: ref.url });
    at = ref.end;
  }
  if (at < text.length) segments.push({ kind: "text", text: text.slice(at) });
  return segments;
}
