import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import DeliveryView from "./DeliveryView.svelte";
import { formatHours, formatPercent, formatUsd } from "../../delivery/client";

describe("DeliveryView (solo offline)", () => {
  it("formats hours, percentages, and USD amounts cleanly", () => {
    expect(formatHours(null)).toBe("—");
    expect(formatHours(0.5)).toBe("30m");
    expect(formatHours(4.25)).toBe("4.3h");
    expect(formatHours(72)).toBe("3.0d");

    expect(formatPercent(undefined)).toBe("—");
    expect(formatPercent(0.875)).toBe("88%");

    expect(formatUsd(null)).toBe("—");
    expect(formatUsd(0)).toBe("$0.00");
    expect(formatUsd(0.0042)).toBe("$0.0042");
    expect(formatUsd(1.25)).toBe("$1.25");
  });

  it("renders offline solo Delivery shell without Team Space controls", () => {
    const html = render(DeliveryView).body;
    expect(html).toContain('data-testid="delivery-view"');
    expect(html).toContain("Offline local");
    expect(html).toContain("Delivery &amp; Agent Outcomes");
    expect(html).not.toContain("Team Space");
    expect(html).not.toContain("Zero-knowledge encrypted");
  });
});
