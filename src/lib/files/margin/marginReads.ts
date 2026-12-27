// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The two reads behind the margin: the version the text is compared with, and
 * who last changed each line. Every answer says what it is, so a read that
 * failed never looks like a file without changes.
 */

import { invoke } from "../../ipc/invoke";
import { formatError } from "../../ui/formatError";
import { withoutTrailingPeriod } from "../../format";
import { isUntrackedStatusCode } from "../fileStatus";
import type { CommitDetails } from "../../stores/graphStore";
import { getFileHistory } from "../history/client";
import type { BlameLine, FileBlob } from "../types";
import { MAX_DIFF_LINES } from "./lineDiff";

/** `note` is why there is nothing to draw, in words for the margin's menu; `failed` when asking again may help. */
export type Answer<T> = { value: T; note: null; failed?: undefined } | { value: null; note: string; failed?: boolean };

/** One committed version of a file. */
export interface VersionAt {
  repo: string;
  revision: string;
  path: string;
}

export type Plan =
  | { kind: "read"; at: VersionAt }
  /** There was no earlier version: every line is new. */
  | { kind: "empty" }
  | { kind: "none"; note: string };

export interface MarginSubject {
  repo: string | null;
  path: string;
  /** Set when the text is the file as of this commit; null for the working file. */
  revision: string | null;
  previousRevision?: string | null;
  previousPath?: string | null;
  /** The file's row in Git's status, when it has one. */
  status?: { status_code: string; old_path?: string | null } | null;
}

const NO_REPOSITORY = "There is no repository to compare this file with.";
const NOT_COMMITTED = "This file isn't in a commit yet, so every line is new.";
export const NOTE_TOO_LARGE = `This file is over ${MAX_DIFF_LINES.toLocaleString("en-US")} lines, too long to mark.`;

/** The committed version the working file came from, or why there is none. */
function committed({ repo, path, status }: MarginSubject): Plan {
  if (!repo) return { kind: "none", note: NO_REPOSITORY };
  const code = status?.status_code ?? "";
  if (isUntrackedStatusCode(code) || code.startsWith("A")) return { kind: "none", note: NOT_COMMITTED };
  // A staged rename has no HEAD entry under its new name.
  return { kind: "read", at: { repo, revision: "HEAD", path: status?.old_path || path } };
}

/** What the change marks compare with. */
export function comparePlan(subject: MarginSubject): Plan {
  const { repo, path, revision, previousRevision, previousPath } = subject;
  if (revision === null) return committed(subject);
  if (!repo) return { kind: "none", note: NO_REPOSITORY };
  if (previousRevision === undefined) return { kind: "none", note: "The version before this one isn't known." };
  if (previousRevision === null) return { kind: "empty" };
  return { kind: "read", at: { repo, revision: previousRevision, path: previousPath || path } };
}

/**
 * Where blame is read. For the working file that is HEAD and not the disk:
 * the text on screen is lined up with it line by line, so blame stays right
 * while the text changes and is read again only when HEAD moves.
 */
export function blamePlan(subject: MarginSubject): Plan {
  const { repo, path, revision } = subject;
  if (revision === null) return committed(subject);
  return repo ? { kind: "read", at: { repo, revision, path } } : { kind: "none", note: NO_REPOSITORY };
}

const none = (note: string) => ({ value: null, note });

/**
 * True when Git's history says HEAD has no such file: an ignored file, or one
 * staged for the first time under a status not read yet. The failed read does
 * not say so in a form to branch on, so the history is asked instead of the
 * error's wording. When it can't answer either, the first failure stands.
 */
async function isNotInHead({ repo, revision, path }: VersionAt): Promise<boolean> {
  if (revision !== "HEAD") return false;
  try {
    const { entries, shallow } = await getFileHistory(repo, path, { limit: 1 });
    return entries.length > 0 ? entries[0].change === "deleted" : shallow !== true;
  } catch {
    return false;
  }
}

async function failure(cause: unknown, at: VersionAt, what: string) {
  if (await isNotInHead(at)) return none(NOT_COMMITTED);
  return { ...none(`Couldn't read ${what}: ${withoutTrailingPeriod(formatError(cause))}.`), failed: true };
}

