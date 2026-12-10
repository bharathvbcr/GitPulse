import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { afterEach, describe, expect, it } from "vitest";
import { VALID_SLOTS, isSlotId, slotRegistry, type SlotContribution } from "./slotRegistry";

afterEach(() => {
  slotRegistry.clear();
});

/**
 * Mirrors SC-005 (`featureParity.test.ts`): Rust owns `ALLOWED_SLOT_IDS` in
 * `src-tauri/src/mods/schema.rs` and TypeScript mirrors them in `VALID_SLOTS`.
 * Either side diverging in any direction fails here.
 */
describe("slot ID allow-list parity with Rust", () => {
  const source = readFileSync(
    new URL("../../../src-tauri/src/mods/schema.rs", import.meta.url),
    "utf8",
  );
  const literal = /pub const ALLOWED_SLOT_IDS:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/.exec(source);

  it("finds ALLOWED_SLOT_IDS in src-tauri/src/mods/schema.rs", () => {
    expect(literal, "ALLOWED_SLOT_IDS is not in schema.rs").not.toBeNull();
  });

  const rustSlots = [...(literal?.[1] ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  const tsSlots = [...VALID_SLOTS];

  it("matches Rust and TypeScript slot allow-lists bidirectionally", () => {
    expect(rustSlots.length).toBeGreaterThan(0);
    expect(new Set(rustSlots).size).toBe(rustSlots.length);
    expect([...rustSlots].sort()).toEqual([...tsSlots].sort());
  });

  it("includes sidebar:footer as a valid slot", () => {
    expect(isSlotId("sidebar:footer")).toBe(true);
    expect(isSlotId("unknown:slot")).toBe(false);
  });
});

describe("slotRegistry.replaceAll", () => {
  it("deduplicates conflicting contribution IDs after sorting by priority", () => {
    const contributions: SlotContribution[] = [
      {
        id: "mod-a:btn",
        modId: "mod-a",
        slot: "sidebar:footer",
        priority: 20,
        node: { kind: "button", label: "Later", actionId: "view.history" },
      },
      {
        id: "mod-a:btn",
        modId: "mod-a",
        slot: "sidebar:footer",
        priority: 10,
        node: { kind: "button", label: "Winner", actionId: "view.code" },
      },
      {
        id: "mod-b:badge",
        modId: "mod-b",
        slot: "statusbar:left",
        priority: 5,
        node: { kind: "badge", text: "OK", tone: "ok" },
      },
    ];

    slotRegistry.replaceAll(contributions);
    const items = get(slotRegistry);
    expect(items).toHaveLength(2);
    expect(items[0].id).toBe("mod-b:badge");
    expect(items[1].id).toBe("mod-a:btn");
    expect(items[1].node).toEqual({ kind: "button", label: "Winner", actionId: "view.code" });
  });

  it("filters out unknown slots and malformed entries without nodes", () => {
    slotRegistry.replaceAll([
      {
        id: "bad-slot",
        modId: "m",
        slot: "nonexistent:slot" as unknown as SlotContribution["slot"],
        node: { kind: "divider" },
      },
      {
        id: "missing-node",
        modId: "m",
        slot: "sidebar:footer",
        node: undefined as unknown as SlotContribution["node"],
      },
      {
        id: "good",
        modId: "m",
        slot: "sidebar:footer",
        node: { kind: "text", text: "Hello" },
      },
    ]);

    const items = get(slotRegistry);
    expect(items.map((item) => item.id)).toEqual(["good"]);
  });
});
