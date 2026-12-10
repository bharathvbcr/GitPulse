/**
 * Which live session a reference or a block of code goes to, and what the
 * sender is told about it.
 *
 * One rule, used twice. The terminal panel applies it at the moment of sending
 * (over its own tabs, asking each session whether it is live) and a file viewer
 * applies it to draw the Send button's label (over the candidates the panel
 * last published). Two copies of a rule drift, and the label would then name a
 * session the text did not go to.
 *
 * The rule, in order: the session the person picked for this repository, if it
 * is still live; else a live session in the file's own checkout, an agent
 * before a shell and a visible one before a hidden one; else the same ranking
 * over every checkout. A reference sent to an agent working in another
 * worktree names a file that may not exist there, so the checkout leads.
 *
 * In memory only: nothing here is persisted, and a restart forgets every
 * choice, which is right because the sessions it named are gone too.
 */

import { get, writable } from "svelte/store";
import { displayName, isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { isPromptLauncher } from "./launchRequests";
import type { TabKind } from "./tabs";

export type RecipientKind = "terminal" | "mavi";

export interface RecipientCandidate {
  /** The terminal tab id or Mavi thread recipient id. */
  id: string;
  /** Target runtime kind; defaults to `"terminal"` when omitted. */
  kind?: RecipientKind;
  /** The terminal tab launcher, or `"mavi"` for a Mavi conversation thread. */
  launcher: TabKind | "mavi";
  /** The checkout (worktree path) the session or thread runs in. */
  checkout: string;
  /** The session or thread is running: not exited, not errored, not ended. */
  live: boolean;
  /** The session's pane or Mavi thread is on screen. */
  visible: boolean;
  /** For Mavi threads: whether this thread is currently active/focused. */
  active?: boolean;
  /** For Mavi threads: the underlying `ThreadRecord.key`. */
  threadKey?: string;
  /** The tab's or thread's own title, to tell two sessions of one kind in one checkout apart. */
  name?: string;
}

export interface RecipientPickOptions {
  checkout: string | null;
  stickyId?: string | null;
  /**
   * When true, raw shell tabs are excluded from automatic fallback selection
   * (they are still honoured if explicitly chosen via `stickyId`).
   */
  excludeShellFallback?: boolean;
  /** Optional kind filter (defaults to accepting both `"mavi"` and `"terminal"`). */
  kinds?: readonly RecipientKind[];
}

export function recipientKindOf(candidate: RecipientCandidate): RecipientKind {
  return candidate.kind ?? (candidate.launcher === "mavi" ? "mavi" : "terminal");
}

export function isRawShellRecipient(candidate: RecipientCandidate): boolean {
  return recipientKindOf(candidate) === "terminal" && !isPromptLauncher(candidate.launcher);
}

/** Sessions or Mavi threads text can be routed to: not a browser, not a file pane. */
export function eligibleRecipients(
  candidates: readonly RecipientCandidate[],
  options?: { kinds?: readonly RecipientKind[] },
): RecipientCandidate[] {
  const allowedKinds = options?.kinds;
  return candidates.filter((c) => {
    if (!c.live) return false;
    const kind = recipientKindOf(c);
    if (allowedKinds && !allowedKinds.includes(kind)) return false;
    if (kind === "mavi") return true;
    return c.launcher !== "browser" && c.launcher !== "file";
  });
}

/**
 * The session or Mavi thread to send to, or null when none is eligible.
 * `stickyId` is the person's earlier pick; it is honoured only while that
 * recipient is still eligible, so a session that ended hands the choice back
 * to the rule.
 *
 * Automatic ranking within the same checkout (then across other checkouts):
 * active Mavi thread > live Mavi thread > live terminal agent tab > raw shell,
 * with visible panes preferred within each tier.
 */
export function pickRecipient(
  candidates: readonly RecipientCandidate[],
  options: RecipientPickOptions,
): RecipientCandidate | null {
  const eligible = eligibleRecipients(candidates, { kinds: options.kinds });
  const sticky = options.stickyId ? eligible.find((c) => c.id === options.stickyId) : undefined;
  if (sticky) return sticky;
  const pool = options.excludeShellFallback
    ? eligible.filter((c) => !isRawShellRecipient(c))
    : eligible;
  const here = (c: RecipientCandidate) =>
    options.checkout !== null && sameRepo(c.checkout, options.checkout, { caseInsensitive: isCaseInsensitiveFs() });
  const tier = (c: RecipientCandidate) => {
    if (recipientKindOf(c) === "mavi") return c.active ? 0 : 2;
    return isPromptLauncher(c.launcher) ? 4 : 8;
  };
  const rank = (c: RecipientCandidate) =>
    (here(c) ? 0 : 16) + tier(c) + (c.visible ? 0 : 1);
  // Array.prototype.sort is stable: equal ranks keep input order.
  return [...pool].sort((a, b) => rank(a) - rank(b))[0] ?? null;
}

/** "claude · feature-x": the session and the checkout it works in. */
export function recipientLabel(candidate: RecipientCandidate): string {
  return `${candidate.launcher} · ${displayName(candidate.checkout)}`;
}

/** A picker row: the label, and the tab's title where that tells apart two sessions that would read alike. */
export function recipientOptionLabel(candidate: RecipientCandidate): string {
  return candidate.name ? `${recipientLabel(candidate)} (${candidate.name})` : recipientLabel(candidate);
}

/** What a viewer shows for a repository: the session text will go to, and every one it could go to. */
export interface RecipientView {
  chosen: RecipientCandidate | null;
  /** Every eligible session, in tab order; the picker lists these when there is more than one. */
  options: RecipientCandidate[];
}

export function recipientView(
  candidates: readonly RecipientCandidate[],
  options: { checkout: string | null; stickyId?: string | null },
): RecipientView {
  return { chosen: pickRecipient(candidates, options), options: eligibleRecipients(candidates) };
}

/** The candidates each open terminal panel last published, by repository path. */
export const recipientDirectory = writable<Readonly<Record<string, readonly RecipientCandidate[]>>>({});
/** The session the person picked, by repository path. */
export const recipientChoice = writable<Readonly<Record<string, string>>>({});

/** Published by the panel whenever its tabs or their liveness change. */
export function publishRecipients(repoPath: string, candidates: readonly RecipientCandidate[]): void {
  recipientDirectory.update((all) => ({ ...all, [repoPath]: candidates }));
  // A pick that is no longer eligible is dropped, so it cannot revive if the id is ever reused.
  const sticky = get(recipientChoice)[repoPath];
  if (sticky && !eligibleRecipients(candidates).some((c) => c.id === sticky)) chooseRecipient(repoPath, null);
}

/** The panel for `repoPath` is gone: its sessions can no longer be sent to. */
export function forgetRecipients(repoPath: string): void {
  recipientDirectory.update(({ [repoPath]: _gone, ...rest }) => rest);
  chooseRecipient(repoPath, null);
}

/** Remember the person's pick for `repoPath`, or forget it with null. */
export function chooseRecipient(repoPath: string, id: string | null): void {
  recipientChoice.update(({ [repoPath]: _old, ...rest }) => (id ? { ...rest, [repoPath]: id } : rest));
}
