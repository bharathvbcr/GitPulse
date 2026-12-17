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
describe("ProductTour", () => {
  it("scrolls the body, not the card, and fades the body's clipped edge", () => {
    expect(source).toContain('import { scrollEdgeFade } from "../../ui/scrollEdgeFade";');
    expect(source).toMatch(/<div class="[^"]*min-h-0 overflow-y-auto scroll-py-8[^"]*" data-dialog-body use:scrollEdgeFade>/);
    expect(source).toMatch(/\.tour-card \{[^}]*overflow: hidden;/);
    expect(source).not.toMatch(/\.tour-card \{[^}]*overflow: auto;/);
  });

  it("keeps the heading on the type scale", () => {
    expect(source).toMatch(/<h1 id="product-tour-title"[^>]*class="text-lg /);
    expect(source).not.toMatch(/\btext-xl\b/);
  });

  it("covers all 4 repo-aware steps with interactive chapter pills", () => {
    expect(TOUR_STEPS).toEqual(["repository", "workspace", "agents-setup", "ready"]);
    for (const step of TOUR_STEPS) {
      expect(TOUR_CHAPTERS[step].title.length).toBeGreaterThan(0);
    }
    expect(source).toContain("tour.goTo(index)");
    expect(source).toContain('aria-label={`Step ${index + 1} of ${TOUR_STEPS.length}: ${meta.title}`}');
    expect(source).toContain('aria-current={index === $tour.step ? "step" : undefined}');
  });

  it("exposes Open, Clone, Scan, and IDE Import callbacks on step 1", () => {
    expect(source).toContain('data-testid="tour-discovery-actions"');
    expect(source).toContain("onOpenRepository");
    expect(source).toContain("onClone");
    expect(source).toContain("onScan");
    expect(source).toContain("onImport");
    expect(source).toContain("Clone repository");
    expect(source).toContain("Scan folder");
    expect(source).toContain("Import from IDE");
  });

  it("keeps step 2 repo-aware without querying absent views or palette selectors", () => {
    expect(source).not.toContain("[data-tour='views']");
    expect(source).not.toContain("[data-tour='palette']");
    expect(source).toContain("[data-tour='fleet']");
    expect(source).toContain("[data-tour='agents']");
    expect(source).toContain("{#if repositoryPath && onToggleTerminal}");
    expect(source).toContain('{#if repositoryPath}\n            <div class="space-y-2" data-testid="tour-workspace-views">');
  });

  it("streamlines step 3 with AgentConnectPanel, Claude key CTA, and Optional CLI setup without Rust/Go warnings", () => {
    expect(source).toContain("<AgentConnectPanel");
    expect(source).toContain('data-testid="tour-claude-readiness"');
    expect(source).toContain('openManviFocus("model")');
    expect(source).toContain("Add Claude API key");
    expect(source).toContain("Optional CLI setup…");
    expect(source).not.toContain("Needs Rust/Cargo");
    expect(source).not.toContain("Needs Go");
    expect(source).not.toContain("runInstallStack");
  });
});
