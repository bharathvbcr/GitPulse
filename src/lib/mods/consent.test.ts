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
  it("names valid slot nodes and resolves both camelCase actionId and snake_case action_id buttons", () => {
    expect(describeSlotNode({ kind: "text", text: "hi" })).toBe('text "hi"');
    expect(describeSlotNode({ kind: "badge", text: "beta" })).toBe('badge "beta"');
    expect(describeSlotNode({ kind: "button", label: "Go", actionId: "app.quit" })).toBe(
      'button "Go" runs app.quit',
    );
    expect(describeSlotNode({ kind: "button", label: "Sync", action_id: "repo.fetch" })).toBe(
      'button "Sync" runs repo.fetch',
    );
    expect(describeSlotNode({ kind: "progress", label: "Index", value: 40 })).toBe('progress "Index"');
    expect(describeSlotNode({ kind: "divider" })).toBe("divider");
    expect(describeSlotNode({ kind: "spacer" })).toBe("spacer");
  });

  it("marks invalid or incomplete slot nodes as skipped", () => {
    expect(describeSlotNode({ kind: "button", label: "Go" })).toBe("invalid button (skipped)");
    expect(describeSlotNode({ kind: "text", text: "" })).toBe("invalid text (skipped)");
    expect(describeSlotNode({ kind: "widget", label: "Nope" })).toBe("invalid widget (skipped)");
    expect(describeSlotNode({})).toBe("invalid slot node (skipped)");
    expect(describeSlotNode(null)).toBe("invalid slot node (skipped)");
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
