import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

function readSource(relPath: string): string {
  return readFileSync(new URL(`../../${relPath}`, import.meta.url), "utf8");
}

describe("scrollable pane keyboard focusability (WCAG 2.2 SC 2.1.1 & SC 2.4.7)", () => {
  it("VirtualList exposes opt-in focusable and ariaLabel props on both scroll container branches", () => {
    const source = readSource("lib/components/VirtualList.svelte");
    expect(source).toMatch(/focusable\?:\s*boolean/);
    expect(source).toMatch(/ariaLabel\?:\s*string/);
    expect(source).toContain("focusable = false");

    // Explicit scrollerTabindex / scrollerRole / scrollerAriaLabel props win; `focusable`
    // supplies the region defaults, and `ariaLabel` names the scroller either way.
    const tabindexBindings =
      source.match(/tabindex=\{scrollerTabindex \?\? \(focusable \? 0 : undefined\)\}/g) ?? [];
    const roleBindings =
      source.match(/role=\{scrollerRole \?\? \(focusable \? "region" : undefined\)\}/g) ?? [];
    const labelBindings = source.match(/aria-label=\{scrollerAriaLabel \?\? ariaLabel\}/g) ?? [];
    expect(tabindexBindings).toHaveLength(2);
    expect(roleBindings).toHaveLength(2);
    expect(labelBindings).toHaveLength(2);
  });

  it("CoverageViewer and BlameViewer opt into focusable VirtualList with descriptive ariaLabel", () => {
    const coverage = readSource("lib/components/CoverageViewer.svelte");
    expect(coverage).toMatch(/<VirtualList[\s\S]*?items=\{sourceLines\}[\s\S]*?\bfocusable\b[\s\S]*?ariaLabel=/);

    const blame = readSource("lib/components/BlameViewer.svelte");
    expect(blame).toMatch(/<VirtualList[\s\S]*?items=\{visibleLines\}[\s\S]*?\bfocusable\b[\s\S]*?ariaLabel=/);
  });

  it("MediaViewer raster stage and binary hex view are focusable regions with aria-label", () => {
    const media = readSource("lib/components/files/MediaViewer.svelte");
    expect(media).toMatch(/<div[^>]*tabindex="0"[^>]*role="region"[^>]*aria-label=[^>]*data-raster-stage/s);
    expect(media).toMatch(/<div[^>]*tabindex="0"[^>]*role="region"[^>]*aria-label=[^>]*Binary hex view/s);
  });

  it("SvgPreviewViewer stage uses tabindex=\"0\", role=\"region\", aria-label, and omits focus:outline-none", () => {
    const svg = readSource("lib/components/files/SvgPreviewViewer.svelte");
    const stageMatch = svg.match(/<div\s+bind:this=\{stageEl\}[\s\S]*?data-svg-stage[\s\S]*?>/);
    expect(stageMatch).not.toBeNull();
    const stageTag = stageMatch![0];
    expect(stageTag).toContain('tabindex="0"');
    expect(stageTag).not.toContain('tabindex="-1"');
    expect(stageTag).toContain('role="region"');
    expect(stageTag).toContain("aria-label=");
    expect(stageTag).not.toContain("focus:outline-none");
  });

  it("MarkDevViewer rendered and split preview panes are focusable regions with aria-label", () => {
    const markdev = readSource("lib/components/files/MarkDevViewer.svelte");
    const matches = markdev.match(/bind:this=\{previewContainerEl\}[\s\S]*?tabindex="0"[\s\S]*?role="region"[\s\S]*?aria-label=/g) ?? [];
    expect(matches).toHaveLength(2);
  });

  it("FirebasePanel diagnostics and AgentCommitMenu preview pre blocks are focusable regions", () => {
    const firebase = readSource("lib/components/FirebasePanel.svelte");
    expect(firebase).toMatch(/<pre[^>]*tabindex="0"[^>]*role="region"[^>]*aria-label="Firebase diagnostics"/);

    const commitMenu = readSource("lib/components/AgentCommitMenu.svelte");
    expect(commitMenu).toMatch(/<pre[^>]*tabindex="0"[^>]*role="region"[^>]*aria-label="Commit message preview"/);
  });

  it("app.css styles .gp-scroll[tabindex=\"0\"]:focus-visible with an inset focus ring and preserves forced-colors outline", () => {
    const css = readSource("app.css");
    expect(css).toMatch(/\.gp-scroll\[tabindex="0"\]:focus-visible\s*\{[^}]*box-shadow:\s*inset\b/s);
    expect(css).toMatch(/@media\s*\(forced-colors:\s*active\)[\s\S]*?\[tabindex\]:focus-visible[\s\S]*?outline:\s*2px solid Highlight/);
    expect(css).toMatch(/@media\s*\(forced-colors:\s*active\)[\s\S]*?\.gp-scroll\[tabindex="0"\]:focus-visible[\s\S]*?outline:\s*2px solid Highlight/);
  });
});
