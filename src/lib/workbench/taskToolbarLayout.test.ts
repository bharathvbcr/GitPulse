import { describe, expect, it } from "vitest";
import { AUTOMATIC_STATES, type AutomaticStatus } from "./client";
import {
  RAIL_MIN_BOARD_PX,
  TOOLBAR_COMPACT_PX,
  availableBoardWidth,
  countActiveManviTools,
  isAutomaticEnhancementsActive,
  isRailNarrow,
  isToolbarCompact,
} from "./taskToolbarLayout";

function status(state: AutomaticStatus["state"]): AutomaticStatus {
  return { state, reason: "", task_id: "", proposal_id: "", next_check_at: 0 };
}

describe("taskToolbarLayout", () => {
  it("subtracts open side dock width from workbench width without going negative", () => {
    expect(availableBoardWidth(1280, 0)).toBe(1280);
    expect(availableBoardWidth(1280, 597)).toBe(683);
    expect(availableBoardWidth(500, 620)).toBe(0);
    expect(availableBoardWidth(0, 597)).toBe(0);
    expect(availableBoardWidth(1280, -20)).toBe(1280);
  });

  it("collapses the scope rail when workbench width minus dock width is below the threshold", () => {
    expect(isRailNarrow(0, 0)).toBe(false);
    expect(isRailNarrow(1280, 0)).toBe(false);
    expect(isRailNarrow(1280, 597)).toBe(true);
    expect(isRailNarrow(1280, 380)).toBe(false);
    expect(isRailNarrow(1200, 380)).toBe(true);
    expect(isRailNarrow(1920, 620)).toBe(false);
    expect(isRailNarrow(RAIL_MIN_BOARD_PX, 0)).toBe(false);
    expect(isRailNarrow(RAIL_MIN_BOARD_PX - 1, 0)).toBe(true);
  });

  it("folds secondary Manvi toolbar actions below the board-main threshold", () => {
    expect(isToolbarCompact(0)).toBe(false);
    expect(isToolbarCompact(483)).toBe(true);
    expect(isToolbarCompact(683)).toBe(true);
    expect(isToolbarCompact(TOOLBAR_COMPACT_PX - 1)).toBe(true);
    expect(isToolbarCompact(TOOLBAR_COMPACT_PX)).toBe(false);
    expect(isToolbarCompact(1092)).toBe(false);
  });

  it("treats only active automatic enhancement states as active", () => {
    expect(isAutomaticEnhancementsActive(null)).toBe(false);
    const inactive = new Set<AutomaticStatus["state"]>(["disabled", "not_started", "stopped"]);
    for (const state of AUTOMATIC_STATES) {
      expect(isAutomaticEnhancementsActive(status(state))).toBe(!inactive.has(state));
    }
  });

  it("counts all active folded Manvi tools", () => {
    expect(
      countActiveManviTools({
        showCampaigns: false,
        showSuggest: false,
        showOrganize: false,
        automaticStatus: status("disabled"),
      }),
    ).toBe(0);

    expect(
      countActiveManviTools({
        showCampaigns: true,
        showSuggest: false,
        showOrganize: true,
        automaticStatus: status("generating"),
      }),
    ).toBe(3);

    expect(
      countActiveManviTools({
        showCampaigns: true,
        showSuggest: true,
        showOrganize: true,
        automaticStatus: status("idle"),
      }),
    ).toBe(4);
  });
});
