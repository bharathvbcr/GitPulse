// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The stash stack, as the UI sees it.
 *
 * The safety property this model exists to preserve: **a stash action must
 * carry the object id the user was actually looking at.** `git stash drop`
 * only accepts `stash@{n}`, and that index shifts whenever anything else
 * pushes or drops — another worktree, another client, an agent. Sending the
 * index alone means a stale list silently destroys someone else's work.
 *
 * So every action here is addressed by `(index, oid)` and the backend refuses
 * the pair if the index no longer holds that object. The UI's job is simply to
 * never separate the two.
 */

import { ipcErrorKind } from "../ipc/invoke";

/** Mirrors the Rust `StashEntry`; snake_case like every other wire type. */
export interface StashEntry {
  index: number;
  selector: string;
  oid: string;
  subject: string;
  message: string;
  branch: string | null;
  timestamp: number;
}

export interface StashList {
  entries: StashEntry[];
  truncated: boolean;
}

export interface StashSaveOptions {
  include_untracked: boolean;
  keep_index: boolean;
  /** Stash only these repository-relative paths; omitted or empty stashes everything. */
  paths?: string[];
  /** Stash what is staged and nothing else; goes with none of the other options. */
  staged_only?: boolean;
}

/** A stack can legally contain the same object more than once. */
export function stashEntryKey(entry: StashEntry): string {
  return `${entry.index}:${entry.oid}`;
}

/** Refuse malformed IPC rather than turning an unavailable stack into empty. */
export function parseStashList(value: unknown): StashList {
  if (!value || typeof value !== "object" || !("entries" in value) || !Array.isArray(value.entries)
      || value.entries.length > 500 || !("truncated" in value) || typeof value.truncated !== "boolean") {
    throw new Error("Invalid stash listing");
  }
  const indices = new Set<number>();
  const entries = value.entries.map((entry: unknown): StashEntry => {
    if (!entry || typeof entry !== "object"
        || !("index" in entry) || typeof entry.index !== "number" || !Number.isSafeInteger(entry.index) || entry.index < 0
        || !("selector" in entry) || entry.selector !== `stash@{${entry.index}}`
        || !("oid" in entry) || typeof entry.oid !== "string" || !/^[a-f0-9]{4,64}$/i.test(entry.oid)
        || !("subject" in entry) || typeof entry.subject !== "string"
        || !("message" in entry) || typeof entry.message !== "string"
        || !("branch" in entry) || (entry.branch !== null && typeof entry.branch !== "string")
        || !("timestamp" in entry) || typeof entry.timestamp !== "number" || !Number.isSafeInteger(entry.timestamp)
        || indices.has(entry.index)) throw new Error("Invalid stash entry");
    indices.add(entry.index);
    return { index: entry.index, selector: entry.selector, oid: entry.oid, subject: entry.subject,
      message: entry.message, branch: entry.branch, timestamp: entry.timestamp };
  });
  return { entries, truncated: value.truncated };
}

/** Mirrors the Rust `StashAction` under `rename_all = "lowercase"`. */
export type StashAction = "apply" | "pop" | "drop" | "branch";

/** What `cmd_stash_action` takes besides the entry. */
export interface StashActionOptions {
  /** For apply and pop: staged changes come back staged. */
  restoreIndex?: boolean;
  /** The branch that `branch` makes. */
  branchName?: string;
}

/** The actions that need nothing but the entry; `branch` also needs a name. */
export const STASH_ACTIONS: readonly StashAction[] = ["apply", "pop", "drop"];

/** Button text. Named so each control stands alone out of context. */
export function stashActionLabel(action: StashAction): string {
  switch (action) {
    case "apply":
      return "Apply";
    case "pop":
      return "Apply & remove";
    case "drop":
      return "Delete";
    case "branch":
      return "Create branch";
  }
}

/**
 * What the action does, in consequences rather than mechanism.
 *
 * "Pop" means nothing to someone who has not used git from a terminal, and
 * the difference between apply and pop is exactly the thing a new user gets
 * wrong — so the wording leads with whether the entry survives.
 */
export function stashActionConsequence(action: StashAction): string {
  switch (action) {
    case "apply":
      return "Restores these changes into your working tree and keeps the stash entry.";
    case "pop":
      return "Restores these changes into your working tree and removes the stash entry.";
    case "drop":
      return "Deletes this stash entry without restoring anything. The changes it holds are not recoverable from Waylode.";
    case "branch":
      return "Creates and checks out a branch at the commit this stash was made on, restores the changes there and removes the stash entry. Use it when the changes no longer apply here.";
  }
}

/**
 * True for actions that can lose work and therefore need confirming.
 *
 * `drop` destroys the entry outright. `pop` also removes it — and if the
 * restore conflicts, the entry is gone while the changes sit unresolved in the
 * tree, which is the worst of both. `apply` always leaves the entry behind.
 */
export function isDestructiveStashAction(action: StashAction): boolean {
  return action === "drop" || action === "pop";
}

/** One line naming the stash, for a list row. */
export function stashTitle(entry: StashEntry): string {
  const message = entry.message.trim();
  return message.length > 0 ? message : entry.subject.trim() || entry.selector;
}

/**
 * The subtitle: which branch it came from, and the short object id.
 *
 * The object id is shown deliberately — it is the identity the action is
 * addressed by, so a user comparing two similar stashes has the same handle
 * the backend uses.
 */
export function stashSubtitle(entry: StashEntry): string {
  const parts: string[] = [];
  if (entry.branch) parts.push(`on ${entry.branch}`);
  const short = entry.oid.slice(0, 7);
  if (short) parts.push(short);
  return parts.join(" · ");
}

/**
 * Recognizes the backend's stale-stack refusal, so the UI can respond by
 * refreshing rather than by showing a raw error the user cannot act on.
 *
 * Reads the rejection's kind (`stale_stash`, set where the refusal is written:
 * `STALE_STACK_HINT` in src-tauri/src/engine/stash.rs), not its wording, so a
 * reworded or wrapped message cannot change what the panel does.
 */
export function isStaleStackError(cause: unknown): boolean {
  return ipcErrorKind(cause) === "stale_stash";
}
