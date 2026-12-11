import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { TOUR_STEPS } from "../../tools/productTour";
import { TOUR_CHAPTERS } from "../../tools/productTourContent";

const source = readFileSync(new URL("./ProductTour.svelte", import.meta.url), "utf8");

/**
 * The tour card used to be the scroller itself, so a short window sliced the
 * body text, or a button, in half at the card's edge. The card is now fixed
 * (header, progress and footer stay in view) and only the body scrolls, with
 * the shared edge fade and scroll padding. The fade masks the element it is on,
 * so it must not sit on the card, whose own surface would fade with it.
 */
describe("ProductTour scroll edge", () => {
  it("scrolls the body, not the card, and fades the body's clipped edge", () => {
    expect(source).toContain('import { scrollEdgeFade } from "../../ui/scrollEdgeFade";');
    expect(source).toMatch(/<div class="[^"]*min-h-0 overflow-y-auto scroll-py-8[^"]*" data-dialog-body use:scrollEdgeFade>/);
    expect(source).toMatch(/\.tour-card \{[^}]*overflow: hidden;/);
    expect(source).not.toMatch(/\.tour-card \{[^}]*overflow: auto;/);
  });

  it("keeps the heading on the type scale and names surfaces as proper nouns", () => {
    expect(source).toMatch(/<h1 id="product-tour-title"[^>]*class="text-lg /);
    expect(source).not.toMatch(/\btext-xl\b/);
    expect(source).toContain(">Open Tasks</button>");
    expect(source).toContain(">Open Settings</button>");
    expect(source).toContain(">Open Privacy &amp; Permissions</button>");
  });

  it("covers all 9 steps with interactive chapter pills", () => {
    expect(TOUR_STEPS).toHaveLength(9);
    for (const step of TOUR_STEPS) {
      expect(TOUR_CHAPTERS[step].title.length).toBeGreaterThan(0);
    }
    expect(source).toContain("tour.goTo(index)");
    expect(source).toContain('aria-label={`Step ${index + 1} of ${TOUR_STEPS.length}: ${meta.title}`}');
    expect(source).toContain('aria-current={index === $tour.step ? "step" : undefined}');
    expect(source).toContain("readSystemPermissions");
    expect(source).toContain("Open System Settings");
  });

  it("delegates optional DevCouncil & Manvi installation to SetupWizard without duplicate install controls", () => {
    expect(source).toContain('data-testid="tour-tools-handoff"');
    expect(source).toContain("Open Setup Wizard");
    expect(source).toContain("Open Agent Settings");
    expect(source).toContain("openSetupWizard");
    expect(source).toMatch(/data-testid="tour-tools-handoff"[\s\S]*?onclick=\{openToolsWizard\}[\s\S]*?Open Setup Wizard/);
    expect(source).toMatch(/function openToolsWizard\(\) \{[\s\S]*?if \(onTools\) onTools\(\);[\s\S]*?else openSetupWizard\("devmap", "explain"\);/);
    expect(source).not.toContain("runInstallStack");
    expect(source).not.toContain("runInstall(");
    expect(source).not.toContain('data-testid="tour-tools-install"');
  });
});