export async function readVersion(at: VersionAt): Promise<Answer<readonly string[]>> {
  const { repo, revision, path } = at;
  let blob: FileBlob;
  try {
    blob = await invoke<FileBlob>("cmd_get_file_blob", {
      repoPath: repo,
      filePath: path,
      commitId: revision,
      withDigest: false,
    });
  } catch (error: unknown) {
    return failure(error, at, "the committed version");
  }
  if (blob.is_binary || typeof blob.text !== "string") return none("The committed version isn't text, so changes can't be marked.");
  const lines = blob.text.split("\n");
  return lines.length > MAX_DIFF_LINES ? none(NOTE_TOO_LARGE) : { value: lines, note: null };
}

export async function readBlame(at: VersionAt): Promise<Answer<readonly BlameLine[]>> {
  const { repo, revision, path } = at;
  try {
    const lines = await invoke<BlameLine[]>("cmd_get_file_blame", { repoPath: repo, filePath: path, revision });
    return lines.length > MAX_DIFF_LINES ? none(NOTE_TOO_LARGE) : { value: lines, note: null };
  } catch (error: unknown) {
    return failure(error, at, "who changed these lines");
  }
}

export interface LatestRead<A> {
  /** Reads `asked`, or remembers it while another read is on its way. */
  ask(asked: A): void;
  /** Drops what is waiting and any answer still on its way. */
  cancel(): void;
}

/**
 * One read at a time, and only the newest question answered. Stepping quickly
 * through files must not start a `git blame` for each, and an answer for the
 * file before must not land on this one.
 */
export function latestRead<A, R>(read: (asked: A) => Promise<R>, apply: (answer: R) => void): LatestRead<A> {
  let running = false;
  let live: object | null = null;
  let waiting: { asked: A } | null = null;
  const run = (asked: A) => {
    const token = {};
    live = token;
    running = true;
    void read(asked)
      .then((answer) => {
        if (live === token) apply(answer);
      })
      .finally(() => {
        running = false;
        const next = waiting;
        waiting = null;
        if (next) run(next.asked);
      });
  };
  return {
    ask(asked) {
      if (!running) return run(asked);
      live = null;
      waiting = { asked };
    },
    cancel() {
      live = null;
      waiting = null;
    },
  };
}

/** How long marks may trail the text in a long file. */
export const PACE_MS = 200;
/** Files up to this many lines are lined up on every change; it takes well under a frame. */
export const IMMEDIATE_LINES = 2_000;

/**
 * Runs the newest `work`: at once for a short file, else at most once per
 * `PACE_MS` however fast someone types, and always once after the last key.
 */
export function createPacer(delay = PACE_MS): { run(size: number, work: () => void): void; cancel(): void } {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let latest: (() => void) | null = null;
  const cancel = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    latest = null;
  };
  return {
    cancel,
    run(size, work) {
      if (size <= IMMEDIATE_LINES) {
        cancel();
        work();
        return;
      }
      latest = work;
      timer ??= setTimeout(() => {
        timer = null;
        const due = latest;
        latest = null;
        due?.();
      }, delay);
    },
  };
}

const MAX_REMEMBERED_SUMMARIES = 200;
const summaries = new Map<string, string>();

/** A commit's first line. Blame does not carry it, and a commit never changes, so it is read once. */
export async function readCommitSummary(repo: string, commitId: string): Promise<Answer<string>> {
  const key = `${repo}\0${commitId}`;
  const known = summaries.get(key);
  if (known !== undefined) return { value: known, note: null };
  try {
    const { summary } = await invoke<CommitDetails>("cmd_get_commit_details", { repoPath: repo, commitId });
    if (summaries.size >= MAX_REMEMBERED_SUMMARIES) summaries.delete(summaries.keys().next().value as string);
    summaries.set(key, summary);
    return { value: summary, note: null };
  } catch (error: unknown) {
    return none(`Couldn't read the commit message: ${withoutTrailingPeriod(formatError(error))}.`);
  }
}
