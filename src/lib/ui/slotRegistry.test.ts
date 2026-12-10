import { get } from "svelte/store";
import { afterEach, describe, expect, it } from "vitest";
import {
  MAX_SLOT_ACTION_ID_LEN,
  MAX_SLOT_BADGE_LEN,
  MAX_SLOT_LABEL_LEN,
  MAX_SLOT_TEXT_LEN,
  MAX_SLOT_TITLE_LEN,
  isSlotId,
  normalizeSlotNode,
  slotRegistry,
  type SlotContribution,
} from "./slotRegistry";

afterEach(() => {
  slotRegistry.clear();
});

describe("isSlotId", () => {
  it("accepts all five registered UI extension slots and rejects others", () => {
    for (const id of [
      "statusbar:left",
      "statusbar:center",
      "statusbar:right",
      "titlebar:right",
      "sidebar:footer",
    ]) {
      expect(isSlotId(id)).toBe(true);
    }
    expect(isSlotId("sidebar:header")).toBe(false);
    expect(isSlotId("")).toBe(false);
    expect(isSlotId(null)).toBe(false);
    expect(isSlotId(42)).toBe(false);
  });
});

describe("normalizeSlotNode", () => {
  it("normalizes all six valid slot contribution kinds", () => {
    expect(normalizeSlotNode({ kind: "text", text: " Ready ", title: " Tip ", tone: "ok" })).toEqual({
      kind: "text",
      text: "Ready",
      title: "Tip",
      tone: "ok",
    });
    expect(normalizeSlotNode({ kind: "badge", text: "BETA", tone: "accent" })).toEqual({
      kind: "badge",
      text: "BETA",
      tone: "accent",
    });
    expect(
      normalizeSlotNode({
        kind: "button",
        label: "Fetch",
        actionId: "repo.fetch",
        title: "Fetch now",
        tone: "warn",
      }),
    ).toEqual({
      kind: "button",
      label: "Fetch",
      actionId: "repo.fetch",
      title: "Fetch now",
      tone: "warn",
    });
    expect(normalizeSlotNode({ kind: "divider" })).toEqual({ kind: "divider" });
    expect(normalizeSlotNode({ kind: "spacer" })).toEqual({ kind: "spacer" });
    expect(normalizeSlotNode({ kind: "progress", label: "Index", value: 42 })).toEqual({
      kind: "progress",
      label: "Index",
      value: 42,
    });
    expect(normalizeSlotNode({ kind: "progress", label: "Index", value: 5, max: 10 })).toEqual({
      kind: "progress",
      label: "Index",
      value: 5,
      max: 10,
    });
  });

  it("normalizes both snake_case action_id and camelCase actionId into actionId", () => {
    expect(
      normalizeSlotNode({ kind: "button", label: "Sync", action_id: "repo.pull" }),
    ).toEqual({
      kind: "button",
      label: "Sync",
      actionId: "repo.pull",
    });
    expect(
      normalizeSlotNode({
        kind: "button",
        label: "Sync",
        actionId: "repo.fetch",
        action_id: "repo.pull",
      }),
    ).toEqual({
      kind: "button",
      label: "Sync",
      actionId: "repo.fetch",
    });
  });

  it("caps overlong display strings and titles", () => {
    const longText = "a".repeat(MAX_SLOT_TEXT_LEN + 25);
    const longBadge = "b".repeat(MAX_SLOT_BADGE_LEN + 25);
    const longLabel = "c".repeat(MAX_SLOT_LABEL_LEN + 25);
    const longTitle = "t".repeat(MAX_SLOT_TITLE_LEN + 40);

    const textNode = normalizeSlotNode({ kind: "text", text: longText, title: longTitle });
    expect(textNode).toEqual({
      kind: "text",
      text: "a".repeat(MAX_SLOT_TEXT_LEN),
      title: "t".repeat(MAX_SLOT_TITLE_LEN),
    });

    const badgeNode = normalizeSlotNode({ kind: "badge", text: longBadge, title: "   " });
    expect(badgeNode).toEqual({
      kind: "badge",
      text: "b".repeat(MAX_SLOT_BADGE_LEN),
    });

    const btnNode = normalizeSlotNode({
      kind: "button",
      label: longLabel,
      action_id: "view.code",
    });
    expect(btnNode).toEqual({
      kind: "button",
      label: "c".repeat(MAX_SLOT_LABEL_LEN),
      actionId: "view.code",
    });

    const progressNode = normalizeSlotNode({ kind: "progress", label: longLabel, value: 10 });
    expect(progressNode).toEqual({
      kind: "progress",
      label: "c".repeat(MAX_SLOT_LABEL_LEN),
      value: 10,
    });
  });

  it("strips unrecognized or non-string tone values", () => {
    expect(normalizeSlotNode({ kind: "text", text: "Hi", tone: "rainbow" })).toEqual({
      kind: "text",
      text: "Hi",
    });
    expect(normalizeSlotNode({ kind: "badge", text: "Hi", tone: 123 })).toEqual({
      kind: "badge",
      text: "Hi",
    });
    expect(normalizeSlotNode({ kind: "text", text: "Hi", tone: "danger" })).toEqual({
      kind: "text",
      text: "Hi",
      tone: "danger",
    });
  });

  it("rejects malformed nodes and invalid field types", () => {
    const invalid: unknown[] = [
      null,
      undefined,
      "text",
      42,
      [],
      {},
      { kind: "html", html: "<script>" },
      { kind: "text", text: "" },
      { kind: "text", text: "   " },
      { kind: "text", text: 123 },
      { kind: "badge", text: "" },
      { kind: "badge" },
      { kind: "button", label: "Go" },
      { kind: "button", label: "Go", actionId: "   " },
      { kind: "button", label: "Go", action_id: "" },
      { kind: "button", label: "", action_id: "view.code" },
      { kind: "button", label: "Go", actionId: "x".repeat(MAX_SLOT_ACTION_ID_LEN + 1) },
      { kind: "progress", label: "Build", value: "50" },
      { kind: "progress", label: "Build", value: Number.NaN },
      { kind: "progress", label: "Build", value: Number.POSITIVE_INFINITY },
      { kind: "progress", label: "", value: 10 },
      { kind: "progress", label: "Build", value: 10, max: 0 },
      { kind: "progress", label: "Build", value: 10, max: -5 },
      { kind: "progress", label: "Build", value: 10, max: "100" },
    ];
    for (const candidate of invalid) {
      expect(normalizeSlotNode(candidate), JSON.stringify(candidate)).toBeNull();
    }
  });
});

