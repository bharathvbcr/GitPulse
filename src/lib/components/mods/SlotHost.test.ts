import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import SlotHost from "./SlotHost.svelte";
import {
  MAX_SLOT_BADGE_LEN,
  MAX_SLOT_LABEL_LEN,
  slotRegistry,
  type SlotContribution,
} from "../../ui/slotRegistry";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "SlotHost.svelte"),
  "utf8",
);

afterEach(() => {
  vi.restoreAllMocks();
  slotRegistry.clear();
});

describe("SlotHost", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "SlotHost.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders truncated text, badges, and buttons within max-w-* limits", () => {
    const longBadge = "B".repeat(MAX_SLOT_BADGE_LEN + 20);
    const longButton = "L".repeat(MAX_SLOT_LABEL_LEN + 20);

    slotRegistry.replaceAll([
      {
        id: "mod:text",
        modId: "mod",
        slot: "sidebar:footer",
        priority: 1,
        node: { kind: "text", text: "Branch status", tone: "ok" },
      },
      {
        id: "mod:badge",
        modId: "mod",
        slot: "sidebar:footer",
        priority: 2,
        node: { kind: "badge", text: longBadge, tone: "accent" },
      },
      {
        id: "mod:btn",
        modId: "mod",
        slot: "sidebar:footer",
        priority: 3,
        node: {
          kind: "button",
          label: longButton,
          action_id: "repo.fetch",
        } as unknown as SlotContribution["node"],
      },
      {
        id: "mod:progress",
        modId: "mod",
        slot: "sidebar:footer",
        priority: 4,
        node: { kind: "progress", label: "Indexing", value: 3, max: 4 },
      },
    ]);

    const { body } = render(SlotHost, { props: { slot: "sidebar:footer" } });
    expect(body).toContain('data-waylode-slot-host="sidebar:footer"');
    expect(body).toContain("max-w-full overflow-hidden");
    expect(body).toContain("max-w-36");
    expect(body).toContain("max-w-28");
    expect(body).toContain("max-w-32");
    expect(body).toContain("max-w-20");
    expect(body).toContain("truncate");
    expect(body).toContain("B".repeat(MAX_SLOT_BADGE_LEN));
    expect(body).not.toContain("B".repeat(MAX_SLOT_BADGE_LEN + 1));
    expect(body).toContain("L".repeat(MAX_SLOT_LABEL_LEN));
    expect(body).not.toContain("L".repeat(MAX_SLOT_LABEL_LEN + 1));
    expect(body).toContain("75%");
    expect(source).toContain("runRegisteredAction(n.actionId, $featureStore.disabled)");
  });

  it("safely ignores unexpected or malformed node shapes without throwing", () => {
    const corrupted = [
      { id: "bad:null", modId: "bad", slot: "sidebar:footer", node: null },
      { id: "bad:str", modId: "bad", slot: "sidebar:footer", node: "oops" },
      { id: "bad:unknown", modId: "bad", slot: "sidebar:footer", node: { kind: "iframe" } },
      { id: "bad:btn", modId: "bad", slot: "sidebar:footer", node: { kind: "button", label: "NoAction" } },
      { id: "bad:prog", modId: "bad", slot: "sidebar:footer", node: { kind: "progress", label: "NaN", value: Number.NaN } },
      { id: "good:text", modId: "good", slot: "sidebar:footer", node: { kind: "text", text: "Safe" } },
    ] as unknown as readonly SlotContribution[];

    vi.spyOn(slotRegistry, "subscribe").mockImplementation((run) => {
      run(corrupted);
      return () => {};
    });

    const { body } = render(SlotHost, { props: { slot: "sidebar:footer" } });
    expect(body).toContain("Safe");
    expect(body).not.toContain("NoAction");
    expect(body).not.toContain("iframe");
    expect(body).not.toContain("NaN%");
  });
});
