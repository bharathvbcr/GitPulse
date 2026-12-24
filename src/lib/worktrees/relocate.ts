// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the interface does around a worktree that moves: it asks about unsaved
 * edits before, and afterwards its tab and what is stored under its folder go
 * along. The records of the backend follow there (`engine/worktree_move.rs`).
 */

import { movePins } from "../branches/pins";
import { reviewCommentsStore } from "../diff/reviewComments";
import { movePersistedEditorTabs } from "../files/editorTabPersist";
import { unsavedEditorDrafts } from "../files/editorDraftRegistry";
import type { StorageLike } from "../repos/persist";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import type { TabRecord } from "../repos/tabModel";
import { composerDraftStore } from "../stores/composerDraftStore";
import { splitLayoutKey } from "../terminal/reloadRestore";

/** Mirrors `engine::worktree_move::Place`. */
export interface Place {
  from: string;
  to: string;
}

/** Mirrors `engine::worktree_move::NotFollowed`: what still names the old folder. */
export interface NotFollowed {
  what: string;
  why: string;
}

/** Mirrors `engine::worktree_move::Relocation`. */
export interface Relocation {
  moved: Place[];
  not_followed: NotFollowed[];
}

/** Mirrors `engine::worktree_move::MovedByHand`. */
export interface MovedByHand {
  recorded: string;
  now_at: string;
}

const same = (a: string, b: string) => sameRepo(a, b, { caseInsensitive: isCaseInsensitiveFs() });

/** Files of the worktree with edits that are only in the editor. */
export function unsavedIn(worktreePath: string): string[] {
  return unsavedEditorDrafts()
    .filter((drafts) => same(drafts.repo, worktreePath))
    .flatMap((drafts) => drafts.paths);
}

/** Mirrors `engine::worktree_move::RepairPreview`. */
export interface RepairPreview {
  /** Recorded worktrees that have no `.git` file and get one. */
  gets_git_file: string[];
  link_gets_absolute: boolean;
}

/** What a person has to agree to before a repair, or null when it only mends links. */
export function repairQuestion(moved: MovedByHand | null, preview: RepairPreview): string | null {
  const folders = preview.gets_git_file;
  const parts: string[] = [];
  if (moved) {
    parts.push(
      `Git changes the .git file in\n${moved.now_at}\nand records that folder as the worktree that was at\n${moved.recorded}\n\nThe folder has to be this repository's. A worktree of another repository would be taken from it.`,
    );
  }
  if (folders.length > 0) {
    parts.push(
      `Git has a worktree recorded in each of these folders, but its .git file is missing. A repair writes one, and the folder is that worktree again:\n${folders.join("\n")}`,
    );
  }
  if (!moved && preview.link_gets_absolute) {
    parts.push(
      "This repository is a submodule. Git also makes its link to the repository around it absolute. If you move that repository later, run git submodule absorbgitdirs or git submodule update there.",
    );
  }
  return parts.length > 0 ? parts.join("\n\n") : null;
}

/** One sentence naming what did not follow, or null when everything did. */
export function notFollowedNotice(done: Relocation): string | null {
  if (done.not_followed.length === 0) return null;
  const parts = done.not_followed.map(({ what, why }) => `${what} (${why})`);
  return `The worktree is at its new place, but this still names the old folder: ${parts.join("; ")}`;
}

/** The part of the repository store a moved tab needs. */
export interface TabHost {
  closeTab(id: string): Promise<void>;
  openRepo(
    path: string,
    extras: Pick<TabRecord, "pinned" | "group" | "color"> & { activate: boolean },
  ): Promise<boolean>;
  /** The typed commit message of each tab. A closed tab's is dropped. */
  commitDraft: { read(tabId: string): string; keep(tabId: string, text: string): void };
}

function moveTerminalLayout(from: string, to: string, storage: StorageLike | null): void {
  const layout = storage?.getItem(splitLayoutKey(from));
  if (!storage || !layout || from === to) return;
  try {
    storage.setItem(splitLayoutKey(to), layout);
    storage.removeItem(splitLayoutKey(from));
  } catch {
    /* no room: the tabs come back without their splits */
  }
}

/**
 * Takes the tab and the stored state of every moved worktree to its new folder.
 * A tab that is not the active one stays in the background. When the person
 * keeps the tab open (its terminals would end), nothing of it moves.
 */
export async function followRelocation(
  done: Relocation,
  host: TabHost,
  tabs: () => { openTabs: readonly TabRecord[]; activeId: string | null },
  storage: StorageLike | null,
): Promise<void> {
  for (const { from, to } of done.moved) {
    const before = tabs();
    const tab = before.openTabs.find((open) => same(open.path, from));
    const message = tab ? host.commitDraft.read(tab.id) : "";
    if (tab) {
      await host.closeTab(tab.id);
      if (tabs().openTabs.some((open) => open.id === tab.id)) continue;
    }
    // After closing: the editor writes its tabs down when it goes away.
    const old = tab?.path ?? from;
    movePins(storage, old, to);
    movePersistedEditorTabs(old, to, storage);
    moveTerminalLayout(old, to, storage);
    composerDraftStore.follow(old, to);
    reviewCommentsStore.follow(old, to);
    if (tab) {
      await host.openRepo(to, {
        activate: tab.id === before.activeId,
        pinned: tab.pinned,
        group: tab.group ?? null,
        color: tab.color ?? null,
      });
      const opened = tabs().openTabs.find((open) => same(open.path, to));
      if (opened) host.commitDraft.keep(opened.id, message);
    }
  }
}
