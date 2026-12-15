import { invoke } from "../ipc/invoke";
import { askChoice, askConfirm } from "../stores/modalStore";
import type { InvokeFn } from "../stores/graphStore";
import type { FolderPreview } from "./trustedFolders";
import { announceTrustGranted } from "./trustExtension";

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
export type AlwaysAskReason = "revoked" | "cloned";

export interface TrustPreview {
  path: string;
  git_dir: string;
  common_dir: string;
  identity: string;
  scope: TrustScope;
  /** The repository requires an explicit approval: neither "inert" nor a trusted folder admits it until it is trusted again. */
  always_ask?: boolean;
  /** Why "always ask" was recorded: either the person revoked trust or the repository was freshly cloned. */
  always_ask_reason?: AlwaysAskReason;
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
 * What revoking trust does to a repository, said for the scope it is in.
 *
 * Revoking records "always ask", which outranks everything else: a trusted
 * folder no longer covers the repository, an inert Git setup no longer admits
 * it, and Git and Waylode's read tools stop too, until the person trusts it
 * again. Saying "blocks new Waylode operations" for a repository whose trust
 * came from a folder or from having nothing to run understated all of that.
 */
export function revokeCopy(preview: TrustPreview): { message: string; alreadyAsking: boolean } {
  const tail = " Already-running terminals and agent tasks retain their permissions; stop them separately if needed.";
  const stops = "Git and Waylode's read tools stop working in it too, and only an explicit Trust ends that.";
  if (preview.scope === "none" && preview.always_ask) {
    if (preview.always_ask_reason === "cloned") {
      return {
        alreadyAsking: true,
        message: `${preview.path}\n\nThis freshly cloned repository is already set to ask every time until you trust it explicitly. Close this tab?`,
      };
    }
    return {
      alreadyAsking: true,
      message: `${preview.path}\n\nYou already revoked trust for this repository, so Waylode asks every time and nothing more is recorded. Close this tab?`,
    };
  }
  if (preview.scope === "folder") {
    return {
      alreadyAsking: false,
      message: `${preview.path}\n\nThis repository is covered by a trusted folder. Revoking records "always ask" for it: the folder no longer covers it, and ${stops} Other repositories in the folder are not affected. This closes the tab.${tail}`,
    };
  }
  if (preview.scope === "inert") {
    return {
      alreadyAsking: false,
      message: `${preview.path}\n\nWaylode opens this repository without asking because nothing in its Git setup runs code. Revoking records "always ask" for it: that automatic allowance ends, and ${stops} This closes the tab.${tail}`,
    };
  }
  if (preview.scope === "none") {
    return {
      alreadyAsking: false,
      message: `${preview.path}\n\nThis repository is not approved. Revoking records "always ask" for it, so neither a trusted folder nor an inert Git setup admits it until you trust it explicitly. This closes the tab.${tail}`,
    };
  }
  return {
    alreadyAsking: false,
    message: `${preview.path}\n\nThis closes the tab and blocks new Waylode operations. Trust was granted to the repository, so this revokes it for every worktree of it, not only this checkout: any other tab open on the same repository stays open but stops working until it is trusted again. ${stops}${tail}`,
  };
}

/** The longest reason a prompt shows. The reason is derived from repository config, which a stranger wrote. */
const REASON_MAX = 120;

/**
 * Text that came from a repository's own files, made fit to show in a dialog:
 * control, escape and bidirectional-override characters become spaces, runs of
 * white space collapse, and the length is bounded. Rendered as plain text by
 * the dialog, never as markup.
 */
export function plainReason(text: string): string {
  let out = "";
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    const control = code < 0x20 || (code >= 0x7f && code <= 0x9f);
    const bidi = (code >= 0x202a && code <= 0x202e) || (code >= 0x2066 && code <= 0x2069) || code === 0x200e || code === 0x200f || code === 0x061c;
    // Zero-width characters draw nothing, so they can hide a difference in a path or reason.
    const invisible = code >= 0x200b && code <= 0x200d;
    out += control || bidi || invisible ? " " : ch;
  }
  const clean = out.replace(/\s+/g, " ").trim().replace(/\.+$/, "");
  const chars = Array.from(clean);
  return chars.length > REASON_MAX ? `${chars.slice(0, REASON_MAX - 1).join("")}\u2026` : clean;
}

/**
 * Why a repository with no approval and no automatic admission is being asked
 * about, for the line above the dialog's question. Empty when there is nothing
 * to add.
 */
export function whyNotAutomatic(preview: TrustPreview): string {
  if (preview.scope !== "none") return "";
  if (preview.always_ask) {
    if (preview.always_ask_reason === "cloned") {
      return "This repository was freshly cloned, so Waylode asks for explicit trust before running hooks, tools, or agents — even inside a trusted folder.\n\n";
    }
    return "You revoked trust for this repository earlier, so Waylode asks every time until you trust it again. A trusted folder or an inert Git setup does not admit it.\n\n";
  }
  const reason = preview.not_inert ? plainReason(preview.not_inert) : "";
  return reason ? `Not allowed automatically: ${reason}.\n\n` : "";
}

