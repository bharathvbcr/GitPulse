// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which pull request a commit speaks about: the one it is the head of, or the
 * one its subject names.
 *
 * Only the two subjects GitHub itself writes are read: "Merge pull request
 * #12 from owner/branch", and the "(#12)" a squash merge puts at the end. The
 * second is also how people cite an issue, and a merged pull request is not in
 * the open list, so a number the last read does not hold is offered as a
 * number to open and never described as a pull request's state.
 */

import { ciFact } from "./prPresentation";
import { pullRequestForCommit } from "./pullRequestMatch";
import { lookupPullRequest, type PullRequestRead } from "./pullRequestReads";
import type { PullRequestInfo } from "./types";

export interface CommitPullRequest {
  readonly number: number;
  /** Its details, when the last read lists it. */
  readonly pr: PullRequestInfo | null;
  /** True when this commit is the pull request's head. */
  readonly isHead: boolean;
  /** Its address, when it is known without guessing the repository. */
  readonly url?: string;
}

const MERGE_SUBJECT = /^Merge pull request #([1-9]\d{0,8}) from \S/;
const SQUASH_SUBJECT = /\(#([1-9]\d{0,8})\)\s*$/;

/** The number a commit subject names, or null. */
export function pullRequestNumberInSubject(subject: string): number | null {
  // Only the first line: a "(#12)" ending the body is prose.
  const line = subject.split("\n", 1)[0];
  const digits = MERGE_SUBJECT.exec(line)?.[1] ?? SQUASH_SUBJECT.exec(line)?.[1];
  return digits ? Number(digits) : null;
}

export function commitPullRequest(
  read: PullRequestRead | null | undefined,
  sha: string,
  subject: string,
): CommitPullRequest | null {
  const head = read ? pullRequestForCommit(read.prs, sha) : null;
  if (head) return { number: head.number, pr: head, isHead: true, url: head.url };
  const number = pullRequestNumberInSubject(subject);
  if (number === null) return null;
  const listed = lookupPullRequest(read, number);
  if (listed.kind === "found") return { number, pr: listed.pr, isHead: false, url: listed.pr.url };
  const url =
    read?.owner && read.repo ? `https://${read.host || "github.com"}/${read.owner}/${read.repo}/pull/${number}` : undefined;
  return { number, pr: null, isHead: false, url };
}

/** The button's hover text for a number whose details are not at hand. */
export function unlistedPullRequestTitle(ref: CommitPullRequest, read: PullRequestRead | null | undefined): string {
  return read
    ? `Open #${ref.number}. Its details aren't loaded: the last read of open pull requests doesn't list it.`
    : `Open #${ref.number}. Its details aren't loaded: this repository's pull requests haven't been read yet.`;
}

/** One line for the commit cards, which nothing can click. */
export function commitPullRequestLine(ref: CommitPullRequest): string {
  if (!ref.pr) return `Subject names #${ref.number}. Its details aren't loaded.`;
  const checks = ciFact(ref.pr.ci_status).label.toLowerCase();
  return `${ref.isHead ? "Head of" : "Names"} pull request #${ref.number}: ${ref.pr.title} (${checks})`;
}
