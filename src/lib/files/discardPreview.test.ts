import { describe, expect, it } from "vitest";
import { formatDiscardConfirm, formatDiscarded, type DiscardPlan } from "./discardPreview";

const file = (path: string, kind: "modified" | "deleted" | "new" = "modified") => ({
  path,
  kind,
  token: "t",
});

const plan = (files: DiscardPlan["files"], left: DiscardPlan["left"] = []): DiscardPlan => ({
  checkout: "/work/other",
  files,
  left,
});

describe("formatDiscardConfirm", () => {
  it("names the checkout, and the new files first as files that will be deleted", () => {
    const dialog = formatDiscardConfirm(
      plan([file("a.txt"), file("-new", "new"), file("sub dir/ü.txt", "new"), file("gone", "deleted")]),
    );
    expect(dialog.message).toContain("In /work/other\n\n2 new files will be deleted:\n• -new\n• sub dir/ü.txt");
    expect(dialog.message).toContain(
      "2 changed files will lose their unstaged changes:\n• a.txt\n• gone (deleted, comes back)",
    );
    expect(dialog.message).toContain('Work view, "Remotes, submodules and stash", Stash, Apply.');
    expect(dialog.message).toContain("records what is staged in other files");
    expect(dialog.message).toContain("All checkouts of this repository share one Stash list.");
    expect(dialog.message).not.toContain("cannot be undone");
    expect(dialog.confirmLabel).toBe("Discard 2 files, delete 2 new");
  });

  it("names every file of a long list, because the dialog scrolls", () => {
    const many = Array.from({ length: 200 }, (_, i) => file(`f${i}`, "new"));
    const dialog = formatDiscardConfirm(plan(many));
    expect(dialog.title).toBe("Delete new files");
    expect(dialog.confirmLabel).toBe("Delete 200 new files");
    for (const f of many) expect(dialog.message).toContain(`• ${f.path}\n`);
    expect(dialog.message).not.toContain("more");
  });

  it("says which files are left and why, and counts those past twenty", () => {
    const left = Array.from({ length: 23 }, (_, i) => ({ path: `s${i}`, reason: "it has staged changes as well" }));
    const { message } = formatDiscardConfirm(plan([file("a")], left));
    expect(message).toContain("23 files will be left as they are:\n• s0: it has staged changes as well");
    expect(message).toContain("…and 3 more");
  });

  it("warns about a working agent only for a listed file", () => {
    const agents = new Map([
      ["a", { title: "Refactor", working: true }],
      ["elsewhere", { title: "Other", working: true }],
    ]);
    const { message } = formatDiscardConfirm(plan([file("a")]), agents);
    expect(message).toContain('active Manvi thread "Refactor" (1 file) is editing');
    expect(message).not.toContain("Other");
  });
});

describe("formatDiscarded", () => {
  it("says how many, how many were deleted, and where they are", () => {
    expect(
      formatDiscarded({ discarded: 3, new_files: 1, stash_message: "Waylode discard: 3 files from /r", stash_oid: "o", holds_staged: false, remaining: [] }),
    ).toBe(
      'Discarded 3 files, deleting 1 new file. To bring them back: Work view, "Remotes, submodules and stash", Stash, Apply on "Waylode discard: 3 files from /r".',
    );
  });

  it("warns about other files' staged changes only when there are any", () => {
    const done = { discarded: 1, new_files: 0, stash_message: "m", stash_oid: "o", remaining: [] };
    expect(formatDiscarded({ ...done, holds_staged: true })).toContain(
      "applying it can conflict with them or bring back their older staged version.",
    );
    expect(formatDiscarded({ ...done, holds_staged: false })).not.toContain("staged");
  });
});
