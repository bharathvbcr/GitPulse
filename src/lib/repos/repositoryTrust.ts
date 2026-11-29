import { invoke } from "../ipc/invoke";
import { askConfirm } from "../stores/modalStore";
import type { InvokeFn } from "../stores/graphStore";

// How far the stored approval reaches. Mirrors `repository_trust::TrustScope`.
//
// "checkout" is an approval recorded before the repository became the unit of
// trust. It still admits the one checkout it named — nothing is re-prompted
// for, nothing is widened by reading it — but it reaches none of that
// repository's worktrees, and only the human can extend it.
//
// "inert" is no approval at all: the repository's own Git files name no program
// to run, so Git and Waylode's read tools work there with nothing asked. It
// reaches no script, install, agent or terminal, which still need the person.
//
// "folder" reaches what "repository" does, by way of a trusted folder the
// repository's Git directory sits in.
export type TrustScope = "none" | "inert" | "checkout" | "repository" | "folder";

export interface TrustPreview {
  path: string;
  git_dir: string;
  common_dir: string;
  identity: string;
  scope: TrustScope;
  /** The person revoked this repository: neither "inert" nor a trusted folder admits it until it is trusted again. */
  always_ask?: boolean;
  /** Why the repository is not "inert", naming the first thing in its Git setup that could run a program. */
  not_inert?: string;
  /** Working trees this repository has, counted from its own registry. */
  worktrees: number;
}

/** What an inert repository is told, wherever the app says it is allowed. */
export const INERT_NOTICE = "Allowed automatically: nothing in its Git setup runs code.";

// A linked worktree keeps its own private Git directory under the shared one;
// the checkout the repository lives in has them the same.
export function isLinkedWorktree(preview: TrustPreview): boolean {
  return preview.git_dir !== preview.common_dir;
}

/**
 * Whether Git and Waylode's read tools may run here: any scope but "none".
 *
 * An inert repository answers yes. It is not "trusted": see `isFullyTrusted`.
 *
 * Deliberately not the same question as "is there anything left to ask", which
 * is `needsExtension`. Collapsing the two is what shipped: one boolean meant
 * both, so a repository whose every worktree was refused reported "already
 * trusted" and the offer to fix it was never made.
 */
export function isAdmitted(preview: TrustPreview): boolean {
  return preview.scope !== "none";
}

/**
 * Whether a person's approval covers this checkout: what a script, an install,
 * an agent or a terminal started in it needs. Never true of "inert".
 */
export function isFullyTrusted(preview: TrustPreview): boolean {
  return preview.scope === "checkout" || preview.scope === "repository" || preview.scope === "folder";
}

/**
 * Whether extending this approval would change anything.
 *
 * Only for a pre-repository approval, and only where there is a sibling
 * working tree to cover: on a repository with a single checkout the older
 * record already reaches everything there is, so asking would be a prompt that
 * buys the person nothing. Adding a worktree later brings them here through
 * that worktree's own refusal, which is a moment the question makes sense.
 */
export function needsExtension(preview: TrustPreview): boolean {
  return preview.scope === "checkout" && preview.worktrees > 1;
}

function scopeOf(preview: TrustPreview): string {
  const shared = `They share one configuration, one set of hooks, and one object database, which is what this decision is about.`;
  return isLinkedWorktree(preview)
    ? `This is a linked worktree of the repository at ${preview.common_dir}. Trusting it covers that whole repository — its main checkout and every worktree of it, including ones added later. ${shared}`
    : `This covers the whole repository — this checkout and every linked worktree of it, including ones added later. ${shared}`;
}

// The extension is a narrower decision than a first approval and has to read
// like one: this checkout already runs Git, and what is being asked for is the
// rest of the family. Saying "trust this repository" to someone who did that
// months ago is how the dead end reads from the inside.
function extensionMessage(preview: TrustPreview): string {
  const others = preview.worktrees - 1;
  return (
    `${preview.path}\n\n` +
    `You approved this repository before Waylode covered worktrees, so that approval reaches only this checkout. ` +
    `Its ${others} other working tree${others === 1 ? "" : "s"} cannot be read — worktree comparisons, collision checks, and the fleet view leave ${others === 1 ? "it" : "them"} out and say so.\n\n` +
    `Extending covers this repository and every worktree of it, including ones added later. ` +
    `They share one configuration, one set of hooks, and one object database, which is what this decision is about.`
  );
}

/**
 * Ensure the approval covering `path` reaches what the caller needs.
 *
 * Returns the canonical path when the checkout may be operated on, and null
 * only when it may not. Declining an *extension* returns the path: the
 * checkout was already admitted, and turning a declined upgrade into a failed
 * open would punish the person for being asked.
 */
export async function requestRepositoryTrust(path: string, confirmLabel: string, invokeFn: InvokeFn = invoke): Promise<string | null> {
  const preview = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath: path });
  // Every caller asks because something that runs the repository's own code was
  // refused, so an inert repository, which Git already reads, still gets the
  // question. Only an approval ends it.
  if (isFullyTrusted(preview) && !needsExtension(preview)) return preview.path;

  const extending = needsExtension(preview);
  const approved = await askConfirm({
    title: extending ? "Extend trust to this repository's worktrees?" : "Trust this repository?",
    message: extending
      ? extensionMessage(preview)
      : `${preview.path}\n\n${preview.scope === "inert" ? `${INERT_NOTICE} Git and Waylode's read tools already work here. What you are asked about is the rest: scripts, installs, agents and terminals started in it run the repository's own code with your account's permissions.\n\n` : ""}Opening or operating on this checkout can run Git hooks, helpers, and the repository's own tools with your account's permissions, including code in its submodules. Trust it only if you trust its source and contents. This decision also allows Waylode's MCP tools to read this checkout.\n\n${scopeOf(preview)}`,
    confirmLabel: extending ? "Extend Trust" : confirmLabel,
    cancelLabel: extending ? "Not Now" : "Cancel",
  });
  if (!approved) return extending ? preview.path : null;
  await invokeFn("cmd_grant_repository_trust", { repoPath: preview.path, expectedIdentity: preview.identity });
  return preview.path;
}