describe("slotRegistry.replaceAll", () => {
  it("deduplicates repeated contribution IDs, drops invalid entries, and sorts by priority", () => {
    slotRegistry.replaceAll([
      {
        id: "mod-a:btn",
        modId: "mod-a",
        slot: "sidebar:footer",
        priority: 20,
        node: { kind: "button", label: "First", action_id: "repo.fetch" } as unknown as SlotContribution["node"],
      },
      {
        id: "mod-a:btn",
        modId: "mod-a",
        slot: "sidebar:footer",
        priority: 1,
        node: { kind: "button", label: "Duplicate", actionId: "repo.pull" },
      },
      {
        id: "mod-a:early",
        modId: "mod-a",
        slot: "sidebar:footer",
        priority: 5,
        node: { kind: "badge", text: "Early" },
      },
      {
        id: "mod-a:bad-node",
        modId: "mod-a",
        slot: "sidebar:footer",
        node: { kind: "button", label: "Broken" } as unknown as SlotContribution["node"],
      },
      {
        id: "mod-a:bad-slot",
        modId: "mod-a",
        slot: "unknown:slot" as SlotContribution["slot"],
        node: { kind: "divider" },
      },
      {
        id: "",
        modId: "mod-a",
        slot: "sidebar:footer",
        node: { kind: "divider" },
      },
    ]);

    const stored = get(slotRegistry);
    expect(stored.map((c) => c.id)).toEqual(["mod-a:early", "mod-a:btn"]);
    expect(stored[1].node).toEqual({
      kind: "button",
      label: "First",
      actionId: "repo.fetch",
    });
  });
});
