import { describe, expect, it } from "vitest";
import { MOD_CHANGED_MESSAGE, describeSlotNode, unchangedSinceShown } from "./consent";
import type { InstalledModView, ModsSnapshot } from "./types";

function view(id: string, sha: string): InstalledModView {
  return { manifest: { id }, contentSha256: sha } as unknown as InstalledModView;
}
function snap(...mods: InstalledModView[]): ModsSnapshot {
  return { mods } as unknown as ModsSnapshot;
}

describe("describeSlotNode", () => {
  it("names the text of a text slot and the label and action of a button", () => {
    expect(describeSlotNode({ kind: "text", text: "hi" })).toBe('text "hi"');
    expect(describeSlotNode({ kind: "button", label: "Go", action_id: "repo.refresh" })).toBe(
      'button "Go" runs repo.refresh',
    );
    expect(describeSlotNode({ kind: "button", label: "Go", actionId: "app.quit" })).toBe(
      'button "Go" runs app.quit',
    );
  });
  it("prefers snake_case action_id over legacy actionId when both are present", () => {
    expect(
      describeSlotNode({ kind: "button", label: "Go", action_id: "repo.sync", actionId: "app.quit" }),
    ).toBe('button "Go" runs repo.sync');
  });
  it("shows a button with no action as having none, never as a bare kind", () => {
    expect(describeSlotNode({ kind: "button", label: "Go" })).toBe('button "Go" runs (none)');
    expect(describeSlotNode({ kind: "button", label: "Go", action_id: "  " })).toBe(
      'button "Go" runs (none)',
    );
  });
  it("falls back to the kind alone", () => {
    expect(describeSlotNode({ kind: "divider" })).toBe("divider");
    expect(describeSlotNode({})).toBe("item");
  });
});

describe("unchangedSinceShown", () => {
  it("is true only while the same id still has the shown hash", () => {
    const shown = view("a", "h1");
    expect(unchangedSinceShown(shown, snap(view("a", "h1")))).toBe(true);
    expect(unchangedSinceShown(shown, snap(view("a", "h2")))).toBe(false);
    expect(unchangedSinceShown(shown, snap())).toBe(false);
    expect(MOD_CHANGED_MESSAGE).toBe("This mod changed; review it again");
  });
});
