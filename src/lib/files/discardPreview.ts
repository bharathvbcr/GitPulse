// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export interface AgentEditInfo {
  title: string;
  working: boolean;
}

export type DiscardKind = "modified" | "deleted" | "new";

/** One file a discard would take, as `cmd_preview_discard` lists it. */
export interface DiscardFile {
  path: string;
  kind: DiscardKind;
  token: string;
}

/** A changed file a discard does not take, and why. */
export interface LeftFile {
  path: string;
  reason: string;
}

export interface DiscardPlan {
  /** The folder of the checkout the files are in. */
  checkout: string;
  files: DiscardFile[];
  left: LeftFile[];
}

/** What `cmd_discard_changes_batch` did. */
export interface Discarded {
  discarded: number;
  new_files: number;
  stash_message: string;
  /** `null` when more than one new entry could be this one. */
  stash_oid: string | null;
  /** Other files had staged changes, which the entry holds too. */
  holds_staged: boolean;
  /** `null` when Git could not be asked afterwards. */
  remaining: string[] | null;
}

export interface DiscardConfirmDialog {
  title: string;
  message: string;
  confirmLabel: string;
  destructive: true;
}

/** Where the app lists what was discarded, in the words on screen. */
export const STASH_PLACE = 'Work view, "Remotes, submodules and stash", Stash';

/** Left files named in the question; the rest are counted. */
const MAX_NAMED_LEFT = 20;

const files = (count: number, of = "") => `${count} ${of}${count === 1 ? "file" : "files"}`;

/** One line for each file left, up to a bound. */
export function leftLines(left: DiscardPlan["left"]): string[] {
  const lines = left.slice(0, MAX_NAMED_LEFT).map((f) => `• ${f.path}: ${f.reason}`);
  if (left.length > MAX_NAMED_LEFT) lines.push(`…and ${left.length - MAX_NAMED_LEFT} more`);
  return lines;
}

/**
 * The question asked before a discard. Every file it would take is named (the
 * dialog scrolls), the new ones first, as files that will be deleted.
 */
export function formatDiscardConfirm(
  plan: DiscardPlan,
  agentByPath?: ReadonlyMap<string, AgentEditInfo>,
): DiscardConfirmDialog {
  const added = plan.files.filter((f) => f.kind === "new");
  const changed = plan.files.filter((f) => f.kind !== "new");
  const lines = [`In ${plan.checkout}`];

  if (added.length > 0) {
    lines.push("", `${files(added.length, "new ")} will be deleted:`);
    for (const f of added) lines.push(`• ${f.path}`);
  }
  if (changed.length > 0) {
    lines.push(
      "",
      `${files(changed.length, "changed ")} will lose ${changed.length === 1 ? "its" : "their"} unstaged changes:`,
    );
    for (const f of changed) {
      lines.push(f.kind === "deleted" ? `• ${f.path} (deleted, comes back)` : `• ${f.path}`);
    }
  }
  if (plan.left.length > 0) {
    lines.push("", `${files(plan.left.length)} will be left as ${plan.left.length === 1 ? "it is" : "they are"}:`);
    lines.push(...leftLines(plan.left));
  }
  lines.push(
    "",
    `What is discarded is first saved as one stash entry. To bring it back: ${STASH_PLACE}, Apply.`,
    "The entry also records what is staged in other files, so Apply can bring that back too. All checkouts of this repository share one Stash list.",
  );

  if (agentByPath) {
    const editing = new Map<string, number>();
    for (const f of plan.files) {
      const agent = agentByPath.get(f.path);
      if (agent?.working) editing.set(agent.title, (editing.get(agent.title) ?? 0) + 1);
    }
    if (editing.size > 0) {
      const who = [...editing].map(([title, count]) => `"${title}" (${files(count)})`).join(", ");
      lines.push(
        "",
        `Warning: active Manvi ${editing.size === 1 ? "thread" : "threads"} ${who} ${editing.size === 1 ? "is" : "are"} editing listed files right now and may write to them again.`,
      );
    }
  }

  const onlyNew = changed.length === 0;
  return {
    title: onlyNew ? "Delete new files" : "Discard changes",
    message: lines.join("\n"),
    confirmLabel: onlyNew
      ? `Delete ${files(added.length, "new ")}`
      : added.length > 0
        ? `Discard ${files(changed.length)}, delete ${added.length} new`
        : `Discard ${files(changed.length)}`,
    destructive: true,
  };
}

/**
 * The question before discarding a path that Git cannot stash: it says that
 * there is no way back, and why.
 */
export function formatUnsavedDiscardConfirm(
  path: string,
  left: DiscardPlan["left"],
  agent?: AgentEditInfo,
): DiscardConfirmDialog {
  const lines = [
    `Discard all uncommitted changes to ${path}? This cannot be undone.`,
    "",
    "They can't be saved as a stash entry first:",
    ...leftLines(left),
  ];
  if (agent?.working) {
    lines.push(
      "",
      `Warning: the Manvi thread "${agent.title}" is editing it right now and may write to it again.`,
    );
  }
  return {
    title: "Discard changes",
    message: lines.join("\n"),
    confirmLabel: "Discard changes",
    destructive: true,
  };
}

/** What is said after a discard: how much, and where to get it back. */
export function formatDiscarded(done: Discarded): string {
  const deleted = done.new_files > 0 ? `, deleting ${files(done.new_files, "new ")}` : "";
  const staged = done.holds_staged
    ? " The entry also holds the staged changes of other files: applying it can conflict with them or bring back their older staged version."
    : "";
  return `Discarded ${files(done.discarded)}${deleted}. To bring ${done.discarded === 1 ? "it" : "them"} back: ${STASH_PLACE}, Apply on "${done.stash_message}".${staged}`;
}
