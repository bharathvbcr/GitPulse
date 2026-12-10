import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SlotHost from "./SlotHost.svelte";
import { slotRegistry, type SlotContribution } from "../../ui/slotRegistry";

const source = readFileSync(new URL("./SlotHost.svelte", import.meta.url), "utf8");

afterEach(() => {
  slotRegistry.clear();
});

describe("SlotHost", () => {
  it("never uses {@html} or raw script execution", () => {
    const template = source.slice(source.indexOf("</script>"));
    expect(template).not.toContain("{@html");
    expect(template).toContain("runRegisteredAction(n.actionId");
  });

  it("truncates long text, badge, and button labels within explicit width caps", () => {
    const longLabel = "VeryLongModContributionLabelThatShouldTruncateCleanly";
    slotRegistry.replaceAll([
      {
        id: "m:text",
        modId: "m",
        slot: "sidebar:footer",
        node: { kind: "text", text: longLabel, tone: "accent" },
      },
      {
        id: "m:badge",
        modId: "m",
        slot: "sidebar:footer",
        node: { kind: "badge", text: longLabel, tone: "warn" },
      },
      {
        id: "m:button",
        modId: "m",
        slot: "sidebar:footer",
        node: { kind: "button", label: longLabel, actionId: "repo.fetch", tone: "ok" },
      },
    ]);

    const { body } = render(SlotHost, { props: { slot: "sidebar:footer" } });
    expect(body).toContain('data-waylode-slot-host="sidebar:footer"');
    expect(body).toContain("max-w-full overflow-hidden");
    expect(body).toContain("truncate max-w-36");
    expect(body).toContain("truncate max-w-32");
    expect(body).toContain('class="gp-btn text-micro py-0! px-1.5! max-w-36 min-w-0 text-ok"');
    expect(body).toContain(`<span class="truncate">${longLabel}</span>`);
    expect(body).toContain(`title="${longLabel}"`);
  });

  it("does not crash on malformed or null node entries", () => {
    slotRegistry.replaceAll([
      {
        id: "m:bad",
        modId: "m",
        slot: "statusbar:left",
        node: null as unknown as SlotContribution["node"],
      },
      {
        id: "m:prog",
        modId: "m",
        slot: "statusbar:left",
        node: { kind: "progress", label: "Sync", value: Number.NaN, max: 0 },
      },
    ]);

    const { body } = render(SlotHost, { props: { slot: "statusbar:left" } });
    expect(body).toContain('data-waylode-slot-host="statusbar:left"');
    expect(body).toContain("0%");
  });
});
