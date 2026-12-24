// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { BACKUPS_STAY, backupTitle, broughtBackNotice, clearedNotice, clearQuestion, removalLine, STASH_BACKUPS, type StashBackup } from "./stashBackup";

const backup = (rest: Partial<StashBackup>): StashBackup => ({ reference: `${STASH_BACKUPS}1-abc`, taken_at: 1_798_000_000, count: 3, missing: 3, problem: null, ...rest });

describe("clearing the stash list", () => {
  it("says how many, whose they are and where the backup goes", () => {
    const question = clearQuestion(4);
    for (const part of ["all 4 stashes", "other worktrees", STASH_BACKUPS, "stays until you remove it", "password", "git push --mirror"]) expect(question).toContain(part);
    expect(clearQuestion(1)).toContain("the only stash");
    expect(clearedNotice({ count: 1, backup: "refs/x" })).toBe("1 stash cleared. The backup is refs/x");
    expect(broughtBackNotice({ count: 2 })).toBe("2 stashes put back on the list");
  });

  it("says when a backup was made and what of it is missing from the list", () => {
    expect(backupTitle(backup({}))).toMatch(/^3 stashes, saved on \d{4}-\d\d-\d\d\.$/);
    expect(backupTitle(backup({ missing: 1 }))).toContain("1 of them is not on the list");
    expect(backupTitle(backup({ missing: 0 }))).toContain("Nothing in it is missing");
    expect(backupTitle(backup({ count: 0, missing: 0, problem: "damaged" }))).toContain("can't be read");
  });

  it("says that a backup stays, and gives the whole line that removes it", () => {
    for (const part of ["until you remove it", "password", "later"]) expect(BACKUPS_STAY).toContain(part);
    expect(removalLine(backup({}))).toBe(`git update-ref --no-deref -d ${STASH_BACKUPS}1-abc`);
  });
});
