import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  WORK_COLLISIONS_ID,
  collisionFocusRequest,
  requestCollisionFocus,
  takeCollisionFocus,
} from "./workCollisions";

describe("workCollisions focus store", () => {
  it("queues and consumes a file/worktree focus request once", () => {
    expect(WORK_COLLISIONS_ID).toBe("work-collision-triage");
    expect(takeCollisionFocus()).toBeNull();

    requestCollisionFocus({
      filePath: "src-tauri/src/insights/entity_collision.rs",
      worktreePath: "/repo/.worktrees/feat-radar",
    });

    expect(get(collisionFocusRequest)).toEqual({
      filePath: "src-tauri/src/insights/entity_collision.rs",
      worktreePath: "/repo/.worktrees/feat-radar",
    });

    expect(takeCollisionFocus()).toEqual({
      filePath: "src-tauri/src/insights/entity_collision.rs",
      worktreePath: "/repo/.worktrees/feat-radar",
    });
    expect(takeCollisionFocus()).toBeNull();
  });
});
