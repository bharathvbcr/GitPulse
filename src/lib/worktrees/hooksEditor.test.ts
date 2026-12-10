import { describe, expect, it } from "vitest";
import {
  addHookCommand,
  cloneHooksConfig,
  competitorSourceLabel,
  countHookCommands,
  emptyHooksConfig,
  HOOK_SECTIONS,
  moveHookCommand,
  removeHookCommand,
  updateHookCommand,
} from "./hooksEditor";

describe("worktree hooks inline editor helpers", () => {
  it("lists every lifecycle hook including pre_remove and the run action", () => {
    expect(HOOK_SECTIONS.map((s) => s.key)).toEqual([
      "post_create",
      "pre_merge",
      "post_merge",
      "pre_remove",
      "run",
    ]);
  });

  it("supports adding, updating, reordering, and deleting commands immutably", () => {
    const start = emptyHooksConfig();
    const withOne = addHookCommand(start, "post_create", "npm ci");
    const withTwo = addHookCommand(withOne, "post_create", "cp $ROOT_WORKTREE_PATH/.env .env");
    expect(start.post_create).toEqual([]);
    expect(withTwo.post_create).toEqual(["npm ci", "cp $ROOT_WORKTREE_PATH/.env .env"]);

    const swapped = moveHookCommand(withTwo, "post_create", 1, -1);
    expect(swapped.post_create).toEqual(["cp $ROOT_WORKTREE_PATH/.env .env", "npm ci"]);

    const updated = updateHookCommand(swapped, "post_create", 1, "bun install");
    expect(updated.post_create).toEqual(["cp $ROOT_WORKTREE_PATH/.env .env", "bun install"]);

    const deleted = removeHookCommand(updated, "post_create", 0);
    expect(deleted.post_create).toEqual(["bun install"]);
    expect(countHookCommands(deleted)).toBe(1);
  });

  it("clones partial configs safely and formats competitor labels", () => {
    const cloned = cloneHooksConfig({ pre_remove: ["rm -rf .next"] });
    expect(cloned).toEqual({
      post_create: [],
      pre_merge: [],
      post_merge: [],
      pre_remove: ["rm -rf .next"],
      run: [],
    });
    expect(competitorSourceLabel("conductor")).toBe("Conductor");
    expect(competitorSourceLabel("cursor")).toBe("Cursor");
  });
});
