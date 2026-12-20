// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "Tooltip.svelte"),
  "utf8",
);

describe("Tooltip canvas hover", () => {
  it("resolves anchors through tooltipAnchorFromTarget so a canvas does not inherit a gutter title", () => {
    expect(source).toContain("tooltipAnchorFromTarget");
    expect(source).toContain("TOOLTIP_ANCHOR_SELECTOR");
    expect(source).not.toContain('target.closest<HTMLElement>("[title], [data-tip-text]")');
    expect(source).not.toContain('related.closest("[title], [data-tip-text]")');
  });
});

describe("Tooltip beside an open popup", () => {
  it("stays away from a control whose own menu is open, deciding when the delay ends", () => {
    expect(source).toContain("anchorOwnsOpenPopup(el)");
    expect(source.indexOf("anchorOwnsOpenPopup(el)")).toBeGreaterThan(source.indexOf("timer = setTimeout"));
  });
});

describe("Tooltip text wrapping", () => {
  it("breaks a word with no spaces, such as a file path, inside the bubble's max width", () => {
    const textBubble = source.match(/'max-w-xs [^']*'/)?.[0] ?? "";
    expect(textBubble).toContain("whitespace-pre-line");
    expect(textBubble).toContain("[overflow-wrap:anywhere]");
  });
});

describe("Tooltip destination guides", () => {
  it("renders ViewGuideCard when the anchor carries data-tip-guide", () => {
    expect(source).toContain("destinationGuide");
    expect(source).toContain("ViewGuideCard");
    expect(source).toContain("tipGuideOf");
  });

  it("places the bubble through the shared owner and honors data-tip-place on an ancestor", () => {
    expect(source).toContain("placeTooltipBubble");
    expect(source).toContain("preferredTipSide");
    expect(source).toContain('closest("[data-tip-place]")');
    expect(source).not.toContain("rect.bottom + 8");
  });

  it("clears the whole menu a beside tip names, level with the hovered row", () => {
    // A flyout row is inset in its panel; clearing only the row would put the
    // card a couple of pixels over the panel's edge.
    expect(source).toMatch(/side === "beside"[\s\S]*band\.getBoundingClientRect\(\)/);
  });
});

describe("Tooltip anchors removed before the delay ends", () => {
  it("shows nothing for an anchor that left the document", () => {
    // A flyout row is removed when the flyout closes; a removed element fires
    // no mouseout, so a pending show would land at (0, 0) beside nothing.
    expect(source).toContain("!el.isConnected || anchorOwnsOpenPopup(el)");
    expect(source.indexOf("!el.isConnected")).toBeGreaterThan(source.indexOf("timer = setTimeout"));
  });

  it("puts away a showing bubble whose anchor is removed with no mouseout", () => {
    // A view switch from the keyboard closes the header flyout under a
    // resting pointer; the row goes and no pointer event follows.
    expect(source).toMatch(/if \(!visible\) return;[\s\S]*childList: true, subtree: true/);
    expect(source).toContain("activeEl && !activeEl.isConnected");
  });
});

describe("Tooltip section shortcuts", () => {
  it("resolves a guide against the open view, so a flyout card names no wrong chord", () => {
    expect(source).toContain("destinationGuide(key, get(hostPlatform).os, guideContext())");
    // The card counts and maps sections the way the header and the key
    // handler do: turned-off features, hidden sections, the open view.
    expect(source).toMatch(/function guideContext\(\)[\s\S]*activeView: repo\.activeTab[\s\S]*disabled: get\(featureStore\)\.disabled[\s\S]*hiddenSections: get\(interfaceStore\)\.hiddenSections/);
  });
});

describe("Tooltip following the pointer along a row", () => {
  it("shows the next tip quickly only after a pointer leaves a showing one", () => {
    expect(source).toContain("scheduleShow(el, tipShowDelay(performance.now(), warmUntil, anchorControlsPopup(el)))");
    // Leaving an anchor warms; a click or a scroll is a new start.
    expect(source).toMatch(/function onMouseOut[\s\S]*cool\(\)/);
    expect(source).toMatch(/function onDismiss\(\) \{\s*warmUntil = 0;/);
    expect(source).toMatch(/function onScrollCapture\(\) \{[\s\S]*warmUntil = 0;/);
  });

  it("puts a showing tip away when its anchor opens its own popup later", () => {
    // A quick tip can beat a pill that opens its menu on pointer-enter.
    expect(source).toContain('attributeFilter: ["title", "aria-expanded"]');
    expect(source).toMatch(/record\.attributeName === "aria-expanded"[\s\S]*anchorOwnsOpenPopup\(el\)/);
  });
});