function dirname(path: string): string | null {
  const trimmed = path.replace(/[\\/]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return cut > 0 ? trimmed.slice(0, cut) : null;
}

function basename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  return trimmed.slice(Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\")) + 1);
}

/**
 * The folder the repository itself sits in: the parent of its own directory,
 * read from the common Git directory so a linked worktree offers its
 * repository's parent, not its own.
 */
export function parentFolderOf(preview: TrustPreview): string | null {
  if (typeof preview.common_dir !== "string" || !preview.common_dir) return null;
  const common = preview.common_dir.replace(/[\\/]+$/, "");
  const repoDir = basename(common) === ".git" ? dirname(common) : common;
  const parent = repoDir ? dirname(repoDir) : null;
  // Not a folder a person keeps repositories in: a bare drive ("C:" is
  // drive-relative), or somewhere inside a Git directory (a submodule's
  // `<super>/.git/modules/<name>` would offer `<super>/.git/modules`).
  if (!parent || /^[A-Za-z]:$/.test(parent) || parent.split(/[\\/]/).includes(".git")) return null;
  return parent;
}

/**
 * The parent folder as the backend would trust it, when it may be offered:
 * the backend refuses nothing about it and it is not trusted yet. Anything
 * else, including an inspection that could not run, offers nothing; a choice
 * the backend would refuse is not shown.
 */
async function folderOffer(preview: TrustPreview, invokeFn: InvokeFn): Promise<FolderPreview | null> {
  const parent = parentFolderOf(preview);
  if (!parent) return null;
  try {
    const folder = await invokeFn<FolderPreview | undefined>("cmd_inspect_trusted_folder", { path: parent });
    return folder && !folder.refused && !folder.trusted ? folder : null;
  } catch {
    return null;
  }
}

/**
 * Ensure the approval covering `path` reaches what the caller needs.
 *
 * Returns the canonical path when the checkout may be operated on, and null
 * only when it may not. Declining an *extension* returns the path: the
 * checkout was already admitted, and turning a declined upgrade into a failed
 * open would punish the person for being asked.
 *
 * A first approval may also be given to the folder the repository sits in, when
 * the backend allows that folder: the person then answers once for every
 * repository in it. The grant itself stays the backend's native confirmation.
 */
export async function requestRepositoryTrust(
  path: string,
  confirmLabel: string,
  invokeFn: InvokeFn = invoke,
  mode: { offerExtension?: boolean } = {},
): Promise<string | null> {
  const preview = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath: path });
  // Every caller asks because something that runs the repository's own code was
  // refused, so an inert repository, which Git already reads, still gets the
  // question. Only an approval ends it. A caller that is only starting a
  // session (`offerExtension: false`) is satisfied by any approval that covers
  // this checkout: the extension to sibling worktrees is a separate decision
  // the sidebar banner offers, and a launch must not wait on it.
  if (isFullyTrusted(preview) && (mode.offerExtension === false || !needsExtension(preview))) return preview.path;

  const extending = needsExtension(preview);
  const folder = extending || preview.always_ask ? null : await folderOffer(preview, invokeFn);
  const options = {
    title: extending ? "Extend trust to this repository's worktrees?" : "Trust this repository?",
    message: extending
      ? extensionMessage(preview)
      : `${preview.path}\n\n${whyNotAutomatic(preview)}${preview.scope === "inert" ? `${INERT_NOTICE} Git and Waylode's read tools already work here. What you are asked about is the rest: scripts, installs, agents and terminals started in it run the repository's own code with your account's permissions.\n\n` : ""}Opening or operating on this checkout can run Git hooks, helpers, and the repository's own tools with your account's permissions, including code in its submodules. Trust it only if you trust its source and contents. This decision also allows Waylode's MCP tools to read this checkout.\n\n${scopeOf(preview)}${folder ? `\n\nOr trust the folder ${folder.path} instead: every repository in it, including ones added later, is then trusted. Only do that if you trust everyone who can put a repository there.` : ""}`,
    confirmLabel: extending ? "Extend Trust" : confirmLabel,
    cancelLabel: extending ? "Not Now" : "Cancel",
  };

  if (folder) {
    const choice = await askChoice({ ...options, alternateLabel: `Trust ${basename(folder.path) || "folder"}` });
    if (choice === null) return null;
    if (choice === "alternate") {
      const granted = await invokeFn<boolean>("cmd_grant_trusted_folder", { path: folder.path, expectedIdentity: folder.identity });
      if (granted === false) return null;
      // The folder is a different decision from the repository's, so it is read
      // back rather than assumed: only an approval that now covers this checkout
      // lets the caller go on.
      const after = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath: path });
      if (!isFullyTrusted(after)) return null;
      announceTrustGranted(after.path);
      return after.path;
    }
  } else if (!(await askConfirm(options))) {
    return extending ? preview.path : null;
  }
  await invokeFn("cmd_grant_repository_trust", { repoPath: preview.path, expectedIdentity: preview.identity });
  announceTrustGranted(preview.path);
  return preview.path;
}
